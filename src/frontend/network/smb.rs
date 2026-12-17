//! Guest-only SMB1 disk service. One guest session per TCP connection, with
//! one outstanding request. The guest sees only the selected directories.
//! No host user database, host sockets, password storage or IPC pipe service.
//! Wire formats follow MS-CIFS, MS-FSCC and RFC 1002.
use super::packet::ROUTER_MAC;
use cap_std::fs::Dir;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

#[path = "smb/files.rs"]
mod files;
#[cfg(test)]
#[path = "smb/tests.rs"]
mod tests;
#[path = "smb/trans2.rs"]
mod trans2;

const USER: u16 = 1;
const MAX_MESSAGE: usize = 65535;
const MAX_IO: usize = 32768;
const UNICODE: u16 = 0x8000;
const STATUS32: u16 = 0x4000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Status(u32);
type Result<T> = std::result::Result<T, Status>;
const INVALID: Status = Status(0xc000000d);
const UNSUPPORTED: Status = Status(0xc00000bb);
const DENIED: Status = Status(0xc0000022);
const BAD_NAME: Status = Status(0xc0000033);
const NOT_FOUND: Status = Status(0xc0000034);
const BAD_PATH: Status = Status(0xc000003a);
const EXISTS: Status = Status(0xc0000035);
const BAD_HANDLE: Status = Status(0xc0000008);
const BAD_SHARE: Status = Status(0xc00000cc);
const BAD_TREE: Status = Status(0xc00000c9);
const NOT_DIR: Status = Status(0xc0000103);
const IS_DIR: Status = Status(0xc00000ba);
const NO_MORE: Status = Status(0x80000006);
const NO_SPACE: Status = Status(0xc000007f);
const FULL: Status = Status(0xc000011f);
const NOT_EMPTY: Status = Status(0xc0000101);
const SMALL: Status = Status(0xc0000023);

impl From<io::Error> for Status {
    fn from(e: io::Error) -> Self {
        use io::ErrorKind::*;
        match e.kind() {
            NotFound => NOT_FOUND,
            AlreadyExists => EXISTS,
            DirectoryNotEmpty => NOT_EMPTY,
            NotADirectory => NOT_DIR,
            IsADirectory => IS_DIR,
            StorageFull => NO_SPACE,
            _ => DENIED,
        }
    }
}

impl Status {
    fn dos(self) -> u32 {
        // The low byte is the error class. Old clients expect DOS errors.
        let code = match self {
            NOT_FOUND => 2,
            BAD_PATH | NOT_DIR => 3,
            BAD_HANDLE => 6,
            EXISTS => 80,
            NO_MORE => 18,
            NO_SPACE => 112,
            NOT_EMPTY => 145,
            BAD_NAME => 123,
            INVALID => 87,
            UNSUPPORTED => 1,
            SMALL => 234,
            FULL => 4,
            BAD_SHARE => return (6 << 16) | 2,
            BAD_TREE => return (5 << 16) | 2,
            _ => 5,
        };
        (code << 16) | 1
    }
}

fn word(b: &[u8], i: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(
        b.get(i..i + 2).ok_or(INVALID)?.try_into().unwrap(),
    ))
}
fn dword(b: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        b.get(i..i + 4).ok_or(INVALID)?.try_into().unwrap(),
    ))
}
fn quad(b: &[u8], i: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(
        b.get(i..i + 8).ok_or(INVALID)?.try_into().unwrap(),
    ))
}
fn set16(b: &mut [u8], i: usize, v: u16) {
    b[i..i + 2].copy_from_slice(&v.to_le_bytes());
}
fn set32(b: &mut [u8], i: usize, v: u32) {
    b[i..i + 4].copy_from_slice(&v.to_le_bytes());
}
fn set64(b: &mut [u8], i: usize, v: u64) {
    b[i..i + 8].copy_from_slice(&v.to_le_bytes());
}

// Legacy clients send OEM strings without a code page identifier.
#[path = "../cp437.rs"]
mod cp437;
fn encode(name: &str, wide: bool) -> Result<Vec<u8>> {
    if wide {
        return Ok(name.encode_utf16().flat_map(u16::to_le_bytes).collect());
    }
    name.chars()
        .map(|c| {
            if c.is_ascii() {
                Ok(c as u8)
            } else {
                cp437::HIGH
                    .iter()
                    .position(|&x| x == c)
                    .map(|v| v as u8 + 128)
                    .ok_or(BAD_NAME)
            }
        })
        .collect()
}
fn decode(s: &[u8], wide: bool) -> Result<String> {
    if s.len() > 2048 {
        return Err(BAD_NAME);
    }
    let text = if wide {
        if s.len() % 2 != 0 {
            return Err(INVALID);
        }
        char::decode_utf16(s.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])))
            .collect::<std::result::Result<String, _>>()
            .map_err(|_| BAD_NAME)?
    } else {
        s.iter()
            .map(|&c| {
                if c < 128 {
                    char::from(c)
                } else {
                    cp437::HIGH[usize::from(c - 128)]
                }
            })
            .collect()
    };
    if text.contains('\0') {
        Err(BAD_NAME)
    } else {
        Ok(text)
    }
}
fn terminated(s: &[u8], wide: bool) -> Result<(String, usize)> {
    let unit = if wide { 2 } else { 1 };
    let end = s
        .chunks_exact(unit)
        .position(|b| b.iter().all(|&v| v == 0))
        .ok_or(INVALID)?
        * unit;
    Ok((decode(&s[..end], wide)?, end + unit))
}

/// Win9x asks for the server's NetBIOS name even for a numeric UNC path.
/// Answer only a unicast wildcard node status request (RFC 1002 4.2.17).
pub(super) fn node_status(q: &[u8]) -> Option<Vec<u8>> {
    if q.len() != 50
        || q[2] & 0xf8 != 0
        || q[4..12] != [0, 1, 0, 0, 0, 0, 0, 0]
        || q[12..15] != [32, b'C', b'K']
        || q[15..45].iter().any(|&b| b != b'A')
        || q[45..] != [0, 0, 0x21, 0, 1]
    {
        return None;
    }
    let mut r = Vec::with_capacity(139);
    r.extend_from_slice(&q[..2]);
    r.extend([0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
    r.extend_from_slice(&q[12..]);
    r.extend([0, 0, 0, 0, 0, 83, 2]);
    for suffix in [0, 32] {
        r.extend_from_slice(b"R86            ");
        r.extend([suffix, 4, 0]);
    }
    r.extend_from_slice(&ROUTER_MAC);
    r.extend([0; 40]);
    Some(r)
}

pub(super) fn valid_component(s: &str) -> bool {
    !s.is_empty()
        && !s.ends_with(['.', ' '])
        && s.len() <= 255
        && !s
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        && {
            let stem = s
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_uppercase();
            !matches!(
                stem.as_str(),
                "AUX" | "CON" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
            ) && !((stem.starts_with("LPT") || stem.starts_with("COM"))
                && stem.len() == 4
                && stem.as_bytes()[3].is_ascii_digit())
        }
}

/// CLI shares expose one directory directly. A managed drive lists only
/// the selected folders and never maps its virtual root to the host.
#[derive(Default)]
pub struct Share {
    roots: Vec<Root>,
    direct: bool,
}

impl Share {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            roots: vec![Root::open(path, "", false)?],
            direct: true,
        })
    }

    pub fn folders(folders: &[super::SharedFolder]) -> std::result::Result<Self, String> {
        Self::open_folders(folders, Err)
    }

    /// A missing removable disk must not prevent boot. Keep other folders
    /// available, but never mount an ambiguous or overlapping namespace.
    pub fn at_boot(folders: &[super::SharedFolder], mut warn: impl FnMut(String)) -> Self {
        Self::open_folders(folders, |error| {
            warn(error);
            Ok(())
        })
        .unwrap_or_else(|error| {
            warn(format!("Shared folders unavailable. {error}"));
            Self::default()
        })
    }

    fn open_folders(
        folders: &[super::SharedFolder],
        mut unavailable: impl FnMut(String) -> std::result::Result<(), String>,
    ) -> std::result::Result<Self, String> {
        super::SharedFolder::validate(folders)?;
        let mut roots: Vec<Root> = Vec::with_capacity(folders.len());
        for f in folders {
            let root = match Root::open(&f.path, &f.name, f.read_only) {
                Ok(opened) => opened,
                Err(e) => {
                    unavailable(format!("Cannot share {}: {e}", f.path.display()))?;
                    continue;
                }
            };
            if roots.iter().any(|r| {
                r.canonical.starts_with(&root.canonical) || root.canonical.starts_with(&r.canonical)
            }) {
                return Err("Shared folders must not overlap.".into());
            }
            roots.push(root);
        }
        Ok(Self {
            roots,
            direct: false,
        })
    }

    fn space(&self) -> io::Result<(u64, u64)> {
        match self.roots.iter().find(|r| !r.read_only) {
            Some(root) => root.space(),
            None => Ok((1, 0)),
        }
    }
}

struct Root {
    root: Dir,
    name: String,
    read_only: bool,
    canonical: std::path::PathBuf,
}
impl Root {
    fn open(path: &Path, name: &str, read_only: bool) -> io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        #[cfg(windows)]
        if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "share cannot be a reparse point",
            ));
        }
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "share must be a directory",
            ));
        }
        Ok(Self {
            name: name.into(),
            read_only,
            root: Dir::open_ambient_dir(path, cap_std::ambient_authority())?,
            canonical: path.canonicalize()?,
        })
    }

    // Return total and available 4 KiB allocation units.
    #[cfg(unix)]
    fn space(&self) -> io::Result<(u64, u64)> {
        use std::os::fd::AsRawFd;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: the directory owns this fd. On success fstatvfs fills stat.
        let stat = unsafe {
            if libc::fstatvfs(self.root.as_raw_fd(), stat.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            stat.assume_init()
        };
        let units = |blocks: u64| blocks.saturating_mul(stat.f_frsize as u64) / 4096;
        Ok((units(stat.f_blocks as u64), units(stat.f_bavail as u64)))
    }
    #[cfg(windows)]
    fn space(&self) -> io::Result<(u64, u64)> {
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        use windows::core::HSTRING;
        let (mut free, mut total) = (0, 0);
        // SAFETY: the path is NUL-terminated and both outputs are writable.
        unsafe {
            GetDiskFreeSpaceExW(
                &HSTRING::from(self.canonical.as_path()),
                Some(&mut free),
                Some(&mut total),
                None,
            )
        }?;
        Ok((total / 4096, free / 4096))
    }
}

pub(super) struct Session {
    share: Arc<Share>,
    needs_session: bool,
    negotiated: bool,
    logged_in: bool,
    // Windows can open a second tree for the same share, then drop just
    // that tree while Explorer still has handles on the first one.
    trees: Vec<u16>,
    input: Vec<u8>,
    output: VecDeque<u8>,
    files: HashMap<u16, files::Handle>,
    searches: HashMap<u16, trans2::Search>,
    next_id: u16,
}

struct Request<'a> {
    cmd: u8,
    tree: u16,
    words: &'a [u8],
    data: &'a [u8],
    data_offset: usize,
    wide: bool,
    reply_offset: usize,
}

impl Request<'_> {
    fn string(&self, mut offset: usize) -> Result<(String, usize)> {
        if self.wide {
            offset += (self.data_offset + offset) & 1;
        }
        let (s, n) = terminated(self.data.get(offset..).ok_or(INVALID)?, self.wide)?;
        Ok((s, offset + n))
    }
    fn path(&self) -> Result<String> {
        if self.data.first() != Some(&4) {
            return Err(INVALID);
        }
        Ok(self.string(1)?.0)
    }
    fn bytes(&self, offset: u16, length: u16) -> Result<&[u8]> {
        if length == 0 {
            return Ok(&[]);
        }
        let pos = usize::from(offset)
            .checked_sub(self.data_offset)
            .ok_or(INVALID)?;
        self.data.get(pos..pos + usize::from(length)).ok_or(INVALID)
    }
}

struct Reply {
    words: Vec<u8>,
    data: Vec<u8>,
}
impl Reply {
    fn new(count: usize) -> Self {
        Self {
            words: vec![0; 2 * count],
            data: Vec::new(),
        }
    }
    fn andx(count: usize) -> Self {
        let mut r = Self::new(count);
        r.words[0] = 0xff;
        r
    }
    fn push_string(&mut self, s: &str, wide: bool) -> Result<()> {
        self.data.extend(encode(s, wide)?);
        self.data.push(0);
        if wide {
            self.data.push(0);
        }
        Ok(())
    }
}

impl Session {
    pub(super) fn replace_share(&mut self, share: Arc<Share>) {
        // Revocation includes existing writable handles and pending deletes.
        self.files.clear();
        self.searches.clear();
        self.share = share;
    }

    pub(super) fn new(share: Arc<Share>, port: u16) -> Self {
        Self {
            share,
            needs_session: port == 139,
            negotiated: false,
            logged_in: false,
            trees: Vec::new(),
            input: Vec::new(),
            output: VecDeque::new(),
            files: HashMap::new(),
            searches: HashMap::new(),
            next_id: 1,
        }
    }
    pub(super) fn has_reply(&self) -> bool {
        !self.output.is_empty()
    }
    pub(super) fn take(&mut self, len: usize) -> Vec<u8> {
        self.output.drain(..len.min(self.output.len())).collect()
    }

    // Both transports use a four-byte frame header. Bound incomplete messages
    // and queued responses independently of guest segmentation and ACKs.
    pub(super) fn receive(&mut self, data: &[u8]) -> bool {
        if data.is_empty() {
            return true;
        }
        let mut input = std::mem::take(&mut self.input);
        input.extend_from_slice(data);
        let mut pos = 0;
        while input.len() - pos >= 4 {
            let n = usize::from(u16::from_be_bytes([input[pos + 2], input[pos + 3]]));
            if input[pos + 1] != 0 {
                return false;
            }
            if input.len() - pos < 4 + n {
                break;
            }
            let body = &input[pos + 4..pos + 4 + n];
            match input[pos] {
                0x81 if self.needs_session && n >= 68 => {
                    self.output.extend([0x82, 0, 0, 0]);
                    self.needs_session = false;
                }
                0x85 if n == 0 => {}
                0 if !self.needs_session
                    && n >= 32
                    && body[..4] == *b"\xffSMB"
                    && body[9] & 0x80 == 0 =>
                {
                    let reply = self.message(body);
                    if reply.len() > MAX_MESSAGE {
                        return false;
                    }
                    self.output.extend((reply.len() as u32).to_be_bytes());
                    self.output.extend(reply);
                }
                _ => return false,
            }
            if self.output.len() > 2 * MAX_MESSAGE {
                return false;
            }
            pos += 4 + n;
        }
        input.drain(..pos);
        self.input = input;
        true
    }
    fn disconnect(&mut self) {
        self.trees.clear();
        self.files.clear();
        self.searches.clear();
    }
    fn id(&mut self) -> u16 {
        loop {
            let n = self.next_id;
            self.next_id = n.wrapping_add(1);
            if n != 0
                && n != u16::MAX
                && !self.trees.contains(&n)
                && !self.files.contains_key(&n)
                && !self.searches.contains_key(&n)
            {
                return n;
            }
        }
    }
    fn message(&mut self, p: &[u8]) -> Vec<u8> {
        let mut out = p[..32].to_vec();
        out[9] = 0x80 | (p[9] & 0x18);
        let flags = u16::from_le_bytes([p[10], p[11]]) & (UNICODE | STATUS32 | 0x0040 | 1);
        set16(&mut out, 10, flags);
        out[12..24].fill(0);
        if let Err(status) = self.commands(p, &mut out, flags & UNICODE != 0) {
            let v = if flags & STATUS32 != 0 {
                status.0
            } else {
                status.dos()
            };
            set32(&mut out, 5, v);
            out.truncate(32);
            out.extend([0, 0, 0]);
        }
        out
    }
    fn commands(&mut self, p: &[u8], out: &mut Vec<u8>, wide: bool) -> Result<()> {
        let mut cmd = p[4];
        let mut at = 32usize;
        set32(out, 5, 0);
        for _ in 0..8 {
            let count = usize::from(*p.get(at).ok_or(INVALID)?);
            let w = at + 1;
            let wc = w + 2 * count;
            let words = p.get(w..wc).ok_or(INVALID)?;
            let data_offset = wc + 2;
            let end = data_offset + usize::from(word(p, wc)?);
            let data = p.get(data_offset..end).ok_or(INVALID)?;
            let req = Request {
                cmd,
                tree: word(out, 24)?,
                words,
                data,
                data_offset,
                wide,
                reply_offset: out.len(),
            };
            let andx = matches!(cmd, 0x24 | 0x2d | 0x2e | 0x2f | 0x73 | 0x74 | 0x75 | 0xa2);
            let mut next = None;
            if andx {
                let off = usize::from(word(words, 2)?);
                if words[0] != 0xff {
                    if off < end || off >= p.len() {
                        return Err(INVALID);
                    }
                    next = Some((words[0], off));
                }
            }
            let mut reply = self.handle(&req, out)?;
            let size = out.len() + 3 + reply.words.len() + reply.data.len();
            if size > MAX_MESSAGE {
                return Err(SMALL);
            }
            if let Some((code, offset)) = next {
                if reply.words.len() < 4 {
                    return Err(INVALID);
                }
                reply.words[0] = code;
                set16(&mut reply.words, 2, size as u16);
                cmd = code;
                at = offset;
            }
            out.push((reply.words.len() / 2) as u8);
            out.extend(reply.words);
            out.extend((reply.data.len() as u16).to_le_bytes());
            out.extend(reply.data);
            if next.is_none() {
                return Ok(());
            }
        }
        Err(INVALID)
    }

    fn handle(&mut self, q: &Request<'_>, header: &mut [u8]) -> Result<Reply> {
        let w = q.words;
        match q.cmd {
            0x72 => {
                let dialect = q
                    .data
                    .split(|&b| b == 0)
                    .position(|d| d == b"\x02NT LM 0.12");
                let Some(dialect) = dialect else {
                    let mut r = Reply::new(1);
                    set16(&mut r.words, 0, 0xffff);
                    return Ok(r);
                };
                self.disconnect();
                self.negotiated = true;
                self.logged_in = false;
                let mut r = Reply::new(17);
                set16(&mut r.words, 0, dialect as u16);
                r.words[2] = 3;
                set16(&mut r.words, 3, 1);
                set16(&mut r.words, 5, 1);
                set32(&mut r.words, 7, MAX_IO as u32);
                set32(&mut r.words, 19, 0x025c); // Unicode, large files, NT SMBs, status, NT find
                set64(&mut r.words, 23, files::filetime(SystemTime::now()));
                // Never request cleartext passwords. Session setup always maps
                // to guest and does not retain or check any credential material.
                r.words[33] = 8;
                use std::hash::{BuildHasher, Hasher};
                r.data.extend(
                    std::collections::hash_map::RandomState::new()
                        .build_hasher()
                        .finish()
                        .to_le_bytes(),
                );
                r.push_string("WORKGROUP", true)?;
                Ok(r)
            }
            0x2b => {
                let mut r = Reply::new(1);
                set16(&mut r.words, 0, 1);
                r.data.extend_from_slice(q.data);
                Ok(r)
            }
            0x73 if self.negotiated => {
                if w.len() < 20 {
                    return Err(INVALID);
                }
                self.logged_in = true;
                set16(header, 28, USER);
                let mut r = Reply::andx(3);
                set16(&mut r.words, 4, 1); // guest
                if q.wide && (q.reply_offset + 9) % 2 != 0 {
                    r.data.push(0);
                }
                for text in ["r86", "r86", "WORKGROUP"] {
                    r.push_string(text, q.wide)?;
                }
                Ok(r)
            }
            _ if !self.logged_in || word(header, 28)? != USER => Err(DENIED),
            0x74 => {
                self.disconnect();
                self.logged_in = false;
                Ok(Reply::andx(2))
            }
            0x75 => {
                let skip = usize::from(word(w, 6)?);
                let path = q.string(skip)?.0;
                let (_, share) = path.rsplit_once('\\').ok_or(BAD_SHARE)?;
                if !share.eq_ignore_ascii_case("Share") {
                    return Err(BAD_SHARE);
                }
                if self.trees.len() >= 16 {
                    return Err(FULL);
                }
                let tree = self.id();
                self.trees.push(tree);
                set16(header, 24, tree);
                let mut r = Reply::andx(3);
                r.push_string("A:", false)?;
                r.push_string("NTFS", q.wide)?;
                Ok(r)
            }
            _ if !self.trees.contains(&q.tree) => Err(BAD_TREE),
            0x71 => {
                self.trees.retain(|&tree| tree != q.tree);
                self.files.retain(|_, handle| handle.tree != q.tree);
                self.searches.retain(|_, search| search.tree != q.tree);
                Ok(Reply::new(0))
            }
            0x32 => self.transaction(q),
            0x34 => {
                let sid = word(w, 0)?;
                if self.searches.get(&sid).is_some_and(|s| s.tree == q.tree) {
                    self.searches.remove(&sid);
                }
                Ok(Reply::new(0))
            }
            _ => self.file_command(q),
        }
    }
}

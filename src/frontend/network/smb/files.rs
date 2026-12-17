//! Host operations stay relative to the directory capability. Do not join a
//! guest name onto an ambient host path, even after lexical validation.
use super::*;
use cap_std::fs::{Metadata, OpenOptions};
use chrono::{Datelike, Timelike, Utc};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

pub(super) struct Handle {
    pub tree: u16,
    pub path: Item,
    pub file: Option<cap_std::fs::File>,
    readme_pos: u64,
    pub delete: bool,
}

pub(super) fn filetime(t: SystemTime) -> u64 {
    const OFFSET: u64 = 116444736000000000;
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => OFFSET.saturating_add((d.as_nanos() / 100).min(u64::MAX as u128) as u64),
        Err(e) => OFFSET.saturating_sub((e.duration().as_nanos() / 100) as u64),
    }
}

#[derive(Clone, Copy)]
pub(super) struct Info {
    pub attrs: u16,
    pub size: u64,
    pub modified: SystemTime,
}
impl Info {
    pub fn dir(self) -> bool {
        self.attrs & 16 != 0
    }
    pub fn size32(self) -> u32 {
        self.size.min(u32::MAX.into()) as u32
    }
    pub fn allocated(self) -> u64 {
        (self.size + 4095) & !4095
    }
    pub fn unix(self) -> u32 {
        self.modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .min(u32::MAX.into()) as u32
    }
    pub fn times(self, b: &mut [u8]) {
        let time = filetime(self.modified);
        for i in [0, 8, 16, 24] {
            set64(b, i, time);
        }
    }
    pub fn standard(self, b: &mut [u8]) {
        set64(b, 0, self.allocated());
        set64(b, 8, self.size);
        set32(b, 16, 1);
        b[21] = self.dir() as u8;
    }
    pub fn dos(self, b: &mut [u8]) {
        let t = chrono::DateTime::<Utc>::from_timestamp(i64::from(self.unix()), 0).unwrap();
        let date = ((t.year().clamp(1980, 2107) - 1980) as u16) << 9
            | (t.month() as u16) << 5
            | t.day() as u16;
        let time = (t.hour() as u16) << 11 | (t.minute() as u16) << 5 | (t.second() as u16) / 2;
        for i in [0, 4, 8] {
            set16(b, i, date);
            set16(b, i + 2, time);
        }
        set32(b, 12, self.size32());
        set32(b, 16, self.allocated().min(u32::MAX.into()) as u32);
        set16(b, 20, self.attrs);
    }
    pub fn from(meta: &Metadata, read_only: bool) -> Result<Self> {
        if !(meta.is_file() || meta.is_dir()) {
            return Err(DENIED);
        }
        #[cfg(unix)]
        if meta.is_file() && cap_std::fs::MetadataExt::nlink(meta) > 1 {
            return Err(DENIED);
        }
        #[cfg(windows)]
        if cap_std::fs::MetadataExt::file_attributes(meta) & 0x400 != 0 {
            return Err(DENIED);
        }
        Ok(Self {
            size: if meta.is_dir() { 0 } else { meta.len() },
            attrs: if meta.is_dir() {
                16
            } else {
                32 | u16::from(read_only || meta.permissions().readonly())
            },
            modified: meta.modified().map(|t| t.into_std()).unwrap_or(UNIX_EPOCH),
        })
    }
}

const README: &[u8] = b"r86 Shared Folders\r\n\r\n\
Open the virtual machine's Shared Folders settings in r86 on the host.\r\n\
Add a folder and choose whether Windows may write to it.\r\n\
Each folder appears under its name on drive Z:. Refresh this window after changes.\r\n";

#[derive(Clone)]
pub(super) enum Item {
    Root,
    Readme,
    Host(usize, PathBuf),
}

impl Item {
    pub fn name(&self, share: &Share) -> PathBuf {
        match self {
            Self::Root => ".".into(),
            Self::Readme => "README.TXT".into(),
            Self::Host(i, path) if !share.direct => {
                Path::new(&share.roots[*i].name).join(path.strip_prefix(".").unwrap_or(path))
            }
            Self::Host(_, path) => path.clone(),
        }
    }

    pub fn writable<'a, 'b>(&'a self, share: &'b Share) -> Result<(&'b Dir, &'a Path)> {
        match self {
            Self::Host(i, path) if !share.roots[*i].read_only && path != Path::new(".") => {
                Ok((&share.roots[*i].root, path))
            }
            _ => Err(DENIED),
        }
    }
}

impl Share {
    pub(super) fn info(&self, item: &Item) -> Result<Info> {
        match item {
            Item::Host(i, path) => self.roots[*i].info(path),
            Item::Root | Item::Readme => {
                let dir = matches!(item, Item::Root);
                Ok(Info {
                    attrs: if dir { 16 } else { 33 },
                    size: if dir { 0 } else { README.len() as u64 },
                    modified: UNIX_EPOCH + Duration::from_secs(946684800),
                })
            }
        }
    }

    pub(super) fn path(&self, name: &str) -> Result<Item> {
        let name = name
            .strip_prefix('\\')
            .unwrap_or(name)
            .trim_end_matches('\\');
        if self.direct {
            return self.roots[0].path(name).map(|p| Item::Host(0, p));
        }
        if name.is_empty() || name == "." {
            return Ok(Item::Root);
        }
        if self.roots.is_empty() && name.eq_ignore_ascii_case("README.TXT") {
            return Ok(Item::Readme);
        }
        let (first, rest) = name.split_once('\\').unwrap_or((name, ""));
        let folded = first.to_lowercase();
        let Some(i) = self
            .roots
            .iter()
            .position(|r| r.name.to_lowercase() == folded)
        else {
            return Err(if rest.is_empty() { NOT_FOUND } else { BAD_PATH });
        };
        self.roots[i].path(rest).map(|p| Item::Host(i, p))
    }

    pub(super) fn remove(&self, item: &Item, dir: bool) -> Result<()> {
        let (root, path) = item.writable(self)?;
        if dir {
            root.remove_dir(path)?;
        } else {
            root.remove_file(path)?;
        }
        Ok(())
    }

    pub(super) fn rename(&self, src: &Item, dst: &Item) -> Result<()> {
        let (root, from) = src.writable(self)?;
        let (target, to) = dst.writable(self)?;
        if !std::ptr::eq(root, target) {
            return Err(DENIED);
        }
        if from != to && root.try_exists(to)? {
            return Err(EXISTS);
        }
        root.rename(from, root, to)?;
        Ok(())
    }
}

impl Root {
    pub(super) fn info(&self, path: &Path) -> Result<Info> {
        Info::from(&self.root.symlink_metadata(path)?, self.read_only)
    }

    // Win9x often uppercases names. Use the host spelling when it exists.
    pub(super) fn path(&self, name: &str) -> Result<PathBuf> {
        let mut path = PathBuf::from(".");
        if name.is_empty() || name == "." {
            return Ok(path);
        }
        let mut pieces = name.split('\\').peekable();
        while let Some(piece) = pieces.next() {
            if !valid_component(piece) {
                return Err(BAD_NAME);
            }
            let mut next = path.join(piece);
            let mut meta = self.info(&next);
            if matches!(meta, Err(NOT_FOUND)) {
                let folded = piece.to_lowercase();
                for e in self.root.read_dir(&path)? {
                    let e = e?;
                    if let Some(n) = e.file_name().to_str()
                        && n.to_lowercase() == folded
                    {
                        next = path.join(n);
                        meta = self.info(&next);
                        break;
                    }
                }
            }
            match meta {
                Ok(m) if pieces.peek().is_some() && !m.dir() => return Err(NOT_DIR),
                Ok(_) => {}
                Err(NOT_FOUND) if pieces.peek().is_none() => {}
                Err(NOT_FOUND) => return Err(BAD_PATH),
                Err(status) => return Err(status),
            }
            path = next;
        }
        Ok(path)
    }
}

impl Session {
    pub(super) fn handle_info(&self, id: u16) -> Result<Info> {
        let h = self.files.get(&id).ok_or(BAD_HANDLE)?;
        match &h.file {
            Some(f) => Info::from(&f.metadata()?, h.path.writable(&self.share).is_err()),
            None => self.share.info(&h.path),
        }
    }
    pub(super) fn write_file(&mut self, id: u16) -> Result<&mut cap_std::fs::File> {
        let handle = self.files.get_mut(&id).ok_or(BAD_HANDLE)?;
        handle.path.writable(&self.share)?;
        handle.file.as_mut().ok_or(IS_DIR)
    }

    // NT create dispositions cover the equivalent legacy open functions.
    fn open(
        &mut self,
        tree: u16,
        name: &str,
        disp: u32,
        write: bool,
        opts: u32,
    ) -> Result<(u16, Info, u32)> {
        if self.files.len() >= 128 {
            return Err(FULL);
        }
        if disp > 5 {
            return Err(INVALID);
        }
        let path = self.share.path(name)?;
        let meta = match self.share.info(&path) {
            Ok(m) => Some(m),
            Err(NOT_FOUND) => None,
            Err(e) => return Err(e),
        };
        if disp == 2 && meta.is_some() {
            return Err(EXISTS);
        }
        if matches!(disp, 1 | 4) && meta.is_none() {
            return Err(NOT_FOUND);
        }
        let replace = matches!(disp, 0 | 4 | 5);
        let action = if meta.is_none() {
            2
        } else if replace {
            3
        } else {
            1
        };
        let dir = meta.map_or(opts & 1 != 0, Info::dir);
        if write || replace || meta.is_none() || opts & 0x1000 != 0 {
            path.writable(&self.share)?;
        }
        let h = if dir {
            if opts & 0x40 != 0 || replace {
                return Err(IS_DIR);
            }
            if meta.is_none() {
                let (root, path) = path.writable(&self.share)?;
                root.create_dir(path)?;
            }
            None
        } else if opts & 1 != 0 {
            return Err(NOT_DIR);
        } else if let Item::Host(index, relative) = &path {
            let root = &self.share.roots[*index];
            let mut options = OpenOptions::new();
            options
                .read(true)
                .write(write || meta.is_none() || replace)
                .create_new(meta.is_none());
            #[cfg(unix)]
            cap_std::fs::OpenOptionsExt::custom_flags(
                &mut options,
                libc::O_NONBLOCK | libc::O_NOFOLLOW,
            );
            let file = root.root.open_with(relative, &options)?;
            Info::from(&file.metadata()?, root.read_only)?;
            if replace {
                file.set_len(0)?;
            }
            Some(file)
        } else {
            None
        };
        let info = self.share.info(&path)?;
        let id = self.id();
        self.files.insert(
            id,
            Handle {
                tree,
                path,
                file: h,
                readme_pos: 0,
                delete: opts & 0x1000 != 0,
            },
        );
        Ok((id, info, action))
    }
    fn close(&mut self, id: u16) -> Result<()> {
        let h = self.files.remove(&id).ok_or(BAD_HANDLE)?;
        if h.delete {
            self.share.remove(&h.path, h.file.is_none())?;
        }
        Ok(())
    }
    fn read(&mut self, id: u16, off: u64, n: usize, r: &mut Reply) -> Result<usize> {
        let h = self.files.get_mut(&id).ok_or(BAD_HANDLE)?;
        let start = r.data.len();
        if matches!(h.path, Item::Readme) {
            let at = off.min(README.len() as u64) as usize;
            let end = (at + n.min(MAX_IO)).min(README.len());
            r.data.extend_from_slice(&README[at..end]);
            h.readme_pos = off.saturating_add((end - at) as u64);
        } else {
            let f = h.file.as_mut().ok_or(IS_DIR)?;
            f.seek(SeekFrom::Start(off))?;
            f.take(n.min(MAX_IO) as u64).read_to_end(&mut r.data)?;
        }
        Ok(r.data.len() - start)
    }
    fn write(&mut self, id: u16, off: u64, bytes: &[u8]) -> Result<()> {
        let f = self.write_file(id)?;
        f.seek(SeekFrom::Start(off))?;
        f.write_all(bytes)?;
        Ok(())
    }
    pub(super) fn set_modified(&self, path: &Item, modified: SystemTime) -> Result<()> {
        let (root, relative) = path.writable(&self.share)?;
        if !self.share.info(path)?.dir() {
            let mut options = OpenOptions::new();
            options.write(true);
            #[cfg(unix)]
            cap_std::fs::OpenOptionsExt::custom_flags(
                &mut options,
                libc::O_NONBLOCK | libc::O_NOFOLLOW,
            );
            let f = root.open_with(relative, &options)?;
            Info::from(&f.metadata()?, false)?;
            f.into_std().set_modified(modified)?;
        }
        Ok(())
    }

    // SMB uses the same DOS date/time layout as the directory entries.
    pub(super) fn set_dos_time(&self, path: &Item, data: &[u8]) -> Result<()> {
        path.writable(&self.share)?;
        let (date, time) = (word(data, 0)?, word(data, 2)?);
        if date == 0 || date == 0xffff {
            return Ok(());
        }
        let date = chrono::NaiveDate::from_ymd_opt(
            1980 + i32::from(date >> 9),
            u32::from(date >> 5 & 15),
            u32::from(date & 31),
        )
        .ok_or(INVALID)?;
        let t = date
            .and_hms_opt(
                u32::from(time >> 11),
                u32::from(time >> 5 & 63),
                u32::from(time & 31) * 2,
            )
            .ok_or(INVALID)?;
        self.set_modified(path, t.and_utc().into())
    }

    pub(super) fn file_command(&mut self, q: &Request<'_>) -> Result<Reply> {
        let w = q.words;
        let id = || word(w, 0);
        let handle = match q.cmd {
            0x04 | 0x05 | 0x0a | 0x0b | 0x12 | 0x22 | 0x23 | 0x2c => Some(id()?),
            0x2e | 0x2f => Some(word(w, 4)?),
            _ => None,
        };
        if let Some(fid) = handle
            && !(q.cmd == 0x05 && fid == 0xffff)
            && self.files.get(&fid).is_none_or(|h| h.tree != q.tree)
        {
            return Err(BAD_HANDLE);
        }
        match q.cmd {
            0x00 | 0x01 | 0x06 | 0x08 | 0x09 | 0x10 => {
                let path = self.share.path(&q.path()?)?;
                match q.cmd {
                    0x00 => {
                        let (root, relative) = path.writable(&self.share)?;
                        root.create_dir(relative)?;
                    }
                    0x01 | 0x06 => self.share.remove(&path, q.cmd == 0x01)?,
                    0x08 => {
                        let m = self.share.info(&path)?;
                        let mut r = Reply::new(10);
                        set16(&mut r.words, 0, m.attrs);
                        set32(&mut r.words, 2, m.unix());
                        set32(&mut r.words, 6, m.size32());
                        return Ok(r);
                    }
                    0x09 => {
                        path.writable(&self.share)?;
                        let stamp = dword(w, 2)?;
                        if stamp != 0 && stamp != u32::MAX {
                            self.set_modified(
                                &path,
                                UNIX_EPOCH + Duration::from_secs(stamp.into()),
                            )?;
                        } else {
                            self.share.info(&path)?;
                        }
                    }
                    _ => {
                        if !self.share.info(&path)?.dir() {
                            return Err(NOT_DIR);
                        }
                    }
                }
                Ok(Reply::new(0))
            }
            0x07 => {
                let (old, next) = q.string(1)?;
                if q.data.get(next) != Some(&4) {
                    return Err(INVALID);
                }
                let new = q.string(next + 1)?.0;
                self.share
                    .rename(&self.share.path(&old)?, &self.share.path(&new)?)?;
                Ok(Reply::new(0))
            }
            0x02 | 0x03 | 0x0f | 0x2d => {
                let (disp, mode) = match q.cmd {
                    0x02 => (1, word(w, 0)? & 7),
                    0x03 => (5, 2),
                    0x0f => (2, 2),
                    _ => {
                        let func = word(w, 16)?;
                        let disp = match (func & 3, func & 0x10 != 0) {
                            (0, true) => 2,
                            (1, false) => 1,
                            (1, true) => 3,
                            (2, false) => 4,
                            (2, true) => 5,
                            _ => return Err(INVALID),
                        };
                        (disp, word(w, 6)? & 7)
                    }
                };
                let name = if q.cmd == 0x2d {
                    q.string(0)?.0
                } else {
                    q.path()?
                };
                let (fid, m, action) =
                    self.open(q.tree, &name, disp, mode == 1 || mode == 2, 0x40)?;
                let mut r = match q.cmd {
                    0x02 => Reply::new(7),
                    0x2d => Reply::andx(15),
                    _ => Reply::new(1),
                };
                let pos = if q.cmd == 0x2d { 4 } else { 0 };
                set16(&mut r.words, pos, fid);
                if r.words.len() > 2 {
                    set16(&mut r.words, pos + 2, m.attrs);
                    set32(&mut r.words, pos + 4, m.unix());
                    set32(&mut r.words, pos + 8, m.size32());
                    set16(&mut r.words, pos + 12, mode);
                }
                if q.cmd == 0x2d {
                    set16(&mut r.words, 22, action as u16);
                }
                Ok(r)
            }
            0xa2 => {
                let len = word(w, 5)? as usize;
                let start = usize::from(q.wide) * (q.data_offset & 1);
                let name = decode(q.data.get(start..start + len).ok_or(INVALID)?, q.wide)?;
                if dword(w, 11)? != 0 {
                    return Err(UNSUPPORTED);
                }
                let access = dword(w, 15)?;
                let (fid, m, action) = self.open(
                    q.tree,
                    &name,
                    dword(w, 35)?,
                    access & 0x500d0156 != 0,
                    dword(w, 39)?,
                )?;
                let mut r = Reply::andx(34);
                set16(&mut r.words, 5, fid);
                set32(&mut r.words, 7, action);
                m.times(&mut r.words[11..]);
                set32(&mut r.words, 43, m.attrs.into());
                set64(&mut r.words, 47, m.allocated());
                set64(&mut r.words, 55, m.size);
                r.words[67] = m.dir() as u8;
                Ok(r)
            }
            0x04 => {
                self.close(id()?)?;
                Ok(Reply::new(0))
            }
            0x05 => {
                let fid = id()?;
                for (&n, h) in &self.files {
                    if h.tree == q.tree
                        && (fid == 0xffff || fid == n)
                        && let Some(f) = &h.file
                    {
                        f.sync_data()?;
                    }
                }
                Ok(Reply::new(0))
            }
            0x0a | 0x2e => {
                let mut r = if q.cmd == 0x2e {
                    Reply::andx(12)
                } else {
                    Reply::new(5)
                };
                if q.cmd == 0x2e {
                    let mut off = u64::from(dword(w, 6)?);
                    if w.len() >= 24 {
                        off |= u64::from(dword(w, 20)?) << 32;
                    }
                    r.data.push(0);
                    let n = self.read(word(w, 4)?, off, word(w, 10)? as usize, &mut r)?;
                    set16(&mut r.words, 10, n as u16);
                    set16(&mut r.words, 12, (q.reply_offset + 28) as u16);
                } else {
                    r.data.extend([1, 0, 0]);
                    let n =
                        self.read(id()?, u64::from(dword(w, 4)?), word(w, 2)? as usize, &mut r)?;
                    set16(&mut r.words, 0, n as u16);
                    set16(&mut r.data, 1, n as u16);
                }
                Ok(r)
            }
            0x0b | 0x2c | 0x2f => {
                if q.cmd == 0x2f {
                    let mut off = u64::from(dword(w, 6)?);
                    if w.len() >= 28 {
                        off |= u64::from(dword(w, 24)?) << 32;
                    }
                    let bytes = q.bytes(word(w, 22)?, word(w, 20)?)?;
                    self.write(word(w, 4)?, off, bytes)?;
                    let mut r = Reply::andx(6);
                    set16(&mut r.words, 4, bytes.len() as u16);
                    Ok(r)
                } else {
                    let fid = id()?;
                    let n = word(w, 2)?;
                    let off = u64::from(dword(w, 4)?);
                    let start = if q.cmd == 0x0b { 3 } else { 1 };
                    let bytes = q.data.get(start..start + n as usize).ok_or(INVALID)?;
                    if n == 0 {
                        self.write_file(fid)?.set_len(off)?;
                    } else {
                        self.write(fid, off, bytes)?;
                    }
                    if q.cmd == 0x2c {
                        self.close(fid)?;
                    }
                    let mut r = Reply::new(1);
                    set16(&mut r.words, 0, n);
                    Ok(r)
                }
            }
            0x12 => {
                let offset = i64::from(dword(w, 4)? as i32);
                let pos = match word(w, 2)? {
                    0 if offset >= 0 => SeekFrom::Start(offset as u64),
                    1 => SeekFrom::Current(offset),
                    2 => SeekFrom::End(offset),
                    _ => return Err(INVALID),
                };
                let h = self.files.get_mut(&id()?).ok_or(BAD_HANDLE)?;
                let at = if matches!(h.path, Item::Readme) {
                    let mut cursor = std::io::Cursor::new(README);
                    cursor.set_position(h.readme_pos);
                    h.readme_pos = cursor.seek(pos)?;
                    h.readme_pos
                } else {
                    h.file.as_mut().ok_or(IS_DIR)?.seek(pos)?
                };
                let mut r = Reply::new(2);
                set32(&mut r.words, 0, at as u32);
                Ok(r)
            }
            0x23 => {
                let m = self.handle_info(id()?)?;
                let mut r = Reply::new(11);
                m.dos(&mut r.words);
                Ok(r)
            }
            0x22 => {
                let h = self.files.get(&id()?).ok_or(BAD_HANDLE)?;
                self.set_dos_time(&h.path, w.get(10..).ok_or(INVALID)?)?;
                Ok(Reply::new(0))
            }
            0x80 => {
                let mut r = Reply::new(5);
                let (total, free) = self.share.space()?;
                let units = |blocks: u64| (blocks / 8).min(65535) as u16;
                for (i, v) in [units(total), 64, 512, units(free)].into_iter().enumerate() {
                    set16(&mut r.words, i * 2, v);
                }
                Ok(r)
            }
            _ => Err(UNSUPPORTED),
        }
    }
}

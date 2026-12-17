//! SMB_COM_TRANSACTION2 queries used by the Windows network redirector.
use super::files::{Info, Item};
use super::*;
enum Entries {
    Host(cap_std::fs::ReadDir, bool),
    Virtual(std::vec::IntoIter<(String, Info)>),
}

impl Share {
    fn entries(&self, path: &Item) -> Result<Entries> {
        match path {
            Item::Host(i, relative) => {
                let root = &self.roots[*i];
                Ok(Entries::Host(root.root.read_dir(relative)?, root.read_only))
            }
            Item::Root => {
                let mut items = Vec::new();
                for root in &self.roots {
                    items.push((root.name.clone(), root.info(Path::new("."))?));
                }
                if items.is_empty() {
                    items.push(("README.TXT".into(), self.info(&Item::Readme)?));
                }
                Ok(Entries::Virtual(items.into_iter()))
            }
            Item::Readme => Err(NOT_DIR),
        }
    }
}

pub(super) struct Search {
    pub tree: u16,
    entries: Entries,
    pattern: String,
    directories: bool,
    pending: Option<(String, Info)>,
}

fn matches_name(pattern: &str, name: &str) -> bool {
    if matches!(pattern, "*" | "*.*" | "<\"*" | "<") {
        return true;
    }
    let name = name.to_lowercase();
    let mut s = name.chars();
    let mut p = pattern.chars();
    let mut star = None;
    loop {
        let mut n = p.clone();
        let pat = n.next();
        if matches!(pat, Some('*' | '<')) {
            p = n;
            star = Some((p.clone(), s.clone()));
            continue;
        }
        let mut t = s.clone();
        let c = t.next();
        if c.is_none() && pat.is_none() {
            return true;
        }
        if pat == c
            || (c.is_some() && matches!(pat, Some('?' | '>')))
            || (pat == Some('"') && c == Some('.'))
        {
            p = n;
            s = t;
        } else if let Some((back, cursor)) = &mut star {
            if cursor.next().is_none() {
                return false;
            }
            p = back.clone();
            s = cursor.clone();
        } else {
            return false;
        }
    }
}

impl Search {
    fn peek(&mut self) -> Result<bool> {
        if self.pending.is_some() {
            return Ok(true);
        }
        loop {
            let (name, m) = match &mut self.entries {
                Entries::Virtual(items) => {
                    let Some(entry) = items.next() else {
                        return Ok(false);
                    };
                    if !matches_name(&self.pattern, &entry.0) {
                        continue;
                    }
                    entry
                }
                Entries::Host(entries, read_only) => {
                    let Some(item) = entries.next() else {
                        return Ok(false);
                    };
                    let item = item?;
                    let Ok(name) = item.file_name().into_string() else {
                        continue;
                    };
                    if !valid_component(&name) || !matches_name(&self.pattern, &name) {
                        continue;
                    }
                    let Ok(meta) = item.metadata() else { continue };
                    let Ok(m) = Info::from(&meta, *read_only) else {
                        continue;
                    };
                    (name, m)
                }
            };
            if m.dir() && !self.directories {
                continue;
            }
            self.pending = Some((name, m));
            return Ok(true);
        }
    }
}

// Directory records use either DOS timestamps or NT byte offsets. The last
// linked record always ends with a zero NextEntryOffset.
fn record(level: u16, flags: u16, wide: bool, name: &[u8], m: Info) -> Result<(Vec<u8>, usize)> {
    if matches!(level, 1 | 2) {
        let off = if flags & 4 != 0 { 4 } else { 0 };
        let mut b = vec![0; off + if level == 1 { 22 } else { 26 }];
        m.dos(&mut b[off..]);
        b.push(u8::try_from(name.len()).map_err(|_| BAD_NAME)?);
        if wide && b.len() % 2 != 0 {
            b.push(0);
        }
        let i = b.len();
        b.extend(name);
        b.push(0);
        if wide {
            b.push(0);
        }
        return Ok((b, i));
    }
    let pos = match level {
        0x101 => 64,
        0x102 => 68,
        0x103 => 12,
        0x104 => 94,
        _ => return Err(UNSUPPORTED),
    };
    let mut b = vec![0; pos];
    if level == 0x103 {
        set32(&mut b, 8, name.len() as u32);
    } else {
        m.times(&mut b[8..]);
        set64(&mut b, 40, m.size);
        set64(&mut b, 48, m.allocated());
        set32(&mut b, 56, m.attrs.into());
        set32(&mut b, 60, name.len() as u32);
    }
    b.extend(name);
    b.resize(b.len().next_multiple_of(4), 0);
    Ok((b, pos))
}

impl Session {
    fn find(
        &mut self,
        q: &Request<'_>,
        first: bool,
        p: &[u8],
        max: usize,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let wide = q.wide;
        let flags = word(p, if first { 4 } else { 10 })?;
        let level = word(p, if first { 6 } else { 4 })?;
        let requested = word(p, 2)?.max(1);
        let id;
        let mut search = if first {
            if self.searches.len() >= 32 {
                return Err(FULL);
            }
            let name = terminated(p.get(12..).ok_or(INVALID)?, wide)?.0;
            let (dir, pattern) = name.rsplit_once('\\').unwrap_or(("", &name));
            let path = self.share.path(dir)?;
            id = self.id();
            Search {
                tree: q.tree,
                entries: self.share.entries(&path)?,
                pattern: pattern.to_lowercase(),
                directories: word(p, 0)? & 16 != 0,
                pending: None,
            }
        } else {
            id = word(p, 0)?;
            if self.searches.get(&id).is_none_or(|s| s.tree != q.tree) {
                return Err(BAD_HANDLE);
            }
            self.searches.remove(&id).unwrap()
        };
        let mut data = Vec::new();
        let mut count = 0;
        let mut prior = None;
        let mut last = 0;
        while count < requested && search.peek()? {
            let (name, m) = search.pending.as_ref().unwrap();
            let Ok(name) = encode(name, wide) else {
                search.pending = None;
                continue;
            };
            let (b, offset) = record(level, flags, wide, &name, *m)?;
            if data.len() + b.len() > max {
                if count == 0 {
                    return Err(SMALL);
                }
                break;
            }
            let start = data.len();
            if level >= 0x101
                && let Some(pos) = prior
            {
                set32(&mut data, pos, (start - pos) as u32);
            }
            prior = Some(start);
            last = start + offset;
            data.extend(b);
            count += 1;
            search.pending = None;
        }
        if count == 0 && first {
            return Err(NOT_FOUND);
        }
        let done = !search.peek()?;
        if flags & 1 == 0 && !(done && flags & 2 != 0) {
            self.searches.insert(id, search);
        }
        let mut params = Vec::new();
        if first {
            params.extend(id.to_le_bytes());
        }
        for n in [count, done as u16, 0, last as u16] {
            params.extend(n.to_le_bytes());
        }
        Ok((params, data))
    }

    fn fs_info(&self, level: u16, wide: bool) -> Result<Vec<u8>> {
        let mut b = Vec::new();
        match level {
            1 | 0x103 | 0x3ef => {
                let (total, free) = self.share.space()?;
                if level == 1 {
                    b.resize(18, 0);
                    set32(&mut b, 4, 8);
                    set32(&mut b, 8, total.min(u32::MAX.into()) as u32);
                    set32(&mut b, 12, free.min(u32::MAX.into()) as u32);
                    set16(&mut b, 16, 512);
                } else {
                    b.extend(total.to_le_bytes());
                    b.extend(free.to_le_bytes());
                    if level == 0x3ef {
                        b.extend(free.to_le_bytes());
                    }
                    b.extend(8u32.to_le_bytes());
                    b.extend(512u32.to_le_bytes());
                }
            }
            2 => {
                b.extend(0x523836u32.to_le_bytes());
                b.push(5);
                b.extend(b"Share\0");
            }
            0x102 | 0x3e9 => {
                let label = encode("Share", wide)?;
                b.resize(18, 0);
                set32(&mut b, 8, 0x523836);
                set32(&mut b, 12, label.len() as u32);
                b.extend(label);
            }
            0x104 | 0x3ec => {
                b.extend(7u32.to_le_bytes());
                b.extend(0x10u32.to_le_bytes());
            }
            0x105 | 0x3ed => {
                let name = encode("NTFS", wide)?;
                b.extend(6u32.to_le_bytes());
                b.extend(255u32.to_le_bytes());
                b.extend((name.len() as u32).to_le_bytes());
                b.extend(name);
            }
            _ => return Err(UNSUPPORTED),
        }
        Ok(b)
    }

    fn query_info(&self, level: u16, path: &Path, m: Info, wide: bool) -> Result<Vec<u8>> {
        let mut b = Vec::new();
        match level {
            1 | 2 => {
                b.resize(if level == 1 { 22 } else { 26 }, 0);
                m.dos(&mut b);
            }
            0x101 | 0x3ec => {
                b.resize(40, 0);
                m.times(&mut b);
                set32(&mut b, 32, m.attrs.into());
            }
            0x102 | 0x3ed => {
                b.resize(24, 0);
                m.standard(&mut b);
            }
            0x103 | 0x3ef => b.resize(4, 0),
            0x104 | 0x107 | 0x3f1 => {
                if level == 0x107 {
                    b.resize(68, 0);
                    m.times(&mut b);
                    set32(&mut b, 32, m.attrs.into());
                    m.standard(&mut b[40..]);
                }
                let name = format!(
                    "\\{}",
                    path.strip_prefix(".")
                        .unwrap_or(path)
                        .to_string_lossy()
                        .replace('/', "\\")
                );
                let name = encode(&name, wide)?;
                b.extend((name.len() as u32).to_le_bytes());
                b.extend(name);
            }
            0x109 => {
                // Only the unnamed data stream is accessible.
                if !m.dir() {
                    let name = encode("::$DATA", true)?;
                    b.resize(24, 0);
                    set32(&mut b, 4, name.len() as u32);
                    set64(&mut b, 8, m.size);
                    set64(&mut b, 16, m.allocated());
                    b.extend(name);
                }
            }
            0x40a => {
                b.resize(56, 0);
                m.times(&mut b);
                set64(&mut b, 32, m.allocated());
                set64(&mut b, 40, m.size);
                set32(&mut b, 48, m.attrs.into());
            }
            _ => return Err(UNSUPPORTED),
        }
        Ok(b)
    }

    fn set_info(&mut self, level: u16, id: Option<u16>, path: Item, data: &[u8]) -> Result<()> {
        path.writable(&self.share)?;
        match level {
            0x101 | 0x3ec => {
                let t = quad(data, 16)?;
                if t != 0 && t != u64::MAX {
                    let n = t.checked_sub(116444736000000000).ok_or(INVALID)?;
                    let delta = std::time::Duration::new(n / 10000000, (n % 10000000) as u32 * 100);
                    self.set_modified(
                        &path,
                        std::time::UNIX_EPOCH.checked_add(delta).ok_or(INVALID)?,
                    )?;
                }
            }
            0x102 | 0x3f5 => {
                self.files
                    .get_mut(&id.ok_or(INVALID)?)
                    .ok_or(BAD_HANDLE)?
                    .delete = *data.first().ok_or(INVALID)? != 0;
            }
            0x103 | 0x3fb => {
                let _ = quad(data, 0)?;
            } // Allocation hint
            0x104 | 0x3fc => self
                .write_file(id.ok_or(INVALID)?)?
                .set_len(quad(data, 0)?)?,
            1 | 2 => self.set_dos_time(&path, data.get(8..).ok_or(INVALID)?)?,
            _ => return Err(UNSUPPORTED),
        }
        Ok(())
    }

    pub(super) fn transaction(&mut self, q: &Request<'_>) -> Result<Reply> {
        let w = q.words;
        let n = word(w, 18)?;
        let m = word(w, 22)?;
        if w.len() != 30 || w[26] != 1 || word(w, 0)? != n || word(w, 2)? != m {
            return Err(UNSUPPORTED);
        }
        let p = q.bytes(word(w, 20)?, n)?;
        let data = q.bytes(word(w, 24)?, m)?;
        let limit = usize::from(word(w, 6)?).min(MAX_IO);
        let sub = word(w, 28)?;
        let (params, bytes) = match sub {
            1 | 2 => self.find(q, sub == 1, p, limit)?,
            3 => (Vec::new(), self.fs_info(word(p, 0)?, q.wide)?),
            5..=8 => {
                let (fid, path, level) = if sub < 7 {
                    let name = terminated(p.get(6..).ok_or(INVALID)?, q.wide)?.0;
                    (None, self.share.path(&name)?, word(p, 0)?)
                } else {
                    let id = word(p, 0)?;
                    (
                        Some(id),
                        self.files
                            .get(&id)
                            .filter(|h| h.tree == q.tree)
                            .ok_or(BAD_HANDLE)?
                            .path
                            .clone(),
                        word(p, 2)?,
                    )
                };
                let info = if let Some(id) = fid {
                    self.handle_info(id)?
                } else {
                    self.share.info(&path)?
                };
                let bytes = if sub % 2 == 1 {
                    self.query_info(level, &path.name(&self.share), info, q.wide)?
                } else {
                    self.set_info(level, fid, path, data)?;
                    Vec::new()
                };
                (vec![0, 0], bytes)
            }
            _ => return Err(UNSUPPORTED),
        };
        if bytes.len() > limit {
            return Err(SMALL);
        }
        let mut r = Reply::new(10);
        let pos = q.reply_offset + 23;
        let param_at = pos.next_multiple_of(4);
        let data_at = (param_at + params.len()).next_multiple_of(4);
        for i in [0, 6] {
            set16(&mut r.words, i, params.len() as u16);
        }
        for i in [2, 12] {
            set16(&mut r.words, i, bytes.len() as u16);
        }
        if !params.is_empty() {
            set16(&mut r.words, 8, param_at as u16);
            r.data.resize(param_at - pos, 0);
            r.data.extend(params);
        }
        if !bytes.is_empty() {
            set16(&mut r.words, 14, data_at as u16);
            r.data.resize(data_at - pos, 0);
            r.data.extend(bytes);
        }
        Ok(r)
    }
}

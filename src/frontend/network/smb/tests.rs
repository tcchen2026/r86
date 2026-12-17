use super::*;
use std::fs;

fn request(cmd: u8, tree: u16, words: &[u8], data: &[u8]) -> Vec<u8> {
    let mut p = vec![0; 32];
    p[..4].copy_from_slice(b"\xffSMB");
    p[4] = cmd;
    set16(&mut p, 10, STATUS32);
    set16(&mut p, 24, tree);
    set16(&mut p, 28, USER);
    p.push((words.len() / 2) as u8);
    p.extend(words);
    p.extend((data.len() as u16).to_le_bytes());
    p.extend(data);
    p
}

fn send(s: &mut Session, cmd: u8, tree: u16, words: &[u8], data: &[u8]) -> Vec<u8> {
    let p = request(cmd, tree, words, data);
    let mut frame = (p.len() as u32).to_be_bytes().to_vec();
    frame.extend(p);
    assert!(s.receive(&frame));
    let reply = s.take(MAX_MESSAGE);
    assert_eq!(
        u32::from_be_bytes(reply[..4].try_into().unwrap()) as usize,
        reply.len() - 4
    );
    assert_eq!(&reply[4..9], &frame[4..9]);
    assert_eq!(dword(&reply, 9), Ok(0), "SMB command {cmd:02x}");
    reply[4..].to_vec()
}

#[test]
fn smb1_guest_trees_and_file_io() {
    let dir = std::env::temp_dir().join(format!("r86-smb-io-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut s = Session::new(Arc::new(Share::open(&dir).unwrap()), 445);
    let query = request(0x08, 1, &[], b"\x04\\guest.txt\0");
    assert_eq!(dword(&s.message(&query), 5), Ok(DENIED.0));
    let r = send(&mut s, 0x72, 0, &[], b"\x02LANMAN1.0\0\x02NT LM 0.12\0");
    assert_eq!(word(&r, 33), Ok(1));
    let mut setup = [0; 26];
    setup[0] = 0xff;
    let r = send(&mut s, 0x73, 0, &setup, &[0; 4]);
    assert_eq!(word(&r, 37), Ok(1));
    let tree = |s: &mut Session| {
        let r = send(
            s,
            0x75,
            0,
            &[0xff, 0, 0, 0, 0, 0, 1, 0],
            b"\0\\\\10.0.2.4\\Share\0A:\0",
        );
        word(&r, 24).unwrap()
    };
    let a = tree(&mut s);
    let b = tree(&mut s);
    assert_ne!(a, b);
    let r = send(&mut s, 0x03, a, &[0; 6], b"\x04\\Guest.txt\0");
    let fid = word(&r, 33).unwrap();
    let mut w = [0; 10];
    set16(&mut w, 0, fid);
    set16(&mut w, 2, 5);
    let write = |tree| request(0x0b, tree, &w, b"\x01\x05\0hello");
    assert_eq!(dword(&s.message(&write(b)), 5), Ok(BAD_HANDLE.0));
    send(&mut s, 0x71, b, &[], &[]);
    assert_eq!(dword(&s.message(&write(b)), 5), Ok(BAD_TREE.0));
    assert_eq!(dword(&s.message(&write(a)), 5), Ok(0));
    assert_eq!(fs::read(dir.join("Guest.txt")).unwrap(), b"hello");
    let r = send(&mut s, 0x0a, a, &w, &[]);
    assert_eq!(&r[48..], b"hello");
    send(
        &mut s,
        0x04,
        a,
        &[fid as u8, (fid >> 8) as u8, 0, 0, 0, 0],
        &[],
    );
    send(&mut s, 0x06, a, &[0, 0], b"\x04\\GUEST.TXT\0");
    assert!(!dir.join("Guest.txt").exists());
    assert!(!s.receive(&[0, 1, 0, 0]));
    drop(s);
    fs::remove_dir(dir).unwrap();
}

#[test]
fn paths_and_encodings_are_confined_to_the_share() {
    let dir = std::env::temp_dir().join(format!("r86-smb-path-{}", std::process::id()));
    let root = dir.join("Share");
    fs::create_dir(&dir).unwrap();
    fs::create_dir(&root).unwrap();
    let share = Share::open(&root).unwrap();
    for path in [
        r"..\secret",
        r"\..\outside",
        r"\\server\share",
        r"C:\x",
        "../file",
        "file:stream",
        "NUL.txt",
        "COM1",
        "a.",
    ] {
        assert!(share.path(path).is_err(), "{path}");
    }
    let name = "目录\\Café.txt";
    assert_eq!(decode(&encode(name, true).unwrap(), true).unwrap(), name);
    let oem: Vec<u8> = (128..=255).collect();
    assert_eq!(encode(&decode(&oem, false).unwrap(), false).unwrap(), oem);
    assert!(decode(&[0, 0xd8], true).is_err());
    fs::write(root.join("Café.txt"), b"sample").unwrap();
    let path = share.path("\\CAFÉ.TXT").unwrap();
    assert_eq!(share.info(&path).unwrap().size, 6);
    #[cfg(unix)]
    {
        fs::write(dir.join("outside"), b"private").unwrap();
        std::os::unix::fs::symlink("..", root.join("link")).unwrap();
        fs::hard_link(dir.join("outside"), root.join("alias")).unwrap();
        assert!(share.path(r"link\outside").is_err());
        assert!(share.path("alias").is_err());
        assert!(Share::open(&root.join("link")).is_err());
    }
    drop(share);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_folder_allows_boot_but_rejects_a_new_grant() {
    use crate::network::SharedFolder;
    let dir = std::env::temp_dir().join(format!("r86-available-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut folder = SharedFolder::new(dir.join("missing"));
    folder.read_only = false;
    assert!(Share::folders(std::slice::from_ref(&folder)).is_err());
    let mut warnings = Vec::new();
    let empty = Share::at_boot(std::slice::from_ref(&folder), |w| warnings.push(w));
    assert_eq!(warnings.len(), 1);
    assert!(empty.path("README.TXT").is_ok());
    let docs = dir.join("Docs");
    fs::create_dir(&docs).unwrap();
    let mut changed = folder.clone();
    changed.change_path(docs);
    assert_eq!(changed.name, folder.name);
    assert!(changed.read_only);
    changed.name = "Docs".into();
    let folders = [folder, changed];
    let partial = Share::at_boot(&folders, |w| warnings.push(w));
    assert_eq!(warnings.len(), 2);
    assert!(partial.path("Docs").is_ok());
    assert!(partial.path("missing").is_err());
    assert!(partial.path("README.TXT").is_err());
    assert!(!dir.join("missing").exists());
    drop(partial);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn managed_drive_lists_readme_and_enforces_per_folder_access() {
    use crate::network::SharedFolder;
    let dir = std::env::temp_dir().join(format!("r86-folders-{}", std::process::id()));
    let docs = dir.join("Documents");
    let out = dir.join("Output");
    fs::create_dir_all(&docs).unwrap();
    fs::create_dir(&out).unwrap();
    fs::write(docs.join("file.txt"), b"sample").unwrap();
    let mut s = Session::new(Arc::new(Share::folders(&[]).unwrap()), 445);
    s.logged_in = true;
    s.trees.push(1);
    let status = |s: &mut Session, cmd, w: &[u8], data: &[u8]| {
        dword(&s.message(&request(cmd, 1, w, data)), 5).unwrap()
    };
    let find = |s: &mut Session| {
        let mut w = [0; 30];
        let mut p = [0; 12].to_vec();
        set16(&mut p, 0, 16);
        set16(&mut p, 2, 16);
        set16(&mut p, 4, 1);
        set16(&mut p, 6, 0x103);
        p.extend(b"\\*.*\0");
        set16(&mut w, 0, p.len() as u16);
        set16(&mut w, 6, 1024);
        set16(&mut w, 18, p.len() as u16);
        set16(&mut w, 20, 65);
        w[26] = 1;
        set16(&mut w, 28, 1);
        send(s, 0x32, 1, &w, &p)
    };
    let read = |s: &mut Session, name: &[u8]| {
        let response = send(s, 2, 1, &[0; 4], name);
        assert_eq!(word(&response, 35).unwrap() & 1, 1);
        let mut w = [0; 10];
        set16(&mut w, 0, word(&response, 33).unwrap());
        set16(&mut w, 2, 1024);
        let bytes = send(s, 0x0a, 1, &w, &[])[48..].to_vec();
        set16(&mut w, 2, 0);
        assert_eq!(status(s, 0x0b, &w, &[1, 0, 0]), DENIED.0);
        (w, bytes)
    };
    assert!(find(&mut s).windows(10).any(|v| v == b"README.TXT"));
    let (_, bytes) = read(&mut s, b"\x04\\readme.txt\0");
    assert!(String::from_utf8(bytes).unwrap().contains("Shared Folders"));
    assert_eq!(status(&mut s, 3, &[0; 6], b"\x04\\README.TXT\0"), DENIED.0);
    let mut folders = [
        SharedFolder::new(docs.clone()),
        SharedFolder::new(out.clone()),
    ];
    folders[0].name = "Docs".into();
    folders[1].read_only = false;
    s.replace_share(Arc::new(Share::folders(&folders).unwrap()));
    let listing = find(&mut s);
    for name in [b"Docs".as_slice(), b"Output"] {
        assert!(listing.windows(name.len()).any(|v| v == name));
    }
    assert_eq!(status(&mut s, 8, &[], b"\x04\\README.TXT\0"), NOT_FOUND.0);
    let (w, bytes) = read(&mut s, b"\x04\\DOCS\\FILE.TXT\0");
    assert_eq!(bytes, b"sample");
    let mut write = w;
    set16(&mut write, 2, 1);
    assert_eq!(status(&mut s, 0x0b, &write, b"\x01\x01\0x"), DENIED.0);
    for command in [0x03, 0x06, 0x09] {
        assert_eq!(
            status(&mut s, command, &[0; 6], b"\x04\\Docs\\file.txt\0"),
            DENIED.0
        );
    }
    assert_eq!(status(&mut s, 0, &[], b"\x04\\Docs\\child\0"), DENIED.0);
    assert_eq!(status(&mut s, 1, &[], b"\x04\\Output\0"), DENIED.0);
    let mut nt = [0; 48];
    nt[0] = 0xff;
    let file = b"Docs\\file.txt";
    set16(&mut nt, 5, file.len() as u16);
    set32(&mut nt, 35, 1);
    set32(&mut nt, 39, 0x1000);
    assert_eq!(status(&mut s, 0xa2, &nt, file), DENIED.0);
    let r = send(&mut s, 3, 1, &[0; 6], b"\x04\\Output\\new\0");
    set16(&mut write, 0, word(&r, 33).unwrap());
    send(&mut s, 0x0b, 1, &write, b"\x01\x01\0x");
    assert_eq!(
        status(&mut s, 7, &[0; 2], b"\x04\\Output\\new\0\x04\\Docs\\new\0"),
        DENIED.0
    );
    folders[1].read_only = true;
    s.replace_share(Arc::new(Share::folders(&folders).unwrap()));
    assert_eq!(status(&mut s, 0x0b, &write, b"\x01\x01\0y"), BAD_HANDLE.0);
    assert_eq!(fs::read(out.join("new")).unwrap(), b"x");
    assert_eq!(fs::read(docs.join("file.txt")).unwrap(), b"sample");
    assert_eq!(fs::read_dir(&docs).unwrap().count(), 1);
    for invalid in [
        r"Docs\..\Output\new",
        r"Output\\file",
        r"\secret",
        r"Docs\NUL",
    ] {
        assert!(s.share.path(invalid).is_err());
    }
    folders[1].name = "DOCS".into();
    assert!(Share::folders(&folders).is_err());
    folders[1] = SharedFolder::new(dir.clone());
    assert!(Share::folders(&folders).is_err());
    drop(s);
    fs::remove_dir_all(dir).unwrap();
}

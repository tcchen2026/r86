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

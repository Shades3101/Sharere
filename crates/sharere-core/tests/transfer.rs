//! End-to-end tests: two real nodes in one process, talking over loopback.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use sharere_core::{
    proto::{self, Entry, EntryKind, Offer, Reply},
    transfer::{self, partial_dir},
    wire, AcceptMode, Event, Node, NodeConfig, TransferError,
};

struct Peer {
    node: Node,
    dl: PathBuf,
    _dir: tempfile::TempDir,
}

async fn peer(name: &str, mode: AcceptMode) -> Peer {
    let dir = tempfile::tempdir().unwrap();
    let mut c = NodeConfig::new(dir.path().join("data"));
    c.device_name = name.to_string();
    c.download_dir = dir.path().join("dl");
    c.accept_mode = mode;
    let node = Node::start(c).await.unwrap();
    Peer { node, dl: dir.path().join("dl"), _dir: dir }
}

fn loopback(n: &Node) -> SocketAddr {
    let port = n.local_addrs().iter().find(|a| a.is_ipv4()).expect("an IPv4 address").port();
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// Make `a` and `b` able to reach each other without mDNS.
fn link(a: &Node, b: &Node) {
    a.remember_addrs(b.id(), &[loopback(b)]);
    b.remember_addrs(a.id(), &[loopback(a)]);
}

/// Answers every pairing prompt on `n` with `accept`; returns the codes shown.
fn auto_confirm(n: &Node, accept: bool) -> tokio::task::JoinHandle<Vec<String>> {
    let mut ev = n.events();
    let n = n.clone();
    tokio::spawn(async move {
        let mut codes = vec![];
        while let Ok(e) = ev.recv().await {
            match e {
                Event::PairCode { pair_id, code, .. } => {
                    codes.push(code);
                    n.confirm_pair(&pair_id, accept);
                }
                Event::PairFinished { .. } => return codes,
                _ => {}
            }
        }
        codes
    })
}

/// Links and pairs `a` with `b` through the real pairing protocol.
async fn pair_up(a: &Node, b: &Node) {
    link(a, b);
    let ca = auto_confirm(a, true);
    let cb = auto_confirm(b, true);
    tokio::time::timeout(T, a.pair(b.id())).await.unwrap().unwrap();
    let (ca, cb) = (ca.await.unwrap(), cb.await.unwrap());
    assert_eq!(ca.len(), 1);
    assert_eq!(ca, cb, "both screens must show the same code");
    assert!(a.is_paired(&b.id()) && b.is_paired(&a.id()));
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

const T: Duration = Duration::from_secs(60);

#[tokio::test]
async fn sends_files_and_folders() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;

    let src = tempfile::tempdir().unwrap();
    let big = pattern(5 * 1024 * 1024 + 123, 7);
    write(&src.path().join("big.bin"), &big);
    write(&src.path().join("Album/one.txt"), b"one");
    write(&src.path().join("Album/deep/er/two.txt"), b"two");
    write(&src.path().join("Album/empty.txt"), b"");
    std::fs::create_dir_all(src.path().join("Album/empty-dir")).unwrap();
    filetime::set_file_mtime(src.path().join("Album/one.txt"), filetime::FileTime::from_unix_time(1_600_000_000, 0))
        .unwrap();

    let paths = vec![src.path().join("big.bin"), src.path().join("Album")];
    tokio::time::timeout(T, a.node.send_paths(b.node.id(), &paths)).await.unwrap().unwrap();

    assert_eq!(std::fs::read(b.dl.join("big.bin")).unwrap(), big);
    assert_eq!(std::fs::read(b.dl.join("Album/one.txt")).unwrap(), b"one");
    assert_eq!(std::fs::read(b.dl.join("Album/deep/er/two.txt")).unwrap(), b"two");
    assert_eq!(std::fs::read(b.dl.join("Album/empty.txt")).unwrap(), b"");
    assert!(b.dl.join("Album/empty-dir").is_dir());
    let mtime =
        filetime::FileTime::from_last_modification_time(&std::fs::metadata(b.dl.join("Album/one.txt")).unwrap());
    assert_eq!(mtime.unix_seconds(), 1_600_000_000);
    // Partial folder is cleaned up.
    let leftovers: Vec<_> = std::fs::read_dir(b.dl.join(transfer::PARTIAL_DIR)).unwrap().collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test]
async fn existing_names_get_numbered() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("note.txt"), b"new");
    write(&b.dl.join("note.txt"), b"old");

    a.node.send_paths(b.node.id(), &[src.path().join("note.txt")]).await.unwrap();
    assert_eq!(std::fs::read(b.dl.join("note.txt")).unwrap(), b"old");
    assert_eq!(std::fs::read(b.dl.join("note (1).txt")).unwrap(), b"new");
}

#[tokio::test]
async fn sends_text() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let mut ev = b.node.events();
    a.node.send_text(b.node.id(), "hello from A ✓".into()).await.unwrap();
    let text = tokio::time::timeout(T, async {
        loop {
            if let Ok(Event::TextReceived { text, from_name, .. }) = ev.recv().await {
                assert_eq!(from_name, "A");
                return text;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(text, "hello from A ✓");
}

#[tokio::test]
async fn ask_mode_accept_and_decline() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Ask).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("x.txt"), b"x");

    for accept in [false, true] {
        let mut ev = b.node.events();
        let bn = b.node.clone();
        let responder = tokio::spawn(async move {
            loop {
                if let Ok(Event::Incoming { transfer }) = ev.recv().await {
                    assert_eq!(transfer.peer_name, "A");
                    assert_eq!(transfer.files, 1);
                    assert!(bn.respond(&transfer.id, accept));
                    return;
                }
            }
        });
        let res = tokio::time::timeout(T, a.node.send_paths(b.node.id(), &[src.path().join("x.txt")])).await.unwrap();
        responder.await.unwrap();
        if accept {
            res.unwrap();
            assert_eq!(std::fs::read(b.dl.join("x.txt")).unwrap(), b"x");
        } else {
            let err = res.unwrap_err();
            assert!(matches!(err.downcast_ref::<TransferError>(), Some(TransferError::Declined(_))), "{err:#}");
            assert!(!b.dl.join("x.txt").exists());
        }
    }
}

/// Simulate an interrupted transfer: the receiver already has the first
/// half of the file from an earlier attempt with the same transfer id.
#[tokio::test]
async fn resumes_from_partial_file() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    let data = pattern(8 * 1024 * 1024, 3);
    write(&src.path().join("movie.mp4"), &data);

    let sel = transfer::collect(&[src.path().join("movie.mp4")]).unwrap();
    let id: proto::TransferId = [9; 16];
    let pdir = partial_dir(&b.dl, &a.node.id(), &id);
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("manifest"), postcard::to_allocvec(&sel.entries).unwrap()).unwrap();
    let half = data.len() / 2;
    std::fs::write(pdir.join("0.part"), &data[..half]).unwrap();

    let mut ev = a.node.events();
    a.node.send_selection_with_id(b.node.id(), sel, None, Some(id)).await.unwrap();
    assert_eq!(std::fs::read(b.dl.join("movie.mp4")).unwrap(), data);
    // The sender's first progress report starts at (or after) the resume point.
    let mut first = None;
    while let Ok(e) = ev.try_recv() {
        if let Event::Progress { done, .. } = e {
            first.get_or_insert(done);
        }
    }
    assert!(first.unwrap() >= half as u64);
}

/// A corrupted partial file must be detected by the hash check, reported as
/// a failure, and cleaned so the next attempt starts fresh.
#[tokio::test]
async fn detects_corrupted_partial_and_recovers() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    let data = pattern(1024 * 1024, 5);
    write(&src.path().join("doc.pdf"), &data);
    let sel = transfer::collect(&[src.path().join("doc.pdf")]).unwrap();
    let id: proto::TransferId = [4; 16];
    let pdir = partial_dir(&b.dl, &a.node.id(), &id);
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("manifest"), postcard::to_allocvec(&sel.entries).unwrap()).unwrap();
    std::fs::write(pdir.join("0.part"), vec![0xFF; 1000]).unwrap(); // garbage prefix

    let err = a.node.send_selection_with_id(b.node.id(), sel.clone(), None, Some(id)).await.unwrap_err();
    assert!(format!("{err:#}").contains("corrupted"), "{err:#}");
    assert!(!b.dl.join("doc.pdf").exists());

    a.node.send_selection_with_id(b.node.id(), sel, None, Some(id)).await.unwrap();
    assert_eq!(std::fs::read(b.dl.join("doc.pdf")).unwrap(), data);
}

/// A hostile peer offering "../evil.txt" is declined and nothing is written.
#[tokio::test]
async fn rejects_path_traversal() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    for bad in ["../evil.txt", "/abs.txt", "ok/../../evil.txt", "CON", "a\\..\\b"] {
        let conn = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
        let (mut s, mut r) = conn.open_bi().await.unwrap();
        let offer = Offer {
            transfer_id: [1; 16],
            sender_name: "evil".into(),
            entries: vec![Entry {
                path: bad.into(),
                kind: EntryKind::File { size: 4 },
                mtime: None,
                executable: false,
            }],
            text: None,
        };
        wire::write_frame(&mut s, &offer).await.unwrap();
        let reply: Reply = wire::expect_frame(&mut r).await.unwrap();
        assert!(matches!(reply, Reply::Decline { .. }), "{bad}: {reply:?}");
        conn.close(0u32.into(), b"");
    }
    assert!(!b.dl.parent().unwrap().join("evil.txt").exists());
}

#[tokio::test]
async fn many_small_files() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    let n = 2000;
    for i in 0..n {
        write(&src.path().join(format!("Code/d{}/f{i}.txt", i % 37)), format!("file {i}").as_bytes());
    }
    tokio::time::timeout(T, a.node.send_paths(b.node.id(), &[src.path().join("Code")])).await.unwrap().unwrap();
    for i in (0..n).step_by(97) {
        assert_eq!(
            std::fs::read_to_string(b.dl.join(format!("Code/d{}/f{i}.txt", i % 37))).unwrap(),
            format!("file {i}")
        );
    }
}

#[tokio::test]
async fn receiver_cancel_is_reported_to_sender() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("huge.bin"), &pattern(256 * 1024 * 1024, 1));
    let mut ev = b.node.events();
    let bn = b.node.clone();
    tokio::spawn(async move {
        loop {
            if let Ok(Event::Progress { id, done, .. }) = ev.recv().await {
                if done > 0 {
                    bn.cancel(&id);
                    return;
                }
            }
        }
    });
    let err = tokio::time::timeout(T, a.node.send_paths(b.node.id(), &[src.path().join("huge.bin")]))
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(err.downcast_ref::<TransferError>(), Some(TransferError::Cancelled)), "{err:#}");
    assert!(!b.dl.join("huge.bin").exists());
}

#[tokio::test]
async fn unpaired_devices_cannot_send() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    link(&a.node, &b.node);
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("x.txt"), b"x");
    // The app refuses locally...
    let err = a.node.send_paths(b.node.id(), &[src.path().join("x.txt")]).await.unwrap_err();
    assert!(format!("{err:#}").contains("isn't paired"), "{err:#}");
    // ...and the receiver refuses a hand-made connection before reading anything.
    let conn = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
    let reason = conn.closed().await;
    assert!(format!("{reason}").contains("not paired"), "{reason}");
    assert!(!b.dl.exists());
}

#[tokio::test]
async fn pairing_needs_both_confirmations() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    link(&a.node, &b.node);
    let ca = auto_confirm(&a.node, true);
    let cb = auto_confirm(&b.node, false); // B says the code doesn't match
    let err = tokio::time::timeout(T, a.node.pair(b.node.id())).await.unwrap().unwrap_err();
    assert!(format!("{err:#}").contains("other device"), "{err:#}");
    ca.await.unwrap();
    cb.await.unwrap();
    assert!(!a.node.is_paired(&b.node.id()));
    assert!(!b.node.is_paired(&a.node.id()));
}

#[tokio::test]
async fn forgotten_device_is_rejected() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("x.txt"), b"x");
    a.node.send_paths(b.node.id(), &[src.path().join("x.txt")]).await.unwrap();

    assert!(b.node.forget(&a.node.id()).unwrap());
    let err = a.node.send_paths(b.node.id(), &[src.path().join("x.txt")]).await.unwrap_err();
    assert!(format!("{err:#}").contains("pair them again"), "{err:#}");
}

#[tokio::test]
async fn pairing_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = |n: &str| {
        let mut c = NodeConfig::new(dir.path().join(n));
        c.device_name = n.into();
        c.download_dir = dir.path().join(format!("{n}-dl"));
        c
    };
    let a = Node::start(cfg("A")).await.unwrap();
    let b = Node::start(cfg("B")).await.unwrap();
    pair_up(&a, &b).await;
    let b_id = b.id();
    a.shutdown().await;
    let a2 = Node::start(cfg("A")).await.unwrap();
    assert!(a2.is_paired(&b_id));
    assert_eq!(a2.paired()[0].name, "B");
    let dev = a2.devices().borrow().get(&b_id).cloned().unwrap();
    assert!(dev.paired);
}

/// Regression: sending to a paired device that is switched off used to hang
/// forever. It must fail quickly with a helpful message.
#[tokio::test]
async fn offline_device_fails_fast() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    b.node.shutdown().await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("x.txt"), b"x");
    let start = std::time::Instant::now();
    let err =
        tokio::time::timeout(Duration::from_secs(30), a.node.send_paths(b.node.id(), &[src.path().join("x.txt")]))
            .await
            .expect("must not hang")
            .unwrap_err();
    assert!(format!("{err:#}").contains("couldn't reach"), "{err:#}");
    assert!(start.elapsed() < Duration::from_secs(15), "took {:?}", start.elapsed());
}

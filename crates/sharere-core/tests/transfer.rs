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

/// Test devices join their own discovery group, so they never show up in
/// real Sharere apps on this network.
fn test_config(data_dir: std::path::PathBuf) -> NodeConfig {
    let mut c = NodeConfig::new(data_dir);
    c.mdns_service = sharere_core::node::TEST_MDNS_SERVICE.into();
    c
}

/// Tests that move hundreds of MB take turns, so they don't slow the
/// others past their time limits.
static HEAVY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Peer {
    node: Node,
    dl: PathBuf,
    _dir: tempfile::TempDir,
}

async fn peer(name: &str, mode: AcceptMode) -> Peer {
    let dir = tempfile::tempdir().unwrap();
    let mut c = test_config(dir.path().join("data"));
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
                    n.confirm_pair_own(&pair_id, accept, true);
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
    transfer::set_mtime(&src.path().join("Album/one.txt"), filetime::FileTime::from_unix_time(1_600_000_000, 0))
        .unwrap();

    let paths = vec![src.path().join("big.bin"), src.path().join("Album")];
    tokio::time::timeout(T, a.node.send_paths(b.node.id(), &paths)).await.unwrap().unwrap();

    assert_eq!(std::fs::read(b.dl.join("A").join("big.bin")).unwrap(), big);
    assert_eq!(std::fs::read(b.dl.join("A").join("Album/one.txt")).unwrap(), b"one");
    assert_eq!(std::fs::read(b.dl.join("A").join("Album/deep/er/two.txt")).unwrap(), b"two");
    assert_eq!(std::fs::read(b.dl.join("A").join("Album/empty.txt")).unwrap(), b"");
    assert!(b.dl.join("A").join("Album/empty-dir").is_dir());
    let mtime = std::fs::metadata(b.dl.join("A").join("Album/one.txt")).unwrap().modified().unwrap();
    assert_eq!(mtime.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1_600_000_000);
    // Partial folder is cleaned up.
    assert!(!b.dl.join(transfer::PARTIAL_DIR).exists());
}

#[tokio::test]
async fn existing_names_get_numbered() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("note.txt"), b"new");
    write(&b.dl.join("A").join("note.txt"), b"old");

    a.node.send_paths(b.node.id(), &[src.path().join("note.txt")]).await.unwrap();
    assert_eq!(std::fs::read(b.dl.join("A").join("note.txt")).unwrap(), b"old");
    assert_eq!(std::fs::read(b.dl.join("A").join("note (1).txt")).unwrap(), b"new");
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
            assert_eq!(std::fs::read(b.dl.join("A").join("x.txt")).unwrap(), b"x");
        } else {
            let err = res.unwrap_err();
            assert!(matches!(err.downcast_ref::<TransferError>(), Some(TransferError::Declined(_))), "{err:#}");
            assert!(!b.dl.join("A").join("x.txt").exists());
        }
    }
}

/// A device paired without "this is my own device" asks first; switching it
/// to "accept without asking" applies from the next offer.
#[tokio::test]
async fn per_device_choice_to_ask() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    link(&a.node, &b.node);
    let ca = auto_confirm(&a.node, true);
    // B's user confirms the code but doesn't say it's their own device.
    let mut bev = b.node.events();
    let bn = b.node.clone();
    let cb = tokio::spawn(async move {
        while let Ok(e) = bev.recv().await {
            match e {
                Event::PairCode { pair_id, .. } => {
                    bn.confirm_pair_own(&pair_id, true, false);
                }
                Event::PairFinished { .. } => return,
                _ => {}
            }
        }
    });
    tokio::time::timeout(T, a.node.pair(b.node.id())).await.unwrap().unwrap();
    ca.await.unwrap();
    cb.await.unwrap();
    assert!(!b.node.paired()[0].auto_accept, "B asks before taking A's files");
    assert!(a.node.paired()[0].auto_accept, "A's answer is its own");

    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("x.txt"), b"x");
    let mut ev = b.node.events();
    let bn = b.node.clone();
    let responder = tokio::spawn(async move {
        loop {
            if let Ok(Event::Incoming { transfer }) = ev.recv().await {
                assert!(bn.respond(&transfer.id, true));
                return;
            }
        }
    });
    tokio::time::timeout(T, a.node.send_paths(b.node.id(), &[src.path().join("x.txt")])).await.unwrap().unwrap();
    responder.await.unwrap();

    assert!(b.node.set_auto_accept(&a.node.id(), true).unwrap());
    assert!(b.node.paired()[0].auto_accept);
    let mut ev = b.node.events();
    tokio::time::timeout(T, a.node.send_paths(b.node.id(), &[src.path().join("x.txt")])).await.unwrap().unwrap();
    while let Ok(e) = ev.try_recv() {
        assert!(!matches!(e, Event::Incoming { .. }), "no question this time");
    }
    assert!(b.dl.join("A").join("x (1).txt").exists());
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
    assert_eq!(std::fs::read(b.dl.join("A").join("movie.mp4")).unwrap(), data);
    // The sender's first progress report starts at (or after) the resume point.
    let mut first = None;
    while let Ok(e) = ev.try_recv() {
        // (A busy machine can report "0" once before the receiver answers.)
        if let Event::Progress { done, .. } = e {
            if done > 0 {
                first.get_or_insert(done);
            }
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
    assert!(!b.dl.join("A").join("doc.pdf").exists());

    a.node.send_selection_with_id(b.node.id(), sel, None, Some(id)).await.unwrap();
    assert_eq!(std::fs::read(b.dl.join("A").join("doc.pdf")).unwrap(), data);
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
            features: 0,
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
            std::fs::read_to_string(b.dl.join("A").join(format!("Code/d{}/f{i}.txt", i % 37))).unwrap(),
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
    assert!(!b.dl.join("A").join("huge.bin").exists());
    // A cancelled transfer leaves no hidden half-received data behind.
    let partial = b.dl.join(transfer::PARTIAL_DIR);
    for _ in 0..50 {
        if !partial.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!partial.exists(), "partial data must be removed after a cancel");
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
        let mut c = test_config(dir.path().join(n));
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
    // Worst case: 4 s waiting for discovery + 10 s connect timeout; the
    // rest is slack for slow CI machines (a hang would take minutes).
    assert!(start.elapsed() < Duration::from_secs(20), "took {:?}", start.elapsed());
}

/// Regression: Cancel used to be ignored while the first connection attempt
/// (or a retry back-off) was in progress.
#[tokio::test]
async fn cancel_while_connecting_stops_the_send() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    b.node.shutdown().await; // B is gone: connecting will hang until the timeout
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("x.txt"), b"x");
    let mut ev = a.node.events();
    let an = a.node.clone();
    tokio::spawn(async move {
        while let Ok(e) = ev.recv().await {
            // Cancel at once: under load, connecting to the stopped device
            // sometimes fails within a few hundred ms. (With the old bug the
            // cancel was ignored until connecting gave up, after 10 s.)
            if let Event::Started { transfer } = e {
                assert!(an.cancel(&transfer.id), "cancel must find the transfer while it connects");
                return;
            }
        }
    });
    let start = std::time::Instant::now();
    let err = a.node.send_paths(b.node.id(), &[src.path().join("x.txt")]).await.unwrap_err();
    assert!(matches!(err.downcast_ref::<TransferError>(), Some(TransferError::Cancelled)), "{err:#}");
    assert!(start.elapsed() < Duration::from_secs(8), "cancel took {:?}", start.elapsed());
}

/// Regression: the receiver's "accept?" prompt stayed open after the sender
/// cancelled.
#[tokio::test]
async fn sender_cancel_withdraws_the_prompt() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Ask).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("x.txt"), b"x");
    let mut aev = a.node.events();
    let an = a.node.clone();
    tokio::spawn(async move {
        while let Ok(e) = aev.recv().await {
            if let Event::Started { transfer } = e {
                tokio::time::sleep(Duration::from_millis(1500)).await; // B is showing its prompt
                an.cancel(&transfer.id);
                return;
            }
        }
    });
    let mut bev = b.node.events();
    let paths = [src.path().join("x.txt")];
    let send = a.node.send_paths(b.node.id(), &paths);
    let withdrawn = async {
        let mut asked = None;
        loop {
            match bev.recv().await.unwrap() {
                Event::Incoming { transfer } => asked = Some(transfer.id),
                Event::Cancelled { id } if Some(&id) == asked.as_ref() => return,
                _ => {}
            }
        }
    };
    let (res, ()) = tokio::time::timeout(T, async { tokio::join!(send, withdrawn) }).await.expect("prompt withdrawn");
    assert!(res.is_err());
    assert!(b.node.pending_offers().is_empty());
}

/// Regression: if the sender missed the final "done" message and retried,
/// everything was sent again and saved as a duplicate "name (1)".
#[tokio::test]
async fn retry_of_finished_transfer_is_not_duplicated() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("once.txt"), b"once");
    let sel = transfer::collect(&[src.path().join("once.txt")]).unwrap();
    let id: proto::TransferId = [5; 16];
    a.node.send_selection_with_id(b.node.id(), sel.clone(), None, Some(id)).await.unwrap();
    a.node.send_selection_with_id(b.node.id(), sel, None, Some(id)).await.unwrap();
    assert!(b.dl.join("A").join("once.txt").exists());
    assert!(!b.dl.join("A").join("once (1).txt").exists());
}

#[tokio::test]
async fn hidden_device_refuses_pairing() {
    let a = peer("A", AcceptMode::Auto).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = test_config(dir.path().join("data"));
    c.advertise = false;
    c.download_dir = dir.path().join("dl");
    let hidden = Node::start(c).await.unwrap();
    link(&a.node, &hidden);
    let err = tokio::time::timeout(T, a.node.pair(hidden.id())).await.unwrap().unwrap_err();
    assert!(format!("{err:#}").contains("isn't accepting pairing"), "{err:#}");
    assert!(!hidden.is_paired(&a.node.id()));
}

/// Regression: forgetting a device didn't stop a transfer it was running.
#[tokio::test]
async fn forgetting_stops_a_running_transfer() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("big.bin"), &pattern(256 * 1024 * 1024, 9));
    let mut ev = b.node.events();
    let (bn, aid) = (b.node.clone(), a.node.id());
    tokio::spawn(async move {
        while let Ok(e) = ev.recv().await {
            if let Event::Progress { done, .. } = e {
                if done > 0 {
                    bn.forget(&aid).unwrap();
                    return;
                }
            }
        }
    });
    let err = tokio::time::timeout(T, a.node.send_paths(b.node.id(), &[src.path().join("big.bin")]))
        .await
        .unwrap()
        .unwrap_err();
    assert!(format!("{err:#}").contains("pair them again"), "{err:#}");
    assert!(!b.dl.join("A").join("big.bin").exists());
}

/// Regression: changing one small file used to throw away the partial data
/// of every other file when the user pressed "Try again".
#[tokio::test]
async fn resume_keeps_unchanged_files_when_selection_changes() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    let big = pattern(4 * 1024 * 1024, 2);
    write(&src.path().join("Set/big.bin"), &big);
    write(&src.path().join("Set/notes.txt"), b"v1");
    let sel1 = transfer::collect(&[src.path().join("Set")]).unwrap();
    let id: proto::TransferId = [7; 16];
    let pdir = partial_dir(&b.dl, &a.node.id(), &id);
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("manifest"), postcard::to_allocvec(&sel1.entries).unwrap()).unwrap();
    let big_idx = sel1.entries.iter().position(|e| e.path == "Set/big.bin").unwrap();
    let half = big.len() / 2;
    std::fs::write(pdir.join(format!("{big_idx}.part")), &big[..half]).unwrap();

    // The user edits the small file, then tries again.
    write(&src.path().join("Set/notes.txt"), b"version two");
    transfer::set_mtime(&src.path().join("Set/notes.txt"), filetime::FileTime::from_unix_time(1_700_000_000, 0))
        .unwrap();
    let sel2 = transfer::collect(&[src.path().join("Set")]).unwrap();
    assert_ne!(sel1.entries, sel2.entries);

    let mut ev = a.node.events();
    a.node.send_selection_with_id(b.node.id(), sel2, None, Some(id)).await.unwrap();
    assert_eq!(std::fs::read(b.dl.join("A").join("Set/big.bin")).unwrap(), big);
    assert_eq!(std::fs::read(b.dl.join("A").join("Set/notes.txt")).unwrap(), b"version two");
    let mut first = None;
    while let Ok(e) = ev.try_recv() {
        // (A busy machine can report "0" once before the receiver answers.)
        if let Event::Progress { done, .. } = e {
            if done > 0 {
                first.get_or_insert(done);
            }
        }
    }
    assert!(first.unwrap() >= half as u64, "the big file's partial data must be kept");
}

/// Speaks the wire protocol by hand, as a paired device with odd software
/// would: an absurd file date must be ignored (it used to be able to crash
/// the receiver on Windows), and a wrong checksum must be refused.
#[tokio::test]
async fn hand_made_transfers_absurd_date_and_bad_checksum() {
    use sharere_core::proto::{Done, FileHeader, Outcome};
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;

    for (n, good_hash) in [(1u8, true), (2u8, false)] {
        let name = format!("hand{n}.bin");
        let conn = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
        let (mut s, mut r) = conn.open_bi().await.unwrap();
        let offer = Offer {
            transfer_id: [n; 16],
            sender_name: "A".into(),
            entries: vec![Entry {
                path: name.clone(),
                kind: EntryKind::File { size: 4 },
                mtime: Some(i64::MAX),
                executable: false,
            }],
            text: None,
            features: 0,
        };
        wire::write_frame(&mut s, &offer).await.unwrap();
        let reply: Reply = wire::expect_frame(&mut r).await.unwrap();
        assert!(matches!(reply, Reply::Accept { ref offsets } if offsets == &[0]), "{reply:?}");
        let mut u = conn.open_uni().await.unwrap();
        wire::write_frame(&mut u, &FileHeader { index: 0, offset: 0, len: 4 }).await.unwrap();
        u.write_all(b"abcd").await.unwrap();
        let hash = if good_hash { *blake3::hash(b"abcd").as_bytes() } else { [0u8; 32] };
        u.write_all(&hash).await.unwrap();
        u.finish().unwrap();
        wire::write_frame(&mut s, &Done { files: 1 }).await.unwrap();
        s.finish().unwrap();
        let outcome: Outcome = tokio::time::timeout(T, wire::expect_frame(&mut r)).await.unwrap().unwrap();
        if good_hash {
            assert_eq!(outcome, Outcome::Ok);
            assert_eq!(std::fs::read(b.dl.join("A").join(&name)).unwrap(), b"abcd");
        } else {
            assert!(matches!(outcome, Outcome::Failed { ref reason } if reason.contains("corrupted")), "{outcome:?}");
            assert!(!b.dl.join("A").join(&name).exists());
        }
        conn.close(0u32.into(), b"");
    }
}

/// Regression: a connection that started pairing and then went silent used
/// to block every later pairing attempt.
#[tokio::test]
async fn idle_pairing_connection_does_not_block_pairing() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    let c = peer("C", AcceptMode::Auto).await;
    link(&c.node, &b.node);
    let idle = c.node.endpoint().connect(b.node.id(), sharere_core::pairing::ALPN).await.unwrap();
    let _stream = idle.open_bi().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    pair_up(&a.node, &b.node).await;
    idle.close(0u32.into(), b"");
}

/// Regression: when the receiver couldn't even start (say its download
/// folder is unusable), the sender retried blindly and showed an unrelated
/// error. It must get the actual reason, once.
#[tokio::test]
async fn receiver_problem_is_reported_to_sender() {
    let a = peer("A", AcceptMode::Auto).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("blocker"), b"a file where a folder is needed").unwrap();
    let mut c = test_config(dir.path().join("data"));
    c.device_name = "B".into();
    c.download_dir = dir.path().join("blocker").join("dl");
    let b = Node::start(c).await.unwrap();
    pair_up(&a.node, &b).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("x.txt"), b"x");
    let start = std::time::Instant::now();
    let err =
        tokio::time::timeout(T, a.node.send_paths(b.id(), &[src.path().join("x.txt")])).await.unwrap().unwrap_err();
    assert!(format!("{err:#}").contains("download folder"), "{err:#}");
    assert!(start.elapsed() < Duration::from_secs(8), "must not retry: took {:?}", start.elapsed());
}

// ───────────── regression tests for fixes from the deep bug check ─────────────

fn one_file_offer(id: proto::TransferId, name: &str, size: u64) -> Offer {
    Offer {
        transfer_id: id,
        sender_name: "A".into(),
        entries: vec![Entry { path: name.into(), kind: EntryKind::File { size }, mtime: None, executable: false }],
        text: None,
        // As 0.1/0.2 send it.
        features: 0,
    }
}

/// Sends `data` as file 0 on its own data stream, then `Done`, and returns
/// the receiver's final answer.
async fn finish_by_hand(
    conn: &iroh::endpoint::Connection,
    ctl: &mut iroh::endpoint::SendStream,
    ctl_r: &mut iroh::endpoint::RecvStream,
    data: &[u8],
) -> proto::Outcome {
    use sharere_core::proto::{Done, FileHeader};
    let mut u = conn.open_uni().await.unwrap();
    wire::write_frame(&mut u, &FileHeader { index: 0, offset: 0, len: data.len() as u64 }).await.unwrap();
    u.write_all(data).await.unwrap();
    u.write_all(blake3::hash(data).as_bytes()).await.unwrap();
    u.finish().unwrap();
    wire::write_frame(ctl, &Done { files: 1 }).await.unwrap();
    ctl.finish().unwrap();
    tokio::time::timeout(T, wire::expect_frame(ctl_r)).await.unwrap().unwrap()
}

/// Waits for the next event that `pick` accepts.
async fn next_event<R>(
    ev: &mut tokio::sync::broadcast::Receiver<Event>,
    mut pick: impl FnMut(Event) -> Option<R>,
) -> R {
    tokio::time::timeout(T, async {
        loop {
            if let Some(r) = pick(ev.recv().await.unwrap()) {
                return r;
            }
        }
    })
    .await
    .expect("event did not arrive")
}

/// Regression (review #5/#11): when the sender retried while the "Incoming"
/// prompt was open, the second attempt replaced the first one's answer
/// channel and both were declined. Now the newer attempt takes the prompt.
#[tokio::test]
async fn retried_offer_takes_over_the_open_prompt() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Ask).await;
    pair_up(&a.node, &b.node).await;
    let mut bev = b.node.events();
    let id: proto::TransferId = [9; 16];

    let c1 = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
    let (mut s1, mut r1) = c1.open_bi().await.unwrap();
    wire::write_frame(&mut s1, &one_file_offer(id, "retried.txt", 4)).await.unwrap();
    next_event(&mut bev, |e| matches!(e, Event::Incoming { .. }).then_some(())).await;

    let c2 = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
    let (mut s2, mut r2) = c2.open_bi().await.unwrap();
    wire::write_frame(&mut s2, &one_file_offer(id, "retried.txt", 4)).await.unwrap();
    let shown = next_event(&mut bev, |e| match e {
        Event::Incoming { transfer } => Some(transfer.id),
        _ => None,
    })
    .await;
    assert_eq!(b.node.pending_offers().len(), 1, "one prompt per transfer");
    assert!(b.node.respond(&shown, true));

    let reply: Reply = tokio::time::timeout(T, wire::expect_frame(&mut r2)).await.unwrap().unwrap();
    assert!(matches!(reply, Reply::Accept { ref offsets } if offsets == &[0]), "{reply:?}");
    assert_eq!(finish_by_hand(&c2, &mut s2, &mut r2, b"good").await, proto::Outcome::Ok);
    assert_eq!(std::fs::read(b.dl.join("A").join("retried.txt")).unwrap(), b"good");
    // The replaced attempt was never told to go ahead.
    let first = tokio::time::timeout(Duration::from_secs(3), wire::read_frame::<Reply>(&mut r1)).await;
    assert!(!matches!(first, Ok(Ok(Some(Reply::Accept { .. })))), "{first:?}");
}

/// Regression (review #7): in "Ask" mode every automatic retry showed a new
/// prompt, and an unattended receiver declined it after two minutes.
#[tokio::test]
async fn retry_of_accepted_transfer_does_not_ask_again() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Ask).await;
    pair_up(&a.node, &b.node).await;
    let mut bev = b.node.events();
    let id: proto::TransferId = [10; 16];

    let c1 = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
    let (mut s1, mut r1) = c1.open_bi().await.unwrap();
    wire::write_frame(&mut s1, &one_file_offer(id, "again.txt", 5)).await.unwrap();
    let shown = next_event(&mut bev, |e| match e {
        Event::Incoming { transfer } => Some(transfer.id),
        _ => None,
    })
    .await;
    assert!(b.node.respond(&shown, true));
    let reply: Reply = tokio::time::timeout(T, wire::expect_frame(&mut r1)).await.unwrap().unwrap();
    assert!(matches!(reply, Reply::Accept { .. }), "{reply:?}");
    // The connection is lost before any data arrives.
    c1.close(2u32.into(), b"lost");
    next_event(&mut bev, |e| matches!(e, Event::Failed { .. }).then_some(())).await;

    // The sender's retry goes straight through, without a second prompt.
    let c2 = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
    let (mut s2, mut r2) = c2.open_bi().await.unwrap();
    wire::write_frame(&mut s2, &one_file_offer(id, "again.txt", 5)).await.unwrap();
    let reply: Reply = tokio::time::timeout(Duration::from_secs(5), wire::expect_frame(&mut r2))
        .await
        .expect("a retry of an accepted transfer must not wait for the user")
        .unwrap();
    assert!(matches!(reply, Reply::Accept { .. }), "{reply:?}");
    assert_eq!(finish_by_hand(&c2, &mut s2, &mut r2, b"again").await, proto::Outcome::Ok);
    assert_eq!(std::fs::read(b.dl.join("A").join("again.txt")).unwrap(), b"again");
    while let Ok(e) = bev.try_recv() {
        assert!(!matches!(e, Event::Incoming { .. }), "asked twice");
    }
    assert!(b.node.pending_offers().is_empty());
}

/// Regression (review #14): anyone on the network can open the "hello"
/// exchange, so it must refuse huge messages at once and drop silent
/// connections quickly, and keep working afterwards.
#[tokio::test]
async fn hello_is_small_and_time_limited() {
    use sharere_core::hello;
    let b = peer("B", AcceptMode::Auto).await;
    let c = peer("C", AcceptMode::Auto).await;
    link(&c.node, &b.node);

    let conn = c.node.endpoint().connect(b.node.id(), hello::ALPN).await.unwrap();
    let (mut s, _r) = conn.open_bi().await.unwrap();
    s.write_all(&10_000_000u32.to_be_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), conn.closed()).await.expect("an oversized hello is refused at once");

    let conn = c.node.endpoint().connect(b.node.id(), hello::ALPN).await.unwrap();
    let (mut s, _r) = conn.open_bi().await.unwrap();
    s.write_all(&[0, 0]).await.unwrap(); // half a length prefix, then silence
    let start = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(10), conn.closed()).await.expect("a silent peer is dropped");
    assert!(start.elapsed() < Duration::from_secs(8), "took {:?}", start.elapsed());

    // Still answers real devices.
    pair_up(&c.node, &b.node).await;
}

/// Regression (review #60): a send of empty folders was shown as "a
/// message" because it had no files.
#[tokio::test]
async fn empty_folders_are_reported_as_folders() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(src.path().join("Empty/inner")).unwrap();
    let mut bev = b.node.events();
    tokio::time::timeout(T, a.node.send_paths(b.node.id(), &[src.path().join("Empty")])).await.unwrap().unwrap();
    let info = next_event(&mut bev, |e| match e {
        Event::Started { transfer } => Some(transfer),
        _ => None,
    })
    .await;
    assert_eq!((info.files, info.folders, info.has_text), (0, 2, false), "{info:?}");
    assert!(b.dl.join("A").join("Empty/inner").is_dir());
}

/// Regression (review #17): when the device asking to pair went away, the
/// other device's code prompt stayed open until it timed out.
#[tokio::test]
async fn pairing_prompt_closes_when_the_other_side_leaves() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    link(&a.node, &b.node);
    let mut bev = b.node.events();
    let (an, bid) = (a.node.clone(), b.node.id());
    let asking = tokio::spawn(async move { an.pair(bid).await });
    let pair_id = next_event(&mut bev, |e| match e {
        Event::PairCode { pair_id, .. } => Some(pair_id),
        _ => None,
    })
    .await;
    asking.abort();
    let start = std::time::Instant::now();
    let success = next_event(&mut bev, |e| match e {
        Event::PairFinished { pair_id: p, success, .. } if p == pair_id => Some(success),
        _ => None,
    })
    .await;
    assert!(!success);
    assert!(start.elapsed() < Duration::from_secs(20), "took {:?}", start.elapsed());
    assert!(!b.node.confirm_pair(&pair_id, true), "the prompt must be gone");
    assert!(!b.node.is_paired(&a.node.id()));
}

/// Regression (review 2): a stranger that sent the first pairing message
/// and went silent held the pairing slot, and every other request was
/// refused at once. Now a request waits for its turn.
#[tokio::test]
async fn silent_stranger_does_not_lock_out_pairing() {
    use sharere_core::pairing;
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    let c = peer("C", AcceptMode::Auto).await;
    link(&c.node, &b.node);
    let stranger = c.node.endpoint().connect(b.node.id(), pairing::ALPN).await.unwrap();
    let (mut s, _r) = stranger.open_bi().await.unwrap();
    let start = pairing::Msg::Start { name: "C".into(), os: "x".into(), commit: [0; 32] };
    wire::write_frame(&mut s, &start).await.unwrap(); // ...and never reveals
    tokio::time::sleep(Duration::from_millis(300)).await;
    pair_up(&a.node, &b.node).await;
    stranger.close(0u32.into(), b"");
}

/// Regression (review 2): forgetting a device didn't stop a transfer whose
/// offer was still arriving (it wasn't registered yet).
#[tokio::test]
async fn forgetting_closes_connections_that_have_not_started() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let conn = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
    let (mut s, _r) = conn.open_bi().await.unwrap();
    s.write_all(&[0, 0, 0]).await.unwrap(); // an offer that is still "arriving"
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(b.node.forget(&a.node.id()).unwrap());
    tokio::time::timeout(Duration::from_secs(3), conn.closed()).await.expect("connection closed by forgetting");
}

/// Regression (review 2): in "Ask" mode, a different offer reusing the id
/// of an accepted-then-failed transfer was received without asking.
#[tokio::test]
async fn changed_offer_under_the_same_id_asks_again() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Ask).await;
    pair_up(&a.node, &b.node).await;
    let mut bev = b.node.events();
    let id: proto::TransferId = [11; 16];

    let c1 = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
    let (mut s1, mut r1) = c1.open_bi().await.unwrap();
    wire::write_frame(&mut s1, &one_file_offer(id, "small.txt", 3)).await.unwrap();
    let shown = next_event(&mut bev, |e| match e {
        Event::Incoming { transfer } => Some(transfer.id),
        _ => None,
    })
    .await;
    assert!(b.node.respond(&shown, true));
    let _: Reply = tokio::time::timeout(T, wire::expect_frame(&mut r1)).await.unwrap().unwrap();
    c1.close(2u32.into(), b"lost");
    next_event(&mut bev, |e| matches!(e, Event::Failed { .. }).then_some(())).await;

    let c2 = a.node.endpoint().connect(b.node.id(), proto::ALPN).await.unwrap();
    let (mut s2, _r2) = c2.open_bi().await.unwrap();
    wire::write_frame(&mut s2, &one_file_offer(id, "something-else.bin", 50_000)).await.unwrap();
    let asked = next_event(&mut bev, |e| match e {
        Event::Incoming { transfer } => Some(transfer.names),
        _ => None,
    })
    .await;
    assert_eq!(asked, ["something-else.bin"]);
}

/// Regression (review 2): a hidden device still told any stranger its
/// name, system and version.
#[tokio::test]
async fn hidden_device_does_not_say_hello_to_strangers() {
    use sharere_core::hello::{self, Hello};
    let c = peer("C", AcceptMode::Auto).await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(dir.path().join("data"));
    cfg.advertise = false;
    cfg.device_name = "Secret laptop".into();
    cfg.download_dir = dir.path().join("dl");
    let hidden = Node::start(cfg).await.unwrap();
    link(&c.node, &hidden);
    let conn = c.node.endpoint().connect(hidden.id(), hello::ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    let _ = wire::write_frame(&mut s, &Hello::local("C")).await;
    let _ = s.finish();
    let reply = tokio::time::timeout(Duration::from_secs(5), wire::read_frame::<Hello>(&mut r)).await.unwrap();
    assert!(!matches!(reply, Ok(Some(_))), "hidden device answered: {reply:?}");
}

/// Regression (review 2): restarting the node in the same process (the app
/// does this when visibility changes) lost the fixed port while the old
/// node was still letting go of it.
#[tokio::test]
async fn restart_keeps_the_port_while_the_old_node_lets_go() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = || {
        let mut c = test_config(dir.path().join("data"));
        c.download_dir = dir.path().join("dl");
        c
    };
    let first = Node::start(cfg()).await.unwrap();
    let port = loopback(&first).port();
    let straggler = first.clone(); // e.g. a command still running on the old node
    first.shutdown().await;
    drop(first);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        drop(straggler);
    });
    let second = Node::start(cfg()).await.unwrap();
    assert_eq!(loopback(&second).port(), port);
}

/// Regression (review 2): Cancel was ignored while the files were still
/// being scanned (the transfer wasn't registered yet), and the send then
/// went ahead.
#[tokio::test]
async fn cancel_while_scanning_stops_the_send() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    for d in 0..40 {
        let dir = src.path().join("Many").join(format!("d{d}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..500 {
            std::fs::write(dir.join(format!("{f}.txt")), b"x").unwrap();
        }
    }
    let id: proto::TransferId = [12; 16];
    let (an, bid, paths) = (a.node.clone(), b.node.id(), vec![src.path().join("Many")]);
    let send = tokio::spawn(async move { an.send_paths_with_id(bid, paths, id, |_| {}).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(a.node.cancel(&proto::hex(&id)), "a send being prepared can be cancelled");
    let err = tokio::time::timeout(T, send).await.unwrap().unwrap().unwrap_err();
    assert!(matches!(err.downcast_ref::<TransferError>(), Some(TransferError::Cancelled)), "{err:#}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!b.dl.join("A").join("Many").exists(), "nothing may arrive");
}

/// A send refused before it started must not leave anything registered:
/// cancelling its id afterwards finds nothing, and a retry with the same id
/// works normally.
#[tokio::test]
async fn refused_send_leaves_nothing_behind() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let id: proto::TransferId = [13; 16];
    let empty = transfer::Selection::empty();
    let err = a.node.send_selection_with_id(b.node.id(), empty, None, Some(id)).await.unwrap_err();
    assert!(format!("{err:#}").contains("nothing to send"), "{err:#}");
    assert!(!a.node.cancel(&proto::hex(&id)), "nothing may stay registered");
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("later.txt"), b"later");
    let sel = transfer::collect(&[src.path().join("later.txt")]).unwrap();
    a.node.send_selection_with_id(b.node.id(), sel, None, Some(id)).await.unwrap();
    assert_eq!(std::fs::read(b.dl.join("A").join("later.txt")).unwrap(), b"later");
}

/// Regression (review 3): a changed offer reusing the id of a finished
/// transfer was answered "already done" and nothing was delivered.
#[tokio::test]
async fn changed_offer_after_completion_is_delivered() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("notes.txt");
    write(&file, b"first version");
    let id: proto::TransferId = [14; 16];
    let sel = transfer::collect(std::slice::from_ref(&file)).unwrap();
    a.node.send_selection_with_id(b.node.id(), sel, None, Some(id)).await.unwrap();
    // The user edits the file and presses "Try again" on the same row.
    write(&file, b"second, longer version");
    let sel = transfer::collect(std::slice::from_ref(&file)).unwrap();
    a.node.send_selection_with_id(b.node.id(), sel, None, Some(id)).await.unwrap();
    assert_eq!(std::fs::read(b.dl.join("A").join("notes.txt")).unwrap(), b"first version");
    assert_eq!(std::fs::read(b.dl.join("A").join("notes (1).txt")).unwrap(), b"second, longer version");
}

/// Review 3: when another program holds the saved port, start at once on a
/// new port and remember it (no waiting, no stale port on every start).
#[tokio::test]
async fn busy_saved_port_is_replaced_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let squatter = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    let taken = squatter.local_addr().unwrap().port();
    std::fs::write(data.join("port"), taken.to_string()).unwrap();
    let mut c = test_config(data.clone());
    c.download_dir = dir.path().join("dl");
    let start = std::time::Instant::now();
    let node = Node::start(c).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
    let port = loopback(&node).port();
    assert_ne!(port, taken);
    assert_eq!(std::fs::read_to_string(data.join("port")).unwrap(), port.to_string());
}

/// A paired device whose Sharere speaks another transfer protocol is shown
/// as needing an update, and sending to it says so instead of failing
/// halfway or with a network error.
#[tokio::test]
async fn incompatible_device_is_flagged_and_send_explains() {
    let a = peer("A", AcceptMode::Auto).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = test_config(dir.path().join("data"));
    c.device_name = "Future".into();
    c.download_dir = dir.path().join("dl");
    c.announced_protocols = vec!["sharere/pair/1".into(), "sharere/send/99".into()];
    let b = Node::start(c).await.unwrap();
    pair_up(&a.node, &b).await;
    // Flagged once its hello has been read. (Before that, the send would try
    // to connect, and a device that really lacks the protocol answers "no
    // common protocol": see `unknown_protocol_is_reported_clearly`. This
    // stand-in still speaks it, so the check must come from the hello.)
    let mut devices = a.node.devices();
    tokio::time::timeout(T, devices.wait_for(|m| m.get(&b.id()).is_some_and(|d| d.online && !d.compatible)))
        .await
        .expect("the device is flagged as needing an update")
        .unwrap();

    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("f.txt"), b"hello");
    let err = tokio::time::timeout(T, a.node.send_paths(b.id(), &[src.path().join("f.txt")]))
        .await
        .unwrap()
        .expect_err("the send must be refused");
    let msg = format!("{err:#}");
    assert!(msg.contains("Update Sharere"), "{msg}");
    assert!(!dir.path().join("dl/f.txt").exists());

    // A device on the same protocol stays compatible.
    let c = peer("C", AcceptMode::Auto).await;
    pair_up(&a.node, &c.node).await;
    tokio::time::timeout(T, a.node.wait_until_nearby(c.node.id())).await.unwrap();
    assert!(a.node.devices().borrow()[&c.node.id()].compatible);
}

/// What connecting with a protocol the other side doesn't speak looks like.
#[tokio::test]
async fn unknown_protocol_is_reported_clearly() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    link(&a.node, &b.node);
    let err = wire::connect(a.node.endpoint(), a.node.addr_for(b.node.id()), b"sharere/send/99").await.unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.starts_with(wire::OTHER_VERSION), "{msg}");
}

/// The pauses between reconnection attempts grow, up to 20 s.
#[test]
fn reconnect_pauses_grow() {
    let secs: Vec<u64> = (1..=8).map(|a| transfer::reconnect_pause(a).as_secs()).collect();
    assert_eq!(secs, [1, 2, 4, 8, 16, 20, 20, 20]);
}

/// Regression: a send gave up after 3 tries within about 25 s, so a Wi-Fi
/// gap of half a minute failed a 10 GB transfer. Now it keeps reconnecting
/// and resumes once the receiver is back.
#[tokio::test]
async fn send_survives_the_receiver_vanishing_for_a_while() {
    let _heavy = HEAVY.lock().await;
    let a = peer("A", AcceptMode::Auto).await;
    let dir = tempfile::tempdir().unwrap();
    let cfg = || {
        let mut c = test_config(dir.path().join("data"));
        c.device_name = "B".into();
        c.download_dir = dir.path().join("dl");
        c
    };
    let b = Node::start(cfg()).await.unwrap();
    pair_up(&a.node, &b).await;
    let src = tempfile::tempdir().unwrap();
    let data = pattern(256 * 1024 * 1024, 9);
    write(&src.path().join("big.bin"), &data);

    let mut events = a.node.events();
    let (an, bid, f) = (a.node.clone(), b.id(), src.path().join("big.bin"));
    let send = tokio::spawn(async move { an.send_paths(bid, &[f]).await });
    // Once data is flowing, the receiver disappears for longer than the
    // old retry budget...
    loop {
        if let Event::Progress { done, .. } = events.recv().await.unwrap() {
            if done > 0 {
                break;
            }
        }
    }
    b.shutdown().await;
    drop(b);
    tokio::time::sleep(Duration::from_secs(35)).await;
    // ...then comes back (same identity and port).
    let b = Node::start(cfg()).await.unwrap();
    let sent = tokio::time::timeout(Duration::from_secs(120), send).await.unwrap().unwrap();
    sent.expect("the send resumes and completes");
    assert_eq!(std::fs::read(dir.path().join("dl/A/big.bin")).unwrap(), data);
    let mut reconnecting = false;
    while let Ok(e) = events.try_recv() {
        reconnecting |= matches!(e, Event::Reconnecting { .. });
    }
    assert!(reconnecting, "the sender said it was reconnecting");
    b.shutdown().await;
}

/// A receiver whose sender went away mid-transfer reports "interrupted"
/// (it can resume), not "failed", and keeps what arrived.
#[tokio::test]
async fn receiver_reports_an_interruption_not_a_failure() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("big.bin"), &pattern(256 * 1024 * 1024, 4));
    let mut events = b.node.events();
    let (an, bid, f) = (a.node.clone(), b.node.id(), src.path().join("big.bin"));
    tokio::spawn(async move { an.send_paths(bid, &[f]).await });
    let outcome = tokio::time::timeout(T, async {
        loop {
            match events.recv().await.unwrap() {
                Event::Progress { done, .. } if done > 0 => a.node.shutdown().await,
                e @ (Event::Interrupted { .. } | Event::Failed { .. } | Event::Completed { .. }) => return e,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(outcome, Event::Interrupted { .. }), "{outcome:?}");
    let partial = std::fs::read_dir(b.dl.join(transfer::PARTIAL_DIR)).unwrap().count();
    assert!(partial > 0, "what arrived is kept for resuming");
}

/// 0.3: the receiver says why a transfer is slow on its side, the sender
/// shows it, and both clear it at the end. An older sender (no `HINTS` in
/// its offer) gets no hints, only the usual final answer.
#[tokio::test]
async fn receiver_explains_a_slow_transfer_to_the_sender() {
    use sharere_core::proto::SlowReason;
    let weak = SlowReason::WeakWifi { link_mbps: 30 };
    let a = peer("A", AcceptMode::Auto).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = test_config(dir.path().join("data"));
    c.device_name = "B".into();
    c.download_dir = dir.path().join("dl");
    c.slow_test = Some((weak, Duration::from_millis(20)));
    let b = Node::start(c).await.unwrap();
    pair_up(&a.node, &b).await;
    let src = tempfile::tempdir().unwrap();
    let data = pattern(64 * 1024 * 1024, 5);
    write(&src.path().join("big.bin"), &data);

    let (mut aev, mut bev) = (a.node.events(), b.events());
    tokio::time::timeout(T, a.node.send_paths(b.id(), &[src.path().join("big.bin")])).await.unwrap().unwrap();
    let slow = |ev: &mut tokio::sync::broadcast::Receiver<Event>| {
        let mut seen = Vec::new();
        while let Ok(e) = ev.try_recv() {
            if let Event::Slow { here, there, .. } = e {
                seen.push((here, there));
            }
        }
        seen
    };
    let on_a = slow(&mut aev);
    assert!(on_a.contains(&(None, Some(weak))), "the sender shows the receiver's reason: {on_a:?}");
    assert_eq!(on_a.last(), Some(&(None, None)), "cleared at the end: {on_a:?}");
    let on_b = slow(&mut bev);
    assert_eq!(on_b.first(), Some(&(Some(weak), None)), "the receiver shows it too: {on_b:?}");
    assert_eq!(on_b.last(), Some(&(None, None)), "{on_b:?}");
    assert_eq!(std::fs::read(dir.path().join("dl/A/big.bin")).unwrap(), data);

    // A 0.2 sender, by hand: several looks happen while it waits, yet the
    // only answers it gets are the ones it knows.
    let conn = a.node.endpoint().connect(b.id(), proto::ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    wire::write_frame(&mut s, &one_file_offer([9; 16], "old.txt", 3)).await.unwrap();
    let reply: Reply = tokio::time::timeout(T, wire::expect_frame(&mut r)).await.unwrap().unwrap();
    assert!(matches!(reply, Reply::Accept { .. }), "{reply:?}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(finish_by_hand(&conn, &mut s, &mut r, b"old").await, proto::Outcome::Ok);
    b.shutdown().await;
}

#[test]
fn patience_counts_from_the_last_sign_of_life() {
    use std::time::Instant;
    let t0 = Instant::now();
    let min = |m: u64| Duration::from_secs(m * 60);
    // Nothing moved for 11 minutes, never answered: give up.
    assert!(transfer::out_of_patience(t0, None, t0 + min(11)));
    // It answered 2 minutes ago (busy re-checking its disk): keep trying.
    assert!(!transfer::out_of_patience(t0, Some(t0 + min(9)), t0 + min(11)));
    assert!(!transfer::out_of_patience(t0, None, t0 + min(9)));
}

/// 0.3: after a dropped connection the receiver doesn't read again what it
/// already checked (only the bit after its last note, every 64 MB), and a
/// partial file changed in between is still caught.
#[tokio::test]
async fn resume_after_a_drop_doesnt_reread_the_received_part() {
    let _heavy = HEAVY.lock().await;
    const MB: u64 = 1024 * 1024;
    let b = peer("B", AcceptMode::Auto).await;
    let dir = tempfile::tempdir().unwrap();
    let cfg = || {
        let mut c = test_config(dir.path().join("data"));
        c.device_name = "A".into();
        c.download_dir = dir.path().join("dl");
        c
    };
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("big.bin");
    let data = pattern(128 * MB as usize, 7);
    write(&file, &data);
    let mut bev = b.node.events();
    let a = Node::start(cfg()).await.unwrap();
    pair_up(&a, &b.node).await;
    a.shutdown().await;
    drop(a);

    // A sends transfer `id` until B has `upto` bytes, then quits.
    let send_until = |id: proto::TransferId, upto: u64| {
        let (cfg, file, bid) = (cfg(), file.clone(), b.node.id());
        async move {
            let a = Node::start(cfg).await.unwrap();
            let sel = transfer::collect(&[file]).unwrap();
            let an = a.clone();
            let send = tokio::spawn(async move { an.send_selection_with_id(bid, sel, None, Some(id)).await });
            (a, send, upto)
        }
    };
    let finish = |id: proto::TransferId| {
        let (cfg, file, bid) = (cfg(), file.clone(), b.node.id());
        async move {
            let a = Node::start(cfg).await.unwrap();
            let sel = transfer::collect(&[file]).unwrap();
            let r = tokio::time::timeout(T, a.send_selection_with_id(bid, sel, None, Some(id))).await.unwrap();
            a.shutdown().await;
            r
        }
    };

    for (id, upto, tamper) in [([4u8; 16], 100 * MB, false), ([5u8; 16], 80 * MB, true)] {
        let (a, send, upto) = send_until(id, upto).await;
        link(&a, &b.node);
        let hex = proto::hex(&id);
        next_event(&mut bev, |e| {
            matches!(e, Event::Progress { ref id, done, .. } if *id == hex && done >= upto).then_some(())
        })
        .await;
        a.shutdown().await;
        send.abort();
        next_event(&mut bev, |e| matches!(e, Event::Interrupted { ref id, .. } if *id == hex).then_some(())).await;
        let part = partial_dir(&b.dl, &a.id(), &id).join("0.part");
        let have = std::fs::metadata(&part).unwrap().len();
        drop(a);
        if tamper {
            tokio::time::sleep(Duration::from_millis(20)).await;
            use std::io::{Seek, Write};
            let mut f = std::fs::OpenOptions::new().write(true).open(&part).unwrap();
            f.seek(std::io::SeekFrom::Start(10)).unwrap();
            f.write_all(b"X").unwrap();
        }
        let before = b.node.reread_bytes();
        let r = finish(id).await;
        let reread = b.node.reread_bytes() - before;
        if tamper {
            // The notes don't apply to a changed file: read in full, damage caught.
            let err = r.unwrap_err();
            assert!(format!("{err:#}").contains("corrupted"), "{err:#}");
            assert!(reread >= have, "read {reread} again, less than the whole {have}");
        } else {
            r.expect("resumes and completes");
            assert!(have > 64 * MB, "kept {have}");
            // Read again only from a note (at 64 MB, or the start of an
            // attempt that resumed by itself), never the whole part. Exact
            // figures vary: debug builds under load reconnect now and then.
            assert!(reread + 32 * MB <= have, "read {reread} again of {have}");
            assert_eq!(std::fs::read(b.dl.join("A").join("big.bin")).unwrap(), data);
        }
    }
}

/// 0.3: the sender doesn't read the part it already sent again either,
/// when the receiver comes back after a restart.
#[tokio::test]
async fn sender_resumes_without_rereading() {
    let _heavy = HEAVY.lock().await;
    let a = peer("A", AcceptMode::Auto).await;
    let dir = tempfile::tempdir().unwrap();
    let cfg = || {
        let mut c = test_config(dir.path().join("data"));
        c.device_name = "B".into();
        c.download_dir = dir.path().join("dl");
        c
    };
    let b = Node::start(cfg()).await.unwrap();
    pair_up(&a.node, &b).await;
    let src = tempfile::tempdir().unwrap();
    let data = pattern(128 * 1024 * 1024, 3);
    write(&src.path().join("big.bin"), &data);

    let mut events = b.events();
    let (an, bid, f) = (a.node.clone(), b.id(), src.path().join("big.bin"));
    let send = tokio::spawn(async move { an.send_paths(bid, &[f]).await });
    loop {
        if let Event::Progress { done, .. } = events.recv().await.unwrap() {
            if done > 100 * 1024 * 1024 {
                break;
            }
        }
    }
    b.shutdown().await;
    drop(b);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let b = Node::start(cfg()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(120), send).await.unwrap().unwrap().expect("resumes and completes");
    assert_eq!(std::fs::read(dir.path().join("dl/A/big.bin")).unwrap(), data);
    // The receiver restarted, so it read its part in full; the sender only
    // from its latest notes (possibly over more than one resume).
    let (sender, receiver) = (a.node.reread_bytes(), b.reread_bytes());
    assert!(receiver > 90 * 1024 * 1024, "receiver read {receiver} again");
    assert!(sender < receiver, "sender read {sender} bytes again, receiver {receiver}");
    b.shutdown().await;
}

/// 0.3: a device whose "left the network" notice was lost (mDNS drops
/// events when a burst fills its queue) is removed by the presence check;
/// a device that is still there stays.
#[tokio::test]
async fn devices_that_left_are_removed_even_if_the_notice_was_lost() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = test_config(dir.path().join("a"));
    c.device_name = "A".into();
    c.presence_every = Duration::from_millis(300);
    let a = Node::start(c).await.unwrap();
    let b = peer("B", AcceptMode::Auto).await;
    // B is found the normal way (mDNS in the test group), where multicast
    // works (not on GitHub's macOS machines).
    let mut devices = a.devices();
    let b_seen =
        tokio::time::timeout(Duration::from_secs(10), devices.wait_for(|m| m.contains_key(&b.node.id()))).await.is_ok();
    // A device that's gone, its Expired event never delivered.
    let ghost = iroh::SecretKey::from_bytes(&[9; 32]).public();
    a.pretend_nearby(ghost, "Ghost laptop");
    tokio::time::timeout(T, devices.wait_for(|m| m.contains_key(&ghost))).await.unwrap().unwrap();
    tokio::time::timeout(T, devices.wait_for(|m| !m.contains_key(&ghost))).await.expect("ghost removed").unwrap();
    if b_seen {
        // A few more checks later, B is still listed.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(a.devices().borrow().contains_key(&b.node.id()), "a device that is there stays");
    } else {
        eprintln!("mDNS doesn't work here: only the removal was checked");
    }
    a.shutdown().await;
}

/// On a laptop's own hotspot mDNS can miss a device. A paired device that
/// says hello is greeted back where it came from, so both sides show each
/// other even when only one of them knows where the other is.
#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_that_says_hello_is_found() {
    let dir = tempfile::tempdir().unwrap();
    // Separate discovery groups: mDNS can't help here.
    let cfg = |name: &str, group: &str, port: u16| {
        let mut c = test_config(dir.path().join(name));
        c.device_name = name.into();
        c.download_dir = dir.path().join(format!("{name}-dl"));
        c.mdns_service = group.into();
        c.port = port;
        c
    };
    let a = Node::start(cfg("A", "sharere-test-a", 0)).await.unwrap();
    let b = Node::start(cfg("B", "sharere-test-b", 0)).await.unwrap();
    pair_up(&a, &b).await;
    let b_id = b.id();
    b.shutdown().await;
    drop(b);
    // B comes back on another port: A's saved address for it is stale.
    let port = loop {
        let p = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        if p != a.local_addrs()[0].port() {
            break p;
        }
    };
    let b = Node::start(cfg("B", "sharere-test-b", port)).await.unwrap();
    assert_eq!(b.id(), b_id);
    b.remember_addrs(a.id(), &[loopback(&a)]);
    let mut devs = a.devices();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if devs.borrow().get(&b_id).is_some_and(|d| d.online) {
                return;
            }
            devs.changed().await.unwrap();
        }
    })
    .await
    // B says hello after its first 15 s pause; A answers at once (its own
    // retries alone would take longer).
    .expect("A must see B after B said hello");
}

/// Every received file, inside folders too, is marked like a download.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn received_files_are_quarantined() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("tool.sh"), b"#!/bin/sh\n");
    write(&src.path().join("Kit/one.txt"), b"one");
    write(&src.path().join("Kit/deep/two.txt"), b"two");
    let paths = vec![src.path().join("tool.sh"), src.path().join("Kit")];
    tokio::time::timeout(T, a.node.send_paths(b.node.id(), &paths)).await.unwrap().unwrap();
    for f in ["tool.sh", "Kit/one.txt", "Kit/deep/two.txt"] {
        let out = std::process::Command::new("xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(b.dl.join("A").join(f))
            .output()
            .unwrap();
        assert!(out.status.success(), "{f} has no quarantine mark");
        let v = String::from_utf8(out.stdout).unwrap();
        let parts: Vec<&str> = v.trim().split(';').collect();
        assert_eq!(parts.len(), 4, "{v}");
        assert_eq!(parts[0], "0081");
        assert_eq!(parts[2], "Sharere");
    }
}

/// Every received file, inside folders too, gets the Mark of the Web.
#[cfg(windows)]
#[tokio::test]
async fn received_files_get_mark_of_the_web() {
    let a = peer("A", AcceptMode::Auto).await;
    let b = peer("B", AcceptMode::Auto).await;
    pair_up(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("tool.exe"), b"MZ");
    write(&src.path().join("Kit/deep/two.txt"), b"two");
    let paths = vec![src.path().join("tool.exe"), src.path().join("Kit")];
    tokio::time::timeout(T, a.node.send_paths(b.node.id(), &paths)).await.unwrap().unwrap();
    for f in ["tool.exe", "Kit/deep/two.txt"] {
        // Received files are in a folder named after the sender.
        let file = b.dl.join("A").join(f);
        let mut s = file.clone().into_os_string();
        s.push(":Zone.Identifier");
        assert_eq!(std::fs::read_to_string(s).unwrap(), "[ZoneTransfer]\r\nZoneId=3\r\n", "{f}");
        assert!(!std::fs::read(&file).unwrap().is_empty());
    }
}

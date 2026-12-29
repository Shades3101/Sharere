//! Sending over the internet, with a relay server running in this process
//! (iroh's test relay), so no test touches the real internet.

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use iroh::RelayMap;
use sharere_core::{AcceptMode, Event, Internet, Node, NodeConfig, PathKind};

const T: Duration = Duration::from_secs(60);

fn config(dir: &std::path::Path, name: &str, internet: Internet) -> NodeConfig {
    let mut c = NodeConfig::new(dir.join("data"));
    c.mdns_service = sharere_core::node::TEST_MDNS_SERVICE.into();
    c.device_name = name.into();
    c.download_dir = dir.join("dl");
    c.accept_mode = AcceptMode::Auto;
    c.internet = internet;
    c
}

fn relay_only(relays: &RelayMap) -> Internet {
    Internet::Test { relays: relays.clone(), relay_only: true }
}

fn loopback(n: &Node) -> SocketAddr {
    let port = n.local_addrs().iter().find(|a| a.is_ipv4()).expect("an IPv4 address").port();
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// Pairs two nodes over loopback (pairing works on the same network only).
async fn pair_on_lan(a: &Node, b: &Node) {
    a.remember_addrs(b.id(), &[loopback(b)]);
    b.remember_addrs(a.id(), &[loopback(a)]);
    for n in [a, b] {
        let mut ev = n.events();
        let n = n.clone();
        tokio::spawn(async move {
            while let Ok(e) = ev.recv().await {
                if let Event::PairCode { pair_id, .. } = e {
                    n.confirm_pair_own(&pair_id, true, true);
                }
            }
        });
    }
    tokio::time::timeout(T, a.pair(b.id())).await.unwrap().unwrap();
    assert!(a.is_paired(&b.id()) && b.is_paired(&a.id()));
}

/// Starts a node and waits until it is connected to its relay.
async fn online(c: NodeConfig) -> Node {
    let n = Node::start(c).await.unwrap();
    tokio::time::timeout(T, n.endpoint().online()).await.expect("connected to the test relay");
    n
}

/// Each node learns where the other's relay is (address lookup's job
/// outside tests).
fn introduce(a: &Node, b: &Node) {
    a.remember_relay(b.id(), b.home_relay().unwrap());
    b.remember_relay(a.id(), a.home_relay().unwrap());
}

#[tokio::test]
async fn paired_devices_send_through_a_relay_and_strangers_are_refused() {
    let (relays, _url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let (da, db, dc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());

    // Pair on the same network first.
    let a = Node::start(config(da.path(), "A", Internet::Off)).await.unwrap();
    let b = Node::start(config(db.path(), "B", Internet::Off)).await.unwrap();
    pair_on_lan(&a, &b).await;
    a.shutdown().await;
    b.shutdown().await;
    drop((a, b));

    // Now as if on different networks: relay only, no direct path at all.
    let a = online(config(da.path(), "A", relay_only(&relays))).await;
    let b = online(config(db.path(), "B", relay_only(&relays))).await;
    assert!(a.local_addrs().is_empty(), "no direct (IP) transport");
    introduce(&a, &b);

    let src = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..3 * 1024 * 1024 + 17).map(|i| (i % 251) as u8).collect();
    std::fs::write(src.path().join("photo.bin"), &data).unwrap();
    let mut ev = a.events();
    let paths: Vec<PathBuf> = vec![src.path().join("photo.bin")];
    tokio::time::timeout(T, a.send_paths(b.id(), &paths)).await.unwrap().unwrap();
    assert_eq!(std::fs::read(db.path().join("dl").join("A").join("photo.bin")).unwrap(), data);
    let mut seen = vec![];
    while let Ok(e) = ev.try_recv() {
        if let Event::Path { path, .. } = e {
            seen.push(path);
        }
    }
    assert_eq!(seen, [PathKind::Relay], "the transfer reported going through the relay");

    // Devices show as reachable via relay once a hello goes through.
    tokio::time::timeout(T, async {
        loop {
            if b.devices().borrow().get(&a.id()).is_some_and(|d| d.online && d.path == Some(PathKind::Relay)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("B sees A as online via relay");

    // A stranger on the same relay: refused before anything, no hello and
    // no pairing.
    let c = online(config(dc.path(), "Stranger", relay_only(&relays))).await;
    c.remember_relay(b.id(), b.home_relay().unwrap());
    let hello = tokio::time::timeout(
        Duration::from_secs(15),
        sharere_core::hello::query(c.endpoint(), iroh::EndpointAddr::from(b.id()), "Stranger"),
    )
    .await;
    assert!(!matches!(hello, Ok(Ok(_))), "a stranger's hello over a relay must fail");
    let paired = tokio::time::timeout(Duration::from_secs(30), c.pair(b.id())).await;
    assert!(!matches!(paired, Ok(Ok(_))), "pairing over a relay must fail");
    assert!(!b.is_paired(&c.id()));
    // And it can't send.
    let sent = tokio::time::timeout(Duration::from_secs(30), c.send_text(b.id(), "hi".into())).await;
    assert!(!matches!(sent, Ok(Ok(_))));

    for n in [a, b, c] {
        n.shutdown().await;
    }
}

/// With relays on, two devices on the same network still talk directly.
#[tokio::test]
async fn same_network_still_wins_with_relays_on() {
    let (relays, _url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let internet = || Internet::Test { relays: relays.clone(), relay_only: false };
    let a = online(config(da.path(), "A", internet())).await;
    let b = online(config(db.path(), "B", internet())).await;
    pair_on_lan(&a, &b).await;
    introduce(&a, &b);
    let mut ev = a.events();
    tokio::time::timeout(T, a.send_text(b.id(), "hello".into())).await.unwrap().unwrap();
    let mut seen = vec![];
    while let Ok(e) = ev.try_recv() {
        if let Event::Path { path, .. } = e {
            seen.push(path);
        }
    }
    assert_eq!(seen.last(), Some(&PathKind::Lan), "{seen:?}");
    // Also for a device found by its announcements, a wrong route doesn't stay.
    a.pretend_path(b.id(), PathKind::Relay);
    tokio::time::timeout(Duration::from_secs(22), async {
        while a.devices().borrow().get(&b.id()).and_then(|d| d.path) != Some(PathKind::Lan) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("corrected by the next check");
    a.shutdown().await;
    b.shutdown().await;
}

/// Two people who were never on the same network pair with an invite, and
/// can then send. Nobody gets in without the right, current invite.
#[tokio::test]
async fn an_invite_pairs_devices_on_different_networks() {
    let (relays, _url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let (da, db, dc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    // Relay only: no direct path, as if in different cities.
    let a = online(config(da.path(), "A", relay_only(&relays))).await;
    let b = online(config(db.path(), "B", relay_only(&relays))).await;
    let c = online(config(dc.path(), "Stranger", relay_only(&relays))).await;

    // Without an invite: refused.
    b.remember_relay(a.id(), a.home_relay().unwrap());
    let plain = tokio::time::timeout(Duration::from_secs(30), b.pair(a.id())).await;
    assert!(!matches!(plain, Ok(Ok(_))), "no pairing over the internet without an invite");

    // An invite that was replaced by a newer one doesn't work.
    let old = a.create_invite().await.unwrap();
    let invite = a.create_invite().await.unwrap();
    assert_eq!(b.invite_device(&invite).unwrap(), a.id());
    let e = tokio::time::timeout(T, c.join_invite(&old)).await.unwrap().unwrap_err();
    assert!(e.to_string().contains("no longer valid"), "{e:#}");
    assert!(a.create_invite().await.is_ok(), "still allowed to invite");
    let invite = a.create_invite().await.unwrap();

    // The right one: both screens show the same code, both confirm.
    let mut codes = vec![];
    for n in [&a, &b] {
        let mut ev = n.events();
        let n = n.clone();
        codes.push(tokio::spawn(async move {
            let mut used = false;
            loop {
                match ev.recv().await.unwrap() {
                    Event::InviteUsed { .. } => used = true,
                    Event::PairCode { pair_id, code, .. } => {
                        // "My own device": its files need no answer below.
                        n.confirm_pair_own(&pair_id, true, true);
                        return (code, used);
                    }
                    _ => {}
                }
            }
        }));
    }
    assert!(a.busy(), "no automatic restart while an invite is open");
    let dev = tokio::time::timeout(T, b.join_invite(&invite)).await.unwrap().unwrap();
    assert_eq!(dev.id, a.id());
    let (code_a, used_a) = codes.remove(0).await.unwrap();
    let (code_b, _) = codes.remove(0).await.unwrap();
    assert_eq!(code_a, code_b, "both people compare the same code");
    assert!(used_a, "the inviter hears that the invite was used");
    assert!(b.is_paired(&a.id()));
    tokio::time::timeout(T, async {
        while !a.is_paired(&b.id()) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("A saved B too");

    tokio::time::timeout(T, async {
        while a.busy() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("nothing left to wait for once paired");

    // It works once.
    let e = tokio::time::timeout(T, c.join_invite(&invite)).await.unwrap().unwrap_err();
    assert!(e.to_string().contains("no longer valid"), "{e:#}");
    assert!(!a.is_paired(&c.id()));

    // Paired for good: files go through, both ways.
    a.remember_relay(b.id(), b.home_relay().unwrap());
    let src = tempfile::tempdir().unwrap();
    std::fs::write(src.path().join("hello.txt"), b"hi from another city").unwrap();
    let paths = vec![src.path().join("hello.txt")];
    tokio::time::timeout(T, b.send_paths(a.id(), &paths)).await.unwrap().unwrap();
    assert_eq!(std::fs::read(da.path().join("dl").join("B").join("hello.txt")).unwrap(), b"hi from another city");
    tokio::time::timeout(T, a.send_text(b.id(), "got it".into())).await.unwrap().unwrap();

    // B removed A, but A still has B: a new invite puts it right.
    b.forget(&a.id()).unwrap();
    let invite = a.create_invite().await.unwrap();
    let answers = [&a, &b].map(|n| {
        let (mut ev, n) = (n.events(), n.clone());
        tokio::spawn(async move {
            loop {
                if let Event::PairCode { pair_id, remote, .. } = ev.recv().await.unwrap() {
                    n.confirm_pair_own(&pair_id, true, true);
                    return remote;
                }
            }
        })
    });
    tokio::time::timeout(T, b.join_invite(&invite)).await.unwrap().unwrap();
    for remote in answers {
        assert!(remote.await.unwrap(), "both are told they compare from a distance");
    }
    assert!(b.is_paired(&a.id()) && a.is_paired(&b.id()));

    for n in [a, b, c] {
        n.shutdown().await;
    }
}

/// A connection that starts through a relay goes direct before file data is
/// sent, when a direct path exists: none of it goes through the relay.
#[tokio::test]
async fn a_send_finds_the_direct_path_before_using_the_relay() {
    let (relays, _url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let far = |dir: &std::path::Path, name: &str| {
        let mut c = config(dir, name, Internet::Test { relays: relays.clone(), relay_only: false });
        // They can't see each other announced: only the relay is known.
        c.mdns_service = format!("shfar{}", name.to_lowercase());
        c
    };
    let a = online(far(da.path(), "A")).await;
    let b = online(far(db.path(), "B")).await;
    let answers = [&a, &b].map(|n| {
        let (mut ev, n) = (n.events(), n.clone());
        tokio::spawn(async move {
            while let Ok(e) = ev.recv().await {
                if let Event::PairCode { pair_id, .. } = e {
                    n.confirm_pair_own(&pair_id, true, true);
                }
            }
        })
    });
    let invite = a.create_invite().await.unwrap();
    tokio::time::timeout(T, b.join_invite(&invite)).await.unwrap().unwrap();

    let src = tempfile::tempdir().unwrap();
    std::fs::write(src.path().join("big.bin"), vec![7u8; 5_000_000]).unwrap();
    let mut ev = b.events();
    tokio::time::timeout(T, b.send_paths(a.id(), &[src.path().join("big.bin")])).await.unwrap().unwrap();
    let mut path_at_first_data = None;
    let mut last = None;
    while let Ok(e) = ev.try_recv() {
        match e {
            Event::Path { path, .. } => last = Some(path),
            Event::Progress { done, .. } if done > 0 => path_at_first_data = path_at_first_data.or(last),
            _ => {}
        }
    }
    assert_eq!((path_at_first_data, last), (Some(PathKind::Lan), Some(PathKind::Lan)));

    // The device list follows: at once with a transfer, and on its own soon.
    let label = |n: &Node, id| n.devices().borrow().get(&id).and_then(|d| d.path);
    let corrected = |n: Node, id, within| async move {
        tokio::time::timeout(within, async {
            while label(&n, id) != Some(PathKind::Lan) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
    };
    corrected(b.clone(), a.id(), T).await.expect("listed as reached directly");
    b.pretend_path(a.id(), PathKind::Relay);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(label(&b, a.id()), Some(PathKind::Relay));
    tokio::time::timeout(T, b.send_text(a.id(), "hi".into())).await.unwrap().unwrap();
    corrected(b.clone(), a.id(), Duration::from_secs(1)).await.expect("a transfer corrects the list at once");
    b.pretend_path(a.id(), PathKind::Relay);
    corrected(b.clone(), a.id(), Duration::from_secs(22)).await.expect("the next check corrects the list");
    for t in answers {
        t.abort();
    }
    a.shutdown().await;
    b.shutdown().await;
}

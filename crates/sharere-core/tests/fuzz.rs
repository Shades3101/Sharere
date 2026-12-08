//! Fuzz-style and property tests (stable Rust, via proptest).
//!
//! Run longer with e.g.
//! `SHARERE_FUZZ_CASES=200000 SHARERE_TREE_CASES=500 cargo test --release --test fuzz`.

use std::{
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use proptest::prelude::*;
use sharere_core::{
    hello::Hello,
    proto::{self, Done, Entry, EntryKind, FileHeader, Offer, Outcome, Reply},
    sanitize,
    transfer::{self, validate_offer},
    wire, AcceptMode, Event, Node, NodeConfig,
};

/// Test devices join their own discovery group, so they never show up in
/// real Sharere apps on this network.
fn test_config(data_dir: std::path::PathBuf) -> NodeConfig {
    let mut c = NodeConfig::new(data_dir);
    c.mdns_service = sharere_core::node::TEST_MDNS_SERVICE.into();
    c
}

/// Cases per fuzz test: `SHARERE_FUZZ_CASES=200000` for a long run.
fn fuzz_cases() -> u32 {
    std::env::var("SHARERE_FUZZ_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(4000)
}

// ───────────────────────── decoders never panic ─────────────────────────

fn decode_all(bytes: &[u8]) {
    let _ = postcard::from_bytes::<Offer>(bytes);
    let _ = postcard::from_bytes::<Reply>(bytes);
    let _ = postcard::from_bytes::<FileHeader>(bytes);
    let _ = postcard::from_bytes::<Done>(bytes);
    let _ = postcard::from_bytes::<Outcome>(bytes);
    let _ = postcard::from_bytes::<Hello>(bytes);
    let _ = postcard::from_bytes::<Vec<Entry>>(bytes);
}

fn sample_offer() -> Offer {
    Offer {
        transfer_id: [7; 16],
        sender_name: "Laptop".into(),
        entries: vec![
            Entry { path: "Photos".into(), kind: EntryKind::Dir, mtime: Some(1), executable: false },
            Entry { path: "Photos/a.jpg".into(), kind: EntryKind::File { size: 1234 }, mtime: None, executable: true },
        ],
        text: Some("hi".into()),
        features: 0,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(fuzz_cases()))]

    #[test]
    fn random_bytes_never_panic_decoders(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        decode_all(&bytes);
    }

    #[test]
    fn mutated_valid_messages_never_panic(flips in proptest::collection::vec((any::<usize>(), any::<u8>()), 1..8), cut in any::<usize>()) {
        let mut bytes = postcard::to_allocvec(&sample_offer()).unwrap();
        for (pos, val) in flips {
            let i = pos % bytes.len();
            bytes[i] = val;
        }
        let cut = cut % (bytes.len() + 1);
        decode_all(&bytes[..cut]);
        decode_all(&bytes);
        // Anything that still decodes must be validated without panicking.
        if let Ok(o) = postcard::from_bytes::<Offer>(&bytes) {
            let _ = validate_offer(&o);
        }
    }
}

// ───────────────────── validation never lets a path escape ─────────────────────

fn path_strategy() -> impl Strategy<Value = String> {
    let comp = prop_oneof![
        "[a-zA-Z0-9 ._-]{1,12}",
        Just("..".to_string()),
        Just(".".to_string()),
        Just("".to_string()),
        Just("CON".to_string()),
        Just("nul.txt".to_string()),
        Just("C:".to_string()),
        Just("a:b".to_string()),
        Just("x\\..\\y".to_string()),
        Just(".partial".to_string()),
        "\\PC{1,6}",
    ];
    (proptest::collection::vec(comp, 1..5), any::<bool>(), any::<bool>()).prop_map(|(parts, lead, trail)| {
        let mut s = parts.join("/");
        if lead {
            s.insert(0, '/');
        }
        if trail {
            s.push('/');
        }
        s
    })
}

fn entries_strategy() -> impl Strategy<Value = Vec<Entry>> {
    proptest::collection::vec(
        (path_strategy(), any::<bool>(), 0u64..u64::MAX).prop_map(|(path, dir, size)| Entry {
            path,
            kind: if dir { EntryKind::Dir } else { EntryKind::File { size } },
            mtime: None,
            executable: false,
        }),
        0..8,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(fuzz_cases()))]

    #[test]
    fn accepted_offers_stay_inside_download_folder(entries in entries_strategy(), text in proptest::option::of("\\PC{0,20}")) {
        let offer = Offer { transfer_id: [1; 16], sender_name: "x".into(), entries, text, features: 0 };
        if validate_offer(&offer).is_ok() {
            let root = Path::new("/downloads/Sharere");
            for e in &offer.entries {
                let rel = sanitize::safe_relative(&e.path).expect("validated");
                prop_assert!(rel.components().all(|c| matches!(c, Component::Normal(_))), "{:?}", e.path);
                let dest = root.join(&rel);
                prop_assert!(dest.starts_with(root));
                prop_assert!(!e.path.split('/').any(|c| c == ".." || c == "." || c.is_empty()));
            }
            // Sizes can't overflow once validated.
            let mut total: u64 = 0;
            for e in &offer.entries { total = total.checked_add(e.size()).expect("validated: no overflow"); }
        }
    }
}

// ───────────────────── live hostile-peer fuzzing ─────────────────────

struct Peer {
    node: Node,
    dl: PathBuf,
    _dir: tempfile::TempDir,
}

async fn peer(name: &str) -> Peer {
    let dir = tempfile::tempdir().unwrap();
    let mut c = test_config(dir.path().join("data"));
    c.device_name = name.into();
    c.download_dir = dir.path().join("dl");
    c.accept_mode = AcceptMode::Auto;
    let node = Node::start(c).await.unwrap();
    Peer { node, dl: dir.path().join("dl"), _dir: dir }
}

fn loopback(n: &Node) -> SocketAddr {
    let port = n.local_addrs().iter().find(|a| a.is_ipv4()).unwrap().port();
    SocketAddr::from(([127, 0, 0, 1], port))
}

async fn pair_up(a: &Node, b: &Node) {
    a.remember_addrs(b.id(), &[loopback(b)]);
    b.remember_addrs(a.id(), &[loopback(a)]);
    for n in [a, b] {
        let mut ev = n.events();
        let n = n.clone();
        tokio::spawn(async move {
            while let Ok(e) = ev.recv().await {
                if let Event::PairCode { pair_id, .. } = e {
                    n.confirm_pair_own(&pair_id, true, true);
                    return;
                }
            }
        });
    }
    a.pair(b.id()).await.unwrap();
}

/// A tiny deterministic PRNG so the test is reproducible.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// A paired-but-malicious device sends hundreds of garbage and half-valid
/// messages on every protocol. The receiver must not crash, must not write
/// anything outside its folder, and must still accept a normal transfer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hostile_peer_cannot_break_receiver() {
    let a = peer("attacker").await;
    let b = peer("victim").await;
    pair_up(&a.node, &b.node).await;
    let mut rng = Rng(0x5EED_1234_ABCD_9876);

    for round in 0..300u32 {
        let alpn: &[u8] = match round % 4 {
            0 | 1 => proto::ALPN,
            2 => sharere_core::pairing::ALPN,
            _ => sharere_core::hello::ALPN,
        };
        let conn =
            match tokio::time::timeout(Duration::from_secs(5), a.node.endpoint().connect(b.node.id(), alpn)).await {
                Ok(Ok(c)) => c,
                _ => continue,
            };
        let Ok((mut s, mut r)) = conn.open_bi().await else { continue };
        match round % 5 {
            // raw garbage
            0 => {
                let n = (rng.next() % 300) as usize;
                let _ = s.write_all(&rng.bytes(n)).await;
            }
            // a length prefix promising a huge frame, then nothing
            1 => {
                let _ = s.write_all(&u32::MAX.to_be_bytes()).await;
            }
            // a framed but corrupted offer
            2 => {
                let mut b = postcard::to_allocvec(&sample_offer()).unwrap();
                let i = (rng.next() as usize) % b.len();
                b[i] ^= 0xFF;
                let _ = s.write_all(&(b.len() as u32).to_be_bytes()).await;
                let _ = s.write_all(&b).await;
            }
            // a valid offer, then garbage data streams and a lying Done
            3 => {
                let offer = Offer {
                    transfer_id: rng.next().to_le_bytes().repeat(2).try_into().unwrap(),
                    sender_name: "attacker".into(),
                    entries: vec![Entry {
                        path: "f.bin".into(),
                        kind: EntryKind::File { size: 64 },
                        mtime: None,
                        executable: false,
                    }],
                    text: None,
                    features: 0,
                };
                let _ = wire::write_frame(&mut s, &offer).await;
                if let Ok(Some(Reply::Accept { .. })) =
                    tokio::time::timeout(Duration::from_secs(3), wire::read_frame::<Reply>(&mut r))
                        .await
                        .unwrap_or(Ok(None))
                {
                    if let Ok(mut u) = conn.open_uni().await {
                        // header with a bogus index / wrong length
                        let _ = wire::write_frame(
                            &mut u,
                            &FileHeader {
                                index: (rng.next() % 3) as u32,
                                offset: rng.next() % 2,
                                len: rng.next() % 100,
                            },
                        )
                        .await;
                        let _ = u.write_all(&rng.bytes(40)).await;
                        let _ = u.finish();
                    }
                    let _ = wire::write_frame(&mut s, &Done { files: 1 }).await;
                }
            }
            // an offer with thousands of entries
            _ => {
                let entries = (0..5000)
                    .map(|i| Entry {
                        path: format!("d/{i}"),
                        kind: EntryKind::File { size: 1 << 40 },
                        mtime: None,
                        executable: false,
                    })
                    .collect();
                let offer = Offer {
                    transfer_id: [round as u8; 16],
                    sender_name: "x".repeat(10_000),
                    entries,
                    text: None,
                    features: 0,
                };
                let _ = wire::write_frame(&mut s, &offer).await;
            }
        }
        let _ = s.finish();
        tokio::time::sleep(Duration::from_millis(5)).await;
        conn.close(0u32.into(), b"");
    }

    // The victim still works normally.
    let src = tempfile::tempdir().unwrap();
    std::fs::write(src.path().join("real.txt"), b"still alive").unwrap();
    tokio::time::timeout(Duration::from_secs(30), a.node.send_paths(b.node.id(), &[src.path().join("real.txt")]))
        .await
        .expect("victim must still answer")
        .expect("normal transfer must still work");
    assert_eq!(std::fs::read(b.dl.join("attacker").join("real.txt")).unwrap(), b"still alive");
    // Nothing escaped the download folder.
    let parent = b.dl.parent().unwrap();
    for e in std::fs::read_dir(parent).unwrap() {
        let name = e.unwrap().file_name();
        assert!(name == "dl" || name == "data", "unexpected file next to the download folder: {name:?}");
    }
}

// ───────────────────── random trees arrive byte-identical ─────────────────────

#[derive(Debug, Clone)]
enum Node_ {
    File(Vec<u8>),
    Dir(Vec<(String, Node_)>),
}

fn tree_strategy() -> impl Strategy<Value = Vec<(String, Node_)>> {
    let leaf = prop_oneof![
        3 => proptest::collection::vec(any::<u8>(), 0..3000).prop_map(Node_::File),
        1 => (0usize..300_000).prop_map(|n| Node_::File((0..n).map(|i| (i * 7 + n) as u8).collect())),
    ];
    // Older Windows can't even create files with device names ("nul", "com1"),
    // so the test can't build such trees there.
    let creatable = |n: &String| !cfg!(windows) || !is_device_name(n);
    let node = leaf.prop_recursive(3, 24, 5, move |inner| {
        let name = "[a-z0-9]{1,6}( [a-z]{1,3})?(\\.[a-z]{1,3})?".prop_filter("creatable", creatable);
        proptest::collection::btree_map(name, inner, 0..5).prop_map(|m| Node_::Dir(m.into_iter().collect()))
    });
    let top = "[a-z0-9]{1,8}".prop_filter("creatable", creatable);
    proptest::collection::btree_map(top, node, 1..4).prop_map(|m| m.into_iter().collect())
}

fn materialize(base: &Path, items: &[(String, Node_)]) {
    for (name, n) in items {
        let p = base.join(name);
        match n {
            Node_::File(b) => std::fs::write(&p, b).unwrap(),
            Node_::Dir(children) => {
                std::fs::create_dir_all(&p).unwrap();
                materialize(&p, children);
            }
        }
    }
}

fn snapshot(base: &Path) -> Vec<(String, Option<[u8; 32]>)> {
    let mut out: Vec<_> = walkdir::WalkDir::new(base)
        .min_depth(1)
        .into_iter()
        .map(|e| e.unwrap())
        .filter(|e| !e.path().components().any(|c| c.as_os_str() == transfer::PARTIAL_DIR))
        .map(|e| {
            let rel = e.path().strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            let h = e.file_type().is_file().then(|| *blake3::hash(&std::fs::read(e.path()).unwrap()).as_bytes());
            (rel, h)
        })
        .collect();
    out.sort();
    out
}

/// Windows device names ("prn", "con.txt", "com1"…) are the one kind of name
/// the generator above can produce that Sharere refuses to send, because a
/// Windows laptop could not store it. Spelled out here separately from the
/// app's own list on purpose.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    matches!(stem, "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit())
}

/// Relative paths of the topmost items that must be left out of a send.
fn left_out(prefix: &str, items: &[(String, Node_)], out: &mut Vec<String>) {
    for (name, node) in items {
        let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        if is_device_name(name) {
            out.push(rel);
        } else if let Node_::Dir(children) = node {
            left_out(&rel, children, out);
        }
    }
}

/// Two paired devices, for sending one tree after another.
struct TreeRig {
    rt: tokio::runtime::Runtime,
    a: Peer,
    b: Peer,
}

impl TreeRig {
    fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let (a, b) = rt.block_on(async {
            let a = peer("A").await;
            let b = peer("B").await;
            pair_up(&a.node, &b.node).await;
            (a, b)
        });
        Self { rt, a, b }
    }

    /// Sends `items` from A to B and checks the outcome:
    /// - a picked item with a device name is refused, with a hint to rename it;
    /// - device names inside folders are left out *and reported*;
    /// - everything else arrives byte for byte.
    fn check(&self, items: &[(String, Node_)]) -> Result<(), TestCaseError> {
        let src = tempfile::tempdir().unwrap();
        materialize(src.path(), items);
        let paths: Vec<PathBuf> = items.iter().map(|(n, _)| src.path().join(n)).collect();
        let _ = std::fs::remove_dir_all(&self.b.dl);
        let sent = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(60), self.a.node.send_paths(self.b.node.id(), &paths))
                .await
                .expect("no hang")
        });
        let got = self.b.dl.join("A");
        let received = || if got.exists() { snapshot(&got) } else { vec![] };

        if items.iter().any(|(n, _)| is_device_name(n)) {
            let msg = match sent {
                Ok(_) => String::new(),
                Err(e) => format!("{e:#}"),
            };
            prop_assert!(msg.contains("Rename it first"), "expected a refusal, got {:?}", msg);
            prop_assert_eq!(received(), vec![]);
            return Ok(());
        }
        if let Err(e) = sent {
            return Err(TestCaseError::fail(format!("send failed: {e:#}")));
        }

        let mut gone = Vec::new();
        left_out("", items, &mut gone);
        gone.sort();
        let mut told: Vec<String> = transfer::collect(&paths)
            .unwrap()
            .skipped
            .iter()
            .map(|s| s.path.strip_prefix(src.path()).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        told.sort();
        prop_assert_eq!(&told, &gone, "the list of skipped items must match what was left out");

        let expected: Vec<_> = snapshot(src.path())
            .into_iter()
            .filter(|(rel, _)| !gone.iter().any(|g| rel == g || rel.starts_with(&format!("{g}/"))))
            .collect();
        prop_assert_eq!(expected, received());
        Ok(())
    }
}

#[test]
fn random_trees_arrive_identical() {
    let rig = TreeRig::new();
    let cases: u32 = std::env::var("SHARERE_TREE_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(cases));
    runner.run(&tree_strategy(), |items| rig.check(&items)).unwrap();
}

/// Found by the long fuzz run: a file called "prn" inside a folder. Such
/// names are left out on purpose; the test now checks that they are reported
/// and that nothing else goes missing with them.
#[test]
#[cfg_attr(windows, ignore = "older Windows can't create files with device names")]
fn device_names_are_left_out_and_reported() {
    let rig = TreeRig::new();
    let file = |b: &[u8]| Node_::File(b.to_vec());
    let dir = |c: Vec<(&str, Node_)>| Node_::Dir(c.into_iter().map(|(n, x)| (n.to_string(), x)).collect());
    let top =
        |c: Vec<(&str, Node_)>| -> Vec<(String, Node_)> { c.into_iter().map(|(n, x)| (n.to_string(), x)).collect() };

    // The exact tree the fuzzer found.
    rig.check(&top(vec![("0", dir(vec![("prn", file(b""))]))])).unwrap();
    // Device names as files and folders, with extensions, next to normal items.
    rig.check(&top(vec![
        (
            "docs",
            dir(vec![
                ("aux.txt", file(b"left out")),
                ("com1", dir(vec![("inside.txt", file(b"left out too"))])),
                ("console.txt", file(b"kept: only looks like a device name")),
                ("sub", dir(vec![("nul", file(b"left out")), ("kept.bin", file(&[7; 5000]))])),
            ]),
        ),
        ("plain.txt", file(b"kept")),
    ]))
    .unwrap();
    // A picked item with a device name is refused before anything is sent.
    rig.check(&top(vec![("lpt9", file(b"x")), ("ok.txt", file(b"y"))])).unwrap();
}

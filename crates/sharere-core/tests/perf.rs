//! Resource benchmarks: speed, CPU time and peak memory of real transfers
//! between two nodes in this process (over loopback, so the network isn't
//! the limit). Not run by default:
//!
//!     cargo test --release -p sharere-core --test perf -- --ignored --nocapture --test-threads 1
//!
//! CPU and memory are for the whole process: sender and receiver together.
#![cfg(unix)]

use std::{path::PathBuf, time::Instant};

use sharere_core::{AcceptMode, Event, Node, NodeConfig};

/// Test devices join their own discovery group, so they never show up in
/// real Sharere apps on this network.
fn test_config(data_dir: std::path::PathBuf) -> NodeConfig {
    let mut c = NodeConfig::new(data_dir);
    c.mdns_service = sharere_core::node::TEST_MDNS_SERVICE.into();
    c
}

struct Peer {
    node: Node,
    dl: PathBuf,
    _dir: tempfile::TempDir,
}

async fn peer(name: &str) -> Peer {
    let dir = tempfile::tempdir().unwrap();
    let mut c = test_config(dir.path().join("data"));
    c.device_name = name.to_string();
    c.download_dir = dir.path().join("dl");
    c.accept_mode = AcceptMode::Auto;
    let node = Node::start(c).await.unwrap();
    Peer { node, dl: dir.path().join("dl"), _dir: dir }
}

async fn pair(a: &Node, b: &Node) {
    let lo = |n: &Node| {
        let port = n.local_addrs().iter().find(|a| a.is_ipv4()).unwrap().port();
        std::net::SocketAddr::from(([127, 0, 0, 1], port))
    };
    a.remember_addrs(b.id(), &[lo(b)]);
    b.remember_addrs(a.id(), &[lo(a)]);
    for n in [a, b] {
        let (n, mut ev) = (n.clone(), n.events());
        tokio::spawn(async move {
            while let Ok(e) = ev.recv().await {
                if let Event::PairCode { pair_id, .. } = e {
                    n.confirm_pair_own(&pair_id, true, true);
                }
            }
        });
    }
    a.pair(b.id()).await.unwrap();
}

/// CPU seconds used by this process so far, and its peak memory in MB.
fn usage() -> (f64, f64) {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: getrusage fills the struct we pass.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let cpu = ru.ru_utime.tv_sec as f64
        + ru.ru_utime.tv_usec as f64 / 1e6
        + ru.ru_stime.tv_sec as f64
        + ru.ru_stime.tv_usec as f64 / 1e6;
    // Bytes on macOS, kilobytes on Linux.
    let peak = if cfg!(target_os = "macos") { ru.ru_maxrss as f64 / 1e6 } else { ru.ru_maxrss as f64 / 1e3 };
    (cpu, peak)
}

async fn measure(label: &str, a: &Node, b: &Peer, paths: Vec<PathBuf>, bytes: u64) {
    let (cpu0, _) = usage();
    let t = Instant::now();
    a.send_paths(b.node.id(), &paths).await.unwrap();
    let secs = t.elapsed().as_secs_f64();
    let (cpu1, peak) = usage();
    let gb = bytes as f64 / 1e9;
    println!(
        "PERF {label}: {:.0} MB/s, {:.2} CPU-s per GB (send+receive), peak memory {:.0} MB",
        bytes as f64 / 1e6 / secs,
        (cpu1 - cpu0) / gb,
        peak
    );
    assert!(b.dl.exists());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn perf_one_big_file() {
    let a = peer("A").await;
    let b = peer("B").await;
    pair(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    let size: u64 = 1 << 30;
    let f = src.path().join("big.bin");
    {
        use std::io::Write;
        let mut w = std::io::BufWriter::new(std::fs::File::create(&f).unwrap());
        let block: Vec<u8> = (0..1 << 20).map(|i: u32| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        for _ in 0..size >> 20 {
            w.write_all(&block).unwrap();
        }
    }
    measure("1 GB file", &a.node, &b, vec![f], size).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn perf_many_small_files() {
    let a = peer("A").await;
    let b = peer("B").await;
    pair(&a.node, &b.node).await;
    let src = tempfile::tempdir().unwrap();
    let dir = src.path().join("Small");
    std::fs::create_dir_all(&dir).unwrap();
    let n = 5_000u64;
    for i in 0..n {
        std::fs::write(dir.join(format!("f{i}.txt")), vec![(i % 251) as u8; 4096]).unwrap();
    }
    let t = Instant::now();
    let (cpu0, _) = usage();
    a.node.send_paths(b.node.id(), &[dir]).await.unwrap();
    let (cpu1, peak) = usage();
    println!(
        "PERF 5000 x 4 KB files: {:.0} files/s, {:.2} ms CPU per file, peak memory {:.0} MB",
        n as f64 / t.elapsed().as_secs_f64(),
        (cpu1 - cpu0) * 1000.0 / n as f64,
        peak
    );
}

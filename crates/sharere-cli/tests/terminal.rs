//! The command line in a real terminal with shell job control. These bugs
//! only show up there: with a pipe, stdin simply ends.
#![cfg(unix)]

use std::{
    fs::File,
    io::{Read, Write},
    net::SocketAddr,
    os::{fd::FromRawFd, unix::process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use sharere_core::{EndpointId, Event, Node, NodeConfig};

/// Test devices join their own discovery group, so they never show up in
/// real Sharere apps on this network.
fn test_config(data_dir: std::path::PathBuf) -> NodeConfig {
    let mut c = NodeConfig::new(data_dir);
    c.mdns_service = sharere_core::node::TEST_MDNS_SERVICE.into();
    c
}

const T: Duration = Duration::from_secs(30);

/// Everything the terminal has shown so far.
#[derive(Clone, Default)]
struct Screen(Arc<Mutex<String>>);

impl Screen {
    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }

    async fn wait_for(&self, what: &str) -> String {
        let start = Instant::now();
        loop {
            let text = self.text();
            if text.contains(what) {
                return text;
            }
            assert!(start.elapsed() < T, "timed out waiting for {what:?}; the terminal shows:\n{text}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// A new pseudo-terminal: (the side a terminal window holds, the side
/// programs use).
fn open_terminal() -> (File, File) {
    let (mut window, mut programs) = (0, 0);
    // SAFETY: on success openpty gives us two new descriptors we now own.
    unsafe {
        let r =
            libc::openpty(&mut window, &mut programs, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(r, 0, "openpty: {}", std::io::Error::last_os_error());
        libc::fcntl(window, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(programs, libc::F_SETFD, libc::FD_CLOEXEC);
        (File::from_raw_fd(window), File::from_raw_fd(programs))
    }
}

/// Runs `script` in an interactive bash that owns the terminal, like a
/// shell in a terminal window (so `&` and `fg` work).
fn shell(programs: File, script: &str, env: &[(&str, &Path)]) -> Child {
    let mut cmd = Command::new("bash");
    cmd.args(["--norc", "--noprofile", "-i", "-c", script])
        .env("HISTFILE", "/dev/null")
        // Keep the test's devices out of real apps on this network.
        .env("SHARERE_MDNS_SERVICE", sharere_core::node::TEST_MDNS_SERVICE)
        // Tests stay off the real internet.
        .env("SHARERE_INTERNET", "off")
        .env("BASH_SILENCE_DEPRECATION_WARNING", "1")
        .stdin(Stdio::from(programs.try_clone().unwrap()))
        .stdout(Stdio::from(programs.try_clone().unwrap()))
        .stderr(Stdio::from(programs));
    for (k, v) in env {
        cmd.env(k, v);
    }
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            // A new session whose controlling terminal is ours.
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // Dropping `cmd` closes our copies of the programs' side.
    cmd.spawn().expect("bash")
}

/// Kills what the test started, whatever happens.
struct Cleanup(Vec<i32>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for &pid in &self.0 {
            // SAFETY: plain signal to a process we started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// `sharere-cli listen &` keeps running (the terminal doesn't stop it), and
/// after `fg` it still reads the answer to a prompt.
#[tokio::test(flavor = "multi_thread")]
async fn background_listen_answers_prompts_after_fg() {
    let script = r#"
        "$CLI" --data-dir "$DATA" --name "Terminal test" listen --save-to "$SAVE" &
        echo $! > "$PID_FILE"
        while [ ! -e "$GO" ]; do sleep 0.1; done
        echo "Bringing it back."
        fg %1
    "#;
    answer_after_fg(script, false).await;
}

/// The same after Ctrl-Z and `bg` while it was waiting for input.
#[tokio::test(flavor = "multi_thread")]
async fn suspended_listen_answers_prompts_after_fg() {
    let script = r#"
        "$CLI" --data-dir "$DATA" --name "Terminal test" listen --save-to "$SAVE"
        jobs -p %1 > "$PID_FILE"
        bg %1
        while [ ! -e "$GO" ]; do sleep 0.1; done
        echo "Bringing it back."
        fg %1
    "#;
    answer_after_fg(script, true).await;
}

/// Runs `script` (which starts `listen` and brings it to the foreground
/// once the file `$GO` exists), has another device ask to pair while the
/// job is in the background, then answers on the keyboard after `fg`.
async fn answer_after_fg(script: &str, suspend: bool) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("cli-data");
    let save = dir.path().join("cli-dl");
    let go = dir.path().join("go");
    let pid_file = dir.path().join("pid");

    let (window, programs) = open_terminal();
    let cli = Path::new(env!("CARGO_BIN_EXE_sharere-cli"));
    let mut bash = shell(
        programs,
        script,
        &[("CLI", cli), ("DATA", &data), ("SAVE", &save), ("GO", &go), ("PID_FILE", &pid_file)],
    );
    let mut cleanup = Cleanup(vec![bash.id() as i32]);

    let screen = Screen::default();
    let mut reader = window.try_clone().unwrap();
    let shown = screen.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        // Ends when every program has closed the terminal.
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            shown.0.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    let mut keyboard = window;

    let text = screen.wait_for("Device ID: ").await;
    if suspend {
        // In the foreground and waiting for input; Ctrl-Z stops it and the
        // script continues it in the background.
        tokio::time::sleep(Duration::from_secs(1)).await;
        keyboard.write_all(b"\x1a").unwrap();
    }
    let start = Instant::now();
    let pid = loop {
        match std::fs::read_to_string(&pid_file).ok().and_then(|s| s.trim().parse::<i32>().ok()) {
            Some(pid) => break pid,
            None => assert!(start.elapsed() < T, "no job number:\n{}", screen.text()),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    cleanup.0.push(pid);
    let id: EndpointId = text.split("Device ID: ").nth(1).unwrap().lines().next().unwrap().trim().parse().unwrap();
    let port: u16 = std::fs::read_to_string(data.join("port")).unwrap().trim().parse().unwrap();

    // Another laptop asks to pair and confirms its side at once.
    let other_dir = tempfile::tempdir().unwrap();
    let mut c = test_config(other_dir.path().join("data"));
    c.device_name = "Other laptop".into();
    c.download_dir = other_dir.path().join("dl");
    let other = Node::start(c).await.unwrap();
    other.remember_addrs(id, &[SocketAddr::from(([127, 0, 0, 1], port))]);
    let mut events = other.events();
    let confirm = {
        let other = other.clone();
        tokio::spawn(async move {
            while let Ok(e) = events.recv().await {
                if let Event::PairCode { pair_id, .. } = e {
                    other.confirm_pair(&pair_id, true);
                }
            }
        })
    };
    let pairing = {
        let other = other.clone();
        tokio::spawn(async move { other.pair(id).await })
    };

    // The question appears although the job is in the background: it was
    // not stopped for touching the terminal.
    screen.wait_for("Does the other screen show the code").await;
    // Its reads of the terminal have been failing meanwhile.
    tokio::time::sleep(Duration::from_secs(1)).await;
    std::fs::write(&go, b"").unwrap();
    screen.wait_for("Bringing it back.").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    keyboard.write_all(b"y\n").unwrap();

    let paired = tokio::time::timeout(T, pairing).await;
    let screen_text = screen.text();
    let paired = paired.unwrap_or_else(|_| panic!("the answer typed after `fg` was not read:\n{screen_text}"));
    paired.unwrap().unwrap_or_else(|e| panic!("pairing failed: {e:#}\n{screen_text}"));
    assert!(other.is_paired(&id));
    screen.wait_for("OK.").await;

    // Ctrl-C reaches the job in the foreground; it stops, and so does bash.
    keyboard.write_all(b"\x03").unwrap();
    let start = Instant::now();
    while bash.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < T, "Ctrl-C did not stop the command:\n{}", screen.text());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    confirm.abort();
    other.shutdown().await;
}

/// Reads whether `listen`'s data folder accepts `id`'s files without asking.
fn auto_accept_in(data: &Path, id: EndpointId) -> Option<bool> {
    let list: Vec<sharere_core::PairedDevice> =
        serde_json::from_slice(&std::fs::read(data.join("devices.json")).ok()?).ok()?;
    list.into_iter().find(|d| d.id == id).map(|d| d.auto_accept)
}

/// After pairing, `listen` asks whether the device is the user's own; "no"
/// means its files need a yes, and answering "a" to an offer accepts this
/// one and every later one without asking.
#[tokio::test(flavor = "multi_thread")]
async fn listen_asks_per_device() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("cli-data");
    let save = dir.path().join("cli-dl");
    let (window, programs) = open_terminal();
    let cli = Path::new(env!("CARGO_BIN_EXE_sharere-cli"));
    let mut bash = shell(
        programs,
        r#"exec "$CLI" --data-dir "$DATA" --name "Terminal test" listen --save-to "$SAVE""#,
        &[("CLI", cli), ("DATA", &data), ("SAVE", &save)],
    );
    let _cleanup = Cleanup(vec![bash.id() as i32]);
    let screen = Screen::default();
    let mut reader = window.try_clone().unwrap();
    let shown = screen.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            shown.0.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    let mut keyboard = window;

    let text = screen.wait_for("Device ID: ").await;
    let id: EndpointId = text.split("Device ID: ").nth(1).unwrap().lines().next().unwrap().trim().parse().unwrap();
    let port: u16 = std::fs::read_to_string(data.join("port")).unwrap().trim().parse().unwrap();

    let other_dir = tempfile::tempdir().unwrap();
    let mut c = test_config(other_dir.path().join("data"));
    c.device_name = "Other laptop".into();
    c.download_dir = other_dir.path().join("dl");
    let other = Node::start(c).await.unwrap();
    other.remember_addrs(id, &[SocketAddr::from(([127, 0, 0, 1], port))]);
    let mut events = other.events();
    let confirm = {
        let other = other.clone();
        tokio::spawn(async move {
            while let Ok(e) = events.recv().await {
                if let Event::PairCode { pair_id, .. } = e {
                    other.confirm_pair(&pair_id, true);
                }
            }
        })
    };
    let pairing = {
        let other = other.clone();
        tokio::spawn(async move { other.pair(id).await })
    };
    screen.wait_for("Does the other screen show the code").await;
    keyboard.write_all(b"y\n").unwrap();
    tokio::time::timeout(T, pairing).await.unwrap().unwrap().unwrap();
    screen.wait_for("Is Other laptop your own device?").await;
    keyboard.write_all(b"n\n").unwrap();
    screen.wait_for("will ask before accepting files from Other laptop").await;
    assert_eq!(auto_accept_in(&data, other.id()), Some(false));

    let src = other_dir.path().join("x.txt");
    std::fs::write(&src, b"x").unwrap();
    let send = {
        let other = other.clone();
        let src = src.clone();
        tokio::spawn(async move { other.send_paths(id, &[src]).await })
    };
    screen.wait_for("[y/N/a]").await;
    keyboard.write_all(b"a\n").unwrap();
    tokio::time::timeout(T, send).await.unwrap().unwrap().unwrap();
    screen.wait_for("Files from Other laptop will be accepted without asking").await;
    assert_eq!(auto_accept_in(&data, other.id()), Some(true));
    assert!(save.join("Other laptop").join("x.txt").exists());

    // The next offer arrives without a question.
    tokio::time::timeout(T, other.send_paths(id, &[src])).await.unwrap().unwrap();
    assert!(save.join("Other laptop").join("x (1).txt").exists());
    assert_eq!(screen.text().matches("[y/N/a]").count(), 1, "{}", screen.text());

    let _ = bash.kill();
    let _ = bash.wait();
    confirm.abort();
    other.shutdown().await;
}

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use sharere_core::{
    bench, default_data_dir, transfer::clean_text, AcceptMode, Direction, EndpointId, Event, Node, Settings,
    TransferInfo,
};
use std::io::BufRead;
use tokio::sync::mpsc;

#[derive(Parser)]
#[command(name = "sharere-cli", version, about = "AirDrop-style file sharing between your laptops")]
struct Cli {
    /// Data directory (identity key, settings). Use different ones to run two
    /// instances on the same machine.
    #[arg(long, global = true, env = "SHARERE_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Name shown to other devices (default: the name in Settings).
    #[arg(long, global = true)]
    name: Option<String>,
    /// Send over the internet for this run: `on` reaches paired devices on
    /// other networks (through n0's public relays), `off` stays on this
    /// network. Default: the saved setting (see `sharere-cli internet`).
    #[arg(long, global = true, env = "SHARERE_INTERNET", value_parser = ["on", "off"])]
    internet: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print this device's ID.
    Id,
    /// Run, stay visible to other devices and receive files (Ctrl-C to stop).
    Listen {
        /// Ask before accepting files from every device, even ones set to
        /// be accepted without asking.
        #[arg(long)]
        ask: bool,
        /// Where to save received files (default: Downloads/Sharere).
        #[arg(long)]
        save_to: Option<PathBuf>,
    },
    /// Send files or folders (or --text) to a device.
    Send {
        /// Device ID, or a unique prefix / device name.
        target: String,
        /// Files and folders to send.
        paths: Vec<PathBuf>,
        /// Send this text instead of files.
        #[arg(long)]
        text: Option<String>,
    },
    /// Pair with a device on this network (one time). Both screens show a
    /// 6-digit code; confirm it on both.
    Pair {
        /// Device ID, or a unique prefix / device name.
        target: String,
    },
    /// Pair with someone on another network: prints a one-time invite to
    /// send them, then waits (and receives, like `listen`). They join with
    /// `sharere-cli join` or in the app. Works for 10 minutes.
    Invite,
    /// Pair with the person who sent you an invite, wherever they are.
    Join {
        /// The invite you were sent (sharere-invite-...).
        invite: String,
    },
    /// Remove a paired device.
    Forget {
        /// Device ID, or a unique prefix / device name.
        target: String,
    },
    /// Accept files from a paired device without asking.
    Trust {
        /// Device ID, or a unique prefix / device name.
        target: String,
    },
    /// Ask before accepting files from a paired device.
    Untrust {
        /// Device ID, or a unique prefix / device name.
        target: String,
    },
    /// Show or change "Send over the internet" (saved in settings.json).
    /// On: paired devices on other networks can be reached, through n0's
    /// free public relays when a direct connection isn't possible; n0 then
    /// sees this device's ID, its IP address and when it is online. Off:
    /// this network only.
    Internet {
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// List your paired devices and Sharere devices on this network.
    Devices {
        /// Seconds to scan.
        #[arg(long, default_value_t = 4)]
        wait: u64,
    },
    /// Measure raw transfer speed to another device.
    Bench {
        /// Device ID, or a unique prefix / device name.
        target: String,
        /// Megabytes to send.
        #[arg(long, default_value_t = 1024)]
        mb: u64,
        /// Parallel streams.
        #[arg(long, default_value_t = 4)]
        streams: usize,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sharere=info,sharere_core=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let data_dir = cli.data_dir.unwrap_or_else(default_data_dir);
    let mut config = Settings::load(&data_dir).to_config(data_dir.clone());
    if let Some(name) = cli.name {
        config.device_name = name;
    }
    if let Cmd::Internet { state } = &cli.cmd {
        let mut s = Settings::load(&data_dir);
        if let Some(state) = state {
            s.internet = state == "on";
            s.save(&data_dir)?;
        }
        println!(
            "Send over the internet: {}",
            if s.internet { "on (paired devices on other networks can be reached)" } else { "off (this network only)" }
        );
        if state.is_some() {
            println!("Applies the next time Sharere starts (restart the app or `listen`).");
        }
        return Ok(());
    }
    if let Some(on) = &cli.internet {
        config.internet = if on == "on" { sharere_core::Internet::Public } else { sharere_core::Internet::Off };
    }

    if let Cmd::Id = cli.cmd {
        let key = sharere_core::identity::load_or_create(&config.data_dir)?;
        println!("{}", key.public());
        return Ok(());
    }

    if let Cmd::Listen { ask, save_to } = &cli.cmd {
        if *ask {
            config.accept_mode = AcceptMode::Ask;
        }
        if let Some(dir) = save_to {
            config.download_dir = dir.clone();
        }
    }
    let node = Node::start(config).await?;
    let res = match cli.cmd {
        Cmd::Id | Cmd::Internet { .. } => unreachable!(),
        Cmd::Listen { .. } => listen(&node).await,
        Cmd::Send { target, paths, text } => send(&node, &target, paths, text).await,
        Cmd::Devices { wait } => devices(&node, wait).await,
        Cmd::Pair { target } => match resolve(&node, &target).await {
            Ok(id) => pair(&node, id, None).await,
            Err(e) => Err(e),
        },
        Cmd::Invite => invite(&node).await,
        Cmd::Join { invite } => match node.invite_device(&invite) {
            Ok(id) => pair(&node, id, Some(invite)).await,
            Err(e) => Err(e),
        },
        Cmd::Forget { target } => {
            let id = resolve(&node, &target).await?;
            if node.forget(&id)? {
                println!("Forgot {}.", short(&id));
            } else {
                println!("{} wasn't paired.", short(&id));
            }
            Ok(())
        }
        Cmd::Trust { target } => set_trust(&node, &target, true).await,
        Cmd::Untrust { target } => set_trust(&node, &target, false).await,
        Cmd::Bench { target, mb, streams } => run_bench(&node, &target, mb, streams).await,
    };
    node.shutdown().await;
    res
}

enum Prompt {
    Transfer(TransferInfo),
    Pair {
        id: String,
        peer: EndpointId,
        peer_name: String,
        code: String,
        remote: bool,
    },
    /// Asked after pairing: accept the new device's files without asking?
    Trust {
        peer: EndpointId,
        peer_name: String,
    },
}

/// An answer typed to a prompt.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    No,
    Yes,
    /// Yes, and accept this device's files without asking from now on.
    Always,
}

fn parse_answer(line: &str, always_allowed: bool) -> Answer {
    match line.trim().to_lowercase().as_str() {
        "y" | "yes" => Answer::Yes,
        "a" | "always" if always_allowed => Answer::Always,
        _ => Answer::No,
    }
}

impl Prompt {
    fn show(&self) {
        match self {
            Prompt::Transfer(t) => println!(
                "\n{} wants to send {}{} ({}). Accept? [y/N/a]  (a = always accept from this device)",
                t.peer_name,
                describe(t),
                if t.has_text && t.files + t.folders > 0 { " + a message" } else { "" },
                size(t.total_bytes)
            ),
            Prompt::Pair { peer_name, code, remote, .. } => {
                println!("\n{peer_name} wants to pair with this device.");
                if *remote {
                    println!("Ask the other person which code they see, on a call or in a message.");
                }
                println!("Does the other screen show the code {code}? [y/N]");
            }
            Prompt::Trust { peer_name, .. } => trust_question(peer_name),
        }
    }
}

fn trust_question(peer_name: &str) {
    println!("Is {peer_name} your own device? Accept its files without asking? [y/N]");
}

async fn set_trust(node: &Node, target: &str, trust: bool) -> Result<()> {
    let id = resolve(node, target).await?;
    let name = node.paired().into_iter().find(|d| d.id == id).map(|d| d.name).unwrap_or_else(|| short(&id));
    if !node.set_auto_accept(&id, trust)? {
        bail!("{} isn't paired", short(&id));
    }
    if trust {
        println!("{}", trusted_text(node, &name));
    } else {
        println!("Sharere will ask before accepting files from {name}.");
    }
    Ok(())
}

/// What to say after a device is set to accept files without asking.
fn trusted_text(node: &Node, name: &str) -> String {
    if node.accept_mode() == AcceptMode::Ask {
        format!("Saved. Sharere still asks for files from {name}, because it is set to ask for every device.")
    } else {
        format!("Files from {name} will be accepted without asking.")
    }
}

/// Reads stdin lines in the background and passes them on only while
/// `wanted` is set (a prompt is on screen). Anything typed earlier is thrown
/// away, so it can't answer a prompt that appears later.
fn stdin_lines(wanted: Arc<AtomicBool>) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel(8);
    // Started in the background (`listen &`, or Ctrl-Z then `bg`), reading
    // the terminal would stop the whole process (SIGTTIN). With that signal
    // ignored, the read fails instead. The reader then waits and tries
    // again, so prompts can be answered once the job is back (`fg`).
    #[cfg(unix)]
    // SAFETY: only changes how this process handles SIGTTIN.
    unsafe {
        libc::signal(libc::SIGTTIN, libc::SIG_IGN);
    }
    // A plain thread, not tokio's: a read waiting on the terminal can't be
    // interrupted, and tokio would wait for it (for Enter) before exiting.
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let l = match line {
                Ok(l) => l,
                Err(_) if in_background() => {
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                // Input is really gone: prompts simply time out.
                Err(_) => break,
            };
            if wanted.load(Ordering::SeqCst) && tx.blocking_send(l).is_err() {
                break;
            }
        }
    });
    rx
}

/// Whether this process is a background job of the terminal it reads from.
#[cfg(unix)]
fn in_background() -> bool {
    // SAFETY: two queries without side effects.
    let (foreground, own) = unsafe { (libc::tcgetpgrp(0), libc::getpgrp()) };
    foreground != -1 && foreground != own
}

#[cfg(not(unix))]
fn in_background() -> bool {
    false
}

async fn listen(node: &Node) -> Result<()> {
    println!("Sharere is running as \"{}\"", node.device_name());
    println!("Device ID: {}", node.id());
    println!("Saving files to: {}", node.download_dir().display());
    println!("Press Ctrl-C to stop.\n");
    let mut devices = node.devices();
    let mut events = node.events();
    let wanted = Arc::new(AtomicBool::new(false));
    let mut input = stdin_lines(wanted.clone());
    let mut input_open = true;
    // Prompts are answered one at a time, in order.
    let mut queue: VecDeque<Prompt> = VecDeque::new();
    // Offers the user just declined (their "declined" event needs no note).
    let mut declined: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Pairings this user confirmed, by pair id: once they finish, ask
    // whether the device is their own.
    let mut confirmed: std::collections::HashMap<String, (EndpointId, String)> = std::collections::HashMap::new();
    let mut shown = false;
    let mut last_print = std::time::Instant::now();
    loop {
        if !shown {
            if let Some(p) = queue.front() {
                p.show();
                shown = true;
            }
        }
        wanted.store(shown, Ordering::SeqCst);
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            changed = devices.changed() => {
                changed?;
                let map = devices.borrow_and_update().clone();
                println!("Devices:");
                for d in map.values() {
                    println!("  {}", device_line(d));
                }
            }
            line = input.recv(), if input_open => {
                // Input closed (e.g. stdin was not a terminal and ended):
                // prompts simply time out.
                let Some(line) = line else { input_open = false; continue };
                if !shown {
                    continue;
                }
                let front = queue.pop_front();
                let answer = parse_answer(&line, matches!(front, Some(Prompt::Transfer(_))));
                let yes = answer != Answer::No;
                match front {
                    Some(Prompt::Transfer(t)) => {
                        if !yes { declined.insert(t.id.clone()); }
                        if answer == Answer::Always {
                            always(node, t.peer, &t.peer_name);
                        }
                        node.respond(&t.id, yes);
                    }
                    Some(Prompt::Pair { id, peer, peer_name, .. }) => {
                        if node.confirm_pair(&id, yes) && yes {
                            confirmed.insert(id, (peer, peer_name));
                        }
                    }
                    Some(Prompt::Trust { peer, peer_name }) => {
                        shown = false;
                        if yes { always(node, peer, &peer_name); } else {
                            println!("OK. Sharere will ask before accepting files from {peer_name}.");
                        }
                        continue;
                    }
                    None => {}
                }
                shown = false;
                println!("{}", if yes { "OK." } else { "Declined." });
            }
            ev = events.recv() => {
                let Ok(ev) = ev else { continue };
                match ev {
                    Event::Incoming { transfer } => {
                        // A retry of an offer that is already waiting takes
                        // its place, so the prompt on screen stays the one
                        // the next answer goes to.
                        match queue.iter_mut().find(|p| matches!(p, Prompt::Transfer(t) if t.id == transfer.id)) {
                            Some(p) => *p = Prompt::Transfer(transfer),
                            None => queue.push_back(Prompt::Transfer(transfer)),
                        }
                    }
                    Event::PairCode { pair_id, peer, peer_name, code, remote } => {
                        queue.push_back(Prompt::Pair { id: pair_id, peer, peer_name, code, remote });
                    }
                    Event::PairFinished { pair_id, success, error, .. } => {
                        // Drop the prompt if the other side gave up first.
                        let front = matches!(queue.front(), Some(Prompt::Pair { id, .. }) if *id == pair_id);
                        queue.retain(|p| !matches!(p, Prompt::Pair { id, .. } if *id == pair_id));
                        if front {
                            shown = false;
                        }
                        let mine = confirmed.remove(&pair_id);
                        if success {
                            println!("Paired!");
                            if let Some((peer, peer_name)) = mine {
                                queue.push_back(Prompt::Trust { peer, peer_name });
                            }
                        } else {
                            println!("Pairing didn't complete: {}", clean_text(&error.unwrap_or_default()));
                        }
                    }
                    Event::Declined { id, .. } if declined.remove(&id) => {}
                    Event::Declined { id, .. } | Event::Cancelled { id } => {
                        let front = matches!(queue.front(), Some(Prompt::Transfer(t)) if t.id == id);
                        queue.retain(|p| !matches!(p, Prompt::Transfer(t) if t.id == id));
                        if front && shown {
                            shown = false;
                            println!("(The offer was withdrawn.)");
                        } else if !front {
                            println!("Transfer cancelled.");
                        }
                    }
                    Event::Started { transfer: t } if t.direction == Direction::Receive => {
                        println!("Receiving {} from {}...", describe(&t), t.peer_name);
                    }
                    Event::Progress { done, total, .. } if last_print.elapsed().as_millis() > 1000 => {
                        last_print = std::time::Instant::now();
                        println!("  {} / {}", size(done), size(total));
                    }
                    Event::Completed { saved_to, .. } if !saved_to.is_empty() => {
                        println!("Received:");
                        for p in saved_to {
                            println!("  {}", p.display());
                        }
                    }
                    Event::TextReceived { from_name, text, .. } => {
                        println!("Text from {from_name}:\n{}", clean_text(&text));
                    }
                    Event::Failed { error, .. } => println!("Transfer failed: {}", clean_text(&error)),
                    Event::Interrupted { .. } => {
                        println!("Transfer interrupted (connection lost). It continues if the sender tries again.")
                    }
                    Event::Slow { here: Some(r), .. } => println!("  Slow: {}", sharere_core::slow::explain(r, None)),
                    _ => {}
                }
            }
        }
    }
}

async fn send(node: &Node, target: &str, paths: Vec<PathBuf>, text: Option<String>) -> Result<()> {
    let id = resolve(node, target).await?;
    let mut events = node.events();
    let started = std::time::Instant::now();
    let selection = match &text {
        Some(_) => sharere_core::transfer::Selection::empty(),
        None if paths.is_empty() => bail!("give at least one file or folder, or --text"),
        None => {
            let sel = sharere_core::transfer::collect(&paths)?;
            for s in &sel.skipped {
                println!("Skipping {}: {}", clean_text(&s.path.display().to_string()), s.reason);
            }
            println!("Sending {} file(s), {} to {}...", sel.file_count(), size(sel.total_bytes()), short(&id));
            sel
        }
    };
    // Our own transfer id, so Ctrl-C cancels this send and nothing else
    // (this node may be receiving from other devices at the same time).
    let tid: sharere_core::proto::TransferId = rand::random();
    let tid_hex = sharere_core::proto::hex(&tid);
    let n = node.clone();
    let mut task = tokio::spawn(async move { n.send_selection_with_id(id, selection, text, Some(tid)).await });
    let mut last = std::time::Instant::now();
    let mut interrupted = false;
    let peer_name = node.devices().borrow().get(&id).map(|d| d.name.clone()).unwrap_or_else(|| short(&id));
    let result = loop {
        tokio::select! {
            r = &mut task => break r?,
            // Ctrl-C cancels properly, so the other device cleans up too.
            // A second Ctrl-C stops waiting for that.
            _ = tokio::signal::ctrl_c() => {
                if interrupted || !node.cancel(&tid_hex) {
                    task.abort();
                    bail!("stopped");
                }
                interrupted = true;
                println!("Cancelling... (press Ctrl-C again to stop waiting)");
            }
            ev = events.recv() => match ev {
                Ok(Event::Progress { id, done, total }) if id == tid_hex && (last.elapsed().as_millis() > 500 || done == total) => {
                    last = std::time::Instant::now();
                    let speed = done as f64 / started.elapsed().as_secs_f64().max(0.001);
                    println!("  {} / {}  ({}/s)", size(done), size(total), size(speed as u64));
                }
                Ok(Event::Path { id, path }) if id == tid_hex => match path {
                    sharere_core::PathKind::Relay => println!(
                        "  Going through a relay server: slower than on the same network (often a few MB/s or less)."
                    ),
                    p => println!("  Connected: {}.", p.describe()),
                },
                Ok(Event::Reconnecting { id }) if id == tid_hex => {
                    println!("  Connection lost, reconnecting... (Ctrl-C to cancel)");
                }
                Ok(Event::Slow { id, here, there }) if id == tid_hex => {
                    if let Some(r) = there {
                        println!("  Slow: {}", sharere_core::slow::explain(r, Some(&peer_name)));
                    }
                    // The same congestion seen from both ends: say it once.
                    if let Some(r) = here.filter(|h| there.is_none_or(|t| std::mem::discriminant(h) != std::mem::discriminant(&t))) {
                        println!("  Slow: {}", sharere_core::slow::explain(r, None));
                    }
                }
                _ => {}
            },
        }
    };
    result?;
    println!("Done in {:.1}s.", started.elapsed().as_secs_f64());
    Ok(())
}

async fn devices(node: &Node, wait: u64) -> Result<()> {
    tokio::time::sleep(Duration::from_secs(wait)).await;
    let map = node.devices().borrow().clone();
    if map.is_empty() {
        println!("No Sharere devices found.");
        println!("Make sure the other laptop has Sharere open (or `sharere-cli listen` running) on the same Wi-Fi.");
    }
    for d in map.values() {
        println!("{}  {}", d.id, device_line(d));
    }
    Ok(())
}

/// Sets a device to be accepted without asking, and says so.
fn always(node: &Node, peer: EndpointId, peer_name: &str) {
    match node.set_auto_accept(&peer, true) {
        Ok(true) => println!("OK. {}", trusted_text(node, peer_name)),
        Ok(false) => println!("{peer_name} isn't paired any more."),
        Err(e) => println!("Couldn't save that: {e:#}"),
    }
}

fn device_line(d: &sharere_core::Device) -> String {
    format!(
        "{} ({}) — {}{}{}",
        d.name,
        d.os,
        match (d.paired, d.auto_accept) {
            (false, _) => "not paired",
            (true, true) => "paired, accepts files without asking",
            (true, false) => "paired, asks before accepting files",
        },
        match (d.online, d.path) {
            (true, Some(p)) => format!(", online ({})", p.describe()),
            (true, None) => ", online".to_string(),
            (false, _) => ", offline".to_string(),
        },
        if d.online && !d.compatible {
            format!(", Sharere {} can't receive from this version", d.version)
        } else {
            String::new()
        }
    )
}

/// Prints an invite and answers whoever uses it.
async fn invite(node: &Node) -> Result<()> {
    let code = node.create_invite().await?;
    println!("Send this to the person you want to pair with. It works once, for 10 minutes:\n\n{code}\n");
    println!("They paste it in Sharere (Pair with someone far away), or run: sharere-cli join <invite>");
    println!("Then compare the 6-digit code with them, on a call or in a message.\n");
    listen(node).await
}

/// Pairs with `id`: on this network, or anywhere with its `invite`.
async fn pair(node: &Node, id: EndpointId, invite: Option<String>) -> Result<()> {
    let mut events = node.events();
    let n = node.clone();
    let mut task = tokio::spawn(async move {
        match invite {
            Some(i) => n.join_invite(&i).await,
            None => n.pair(id).await,
        }
    });
    println!("Contacting {}...", short(&id));
    let wanted = Arc::new(AtomicBool::new(false));
    let mut input = stdin_lines(wanted.clone());
    // The code prompt on screen, if any. It is not awaited inline, so the
    // other device declining or leaving still ends the command.
    let mut prompt: Option<String> = None;
    loop {
        tokio::select! {
            r = &mut task => {
                wanted.store(false, Ordering::SeqCst);
                let dev = r??;
                println!("Paired with {}! You can now send files to it.", dev.name);
                // Asked only now, so the answer can't be mistaken for the
                // code question; only this side's answer counts.
                trust_question(&dev.name);
                wanted.store(true, Ordering::SeqCst);
                let line = input.recv().await;
                wanted.store(false, Ordering::SeqCst);
                if parse_answer(line.as_deref().unwrap_or(""), false) == Answer::Yes {
                    always(node, dev.id, &dev.name);
                } else {
                    println!("OK. Sharere will ask before accepting files from {}.", dev.name);
                    println!("To change this later: sharere-cli trust \"{}\"", dev.name);
                }
                return Ok(());
            }
            line = input.recv(), if prompt.is_some() => {
                let pair_id = prompt.take().expect("guarded");
                wanted.store(false, Ordering::SeqCst);
                let yes = matches!(line.as_deref().map(str::trim), Some("y" | "Y" | "yes"));
                node.confirm_pair(&pair_id, yes);
                if yes { println!("Waiting for the other device..."); }
            }
            ev = events.recv() => match ev {
                // Only the session we started (a stranger's request could
                // arrive at the same time).
                Ok(Event::PairCode { pair_id, peer, .. }) if peer != id => {
                    node.confirm_pair(&pair_id, false);
                }
                Ok(Event::PairCode { pair_id, peer_name, code, remote, .. }) => {
                    println!("\nPairing code: {code}");
                    if remote {
                        println!("Ask the other person which code they see, on a call or in a message.");
                    } else {
                        println!("Check that {peer_name} shows the same code, and confirm there too.");
                    }
                    println!("Same code? [y/N]");
                    prompt = Some(pair_id);
                    wanted.store(true, Ordering::SeqCst);
                }
                // Over before we answered (declined there, timed out, the
                // other device left): drop the question; the task reports why.
                Ok(Event::PairFinished { pair_id, .. }) if prompt.as_deref() == Some(pair_id.as_str()) => {
                    prompt = None;
                    wanted.store(false, Ordering::SeqCst);
                }
                _ => {}
            },
        }
    }
}

/// Resolve a device by full ID, ID prefix or name (waiting briefly for mDNS).
async fn resolve(node: &Node, target: &str) -> Result<EndpointId> {
    if let Ok(id) = target.parse::<EndpointId>() {
        return Ok(id);
    }
    let mut rx = node.devices();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        {
            let map = rx.borrow_and_update();
            let t = target.to_lowercase();
            let hits: Vec<_> =
                map.values().filter(|d| d.id.to_string().starts_with(&t) || d.name.to_lowercase() == t).collect();
            match hits.len() {
                1 => return Ok(hits[0].id),
                0 => {}
                _ => bail!("\"{target}\" matches several devices; use more of the ID"),
            }
        }
        tokio::select! {
            r = rx.changed() => r?,
            _ = tokio::time::sleep_until(deadline) => bail!("no device matching \"{target}\" found on this network"),
        }
    }
}

async fn run_bench(node: &Node, target: &str, mb: u64, streams: usize) -> Result<()> {
    let id = resolve(node, target).await?;
    node.wait_until_nearby(id).await;
    println!("Sending {mb} MB to {} over {streams} stream(s)...", short(&id));
    let r =
        bench::run(node.endpoint(), node.addr_for(id), mb * 1_000_000, streams).await.context("benchmark failed")?;
    println!(
        "{:.1} MB/s ({:.0} Mbit/s) — {} MB in {:.2}s, {} streams, path: {}",
        r.mbyte_per_s(),
        r.mbit_per_s(),
        r.bytes / 1_000_000,
        r.elapsed.as_secs_f64(),
        r.streams,
        if r.direct { "direct" } else { "unknown" }
    );
    for p in &r.paths {
        println!("  path {p}");
    }
    Ok(())
}

fn describe(t: &TransferInfo) -> String {
    let names = t.names.join(", ");
    match (t.files, t.folders) {
        (0, 0) => "a message".into(),
        (1, 0) => format!("\"{names}\""),
        (0, _) => format!("{} empty folder(s) ({names})", t.folders),
        (f, _) => format!("{f} file(s) ({names})"),
    }
}

fn size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn short(id: &EndpointId) -> String {
    id.to_string()[..10].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        assert_eq!(parse_answer(" Y ", true), Answer::Yes);
        assert_eq!(parse_answer("yes", false), Answer::Yes);
        assert_eq!(parse_answer("a", true), Answer::Always);
        assert_eq!(parse_answer("Always", true), Answer::Always);
        assert_eq!(parse_answer("a", false), Answer::No, "only where offered");
        assert_eq!(parse_answer("", true), Answer::No);
        assert_eq!(parse_answer("nope", true), Answer::No);
    }

    #[test]
    fn trust_commands_parse() {
        let cli = Cli::try_parse_from(["sharere-cli", "trust", "laptop"]).unwrap();
        assert!(matches!(cli.cmd, Cmd::Trust { target } if target == "laptop"));
        let cli = Cli::try_parse_from(["sharere-cli", "untrust", "laptop"]).unwrap();
        assert!(matches!(cli.cmd, Cmd::Untrust { target } if target == "laptop"));
    }
}

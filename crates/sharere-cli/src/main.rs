use std::{path::PathBuf, time::Duration};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use sharere_core::{bench, default_data_dir, AcceptMode, Direction, EndpointId, Event, Node, NodeConfig};
use tokio::io::AsyncBufReadExt;

#[derive(Parser)]
#[command(name = "sharere", version, about = "AirDrop-style file sharing between your laptops")]
struct Cli {
    /// Data directory (identity key, settings). Use different ones to run two
    /// instances on the same machine.
    #[arg(long, global = true, env = "SHARERE_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Name shown to other devices.
    #[arg(long, global = true)]
    name: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print this device's ID.
    Id,
    /// Run, stay visible to other devices and receive files (Ctrl-C to stop).
    Listen {
        /// Ask before accepting files, even from paired devices.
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
    /// Remove a paired device.
    Forget {
        /// Device ID, or a unique prefix / device name.
        target: String,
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
    let mut config = NodeConfig::new(cli.data_dir.unwrap_or_else(default_data_dir));
    if let Some(name) = cli.name {
        config.device_name = name;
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
        Cmd::Id => unreachable!(),
        Cmd::Listen { .. } => listen(&node).await,
        Cmd::Send { target, paths, text } => send(&node, &target, paths, text).await,
        Cmd::Devices { wait } => devices(&node, wait).await,
        Cmd::Pair { target } => pair(&node, &target).await,
        Cmd::Forget { target } => {
            let id = resolve(&node, &target).await?;
            if node.forget(&id)? {
                println!("Forgot {}.", short(&id));
            } else {
                println!("{} wasn't paired.", short(&id));
            }
            Ok(())
        }
        Cmd::Bench { target, mb, streams } => run_bench(&node, &target, mb, streams).await,
    };
    node.shutdown().await;
    res
}

async fn listen(node: &Node) -> Result<()> {
    println!("Sharere is running as \"{}\"", node.config().device_name);
    println!("Device ID: {}", node.id());
    println!("Saving files to: {}", node.config().download_dir.display());
    println!("Press Ctrl-C to stop.\n");
    let mut devices = node.devices();
    let mut events = node.events();
    let mut stdin = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let mut asking: Option<Prompt> = None;
    let mut last_print = std::time::Instant::now();
    loop {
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
            line = stdin.next_line(), if asking.is_some() => {
                let yes = matches!(line?.as_deref().map(str::trim), Some("y" | "Y" | "yes"));
                match asking.take().expect("guarded") {
                    Prompt::Transfer(id) => { node.respond(&id, yes); }
                    Prompt::Pair(id) => { node.confirm_pair(&id, yes); }
                }
                println!("{}", if yes { "OK." } else { "Declined." });
            }
            ev = events.recv() => {
                let Ok(ev) = ev else { continue };
                match ev {
                    Event::Incoming { transfer: t } => {
                        println!(
                            "\n{} wants to send {}{} ({}). Accept? [y/N]",
                            t.peer_name, describe(&t.names, t.files), if t.has_text { " + text" } else { "" }, size(t.total_bytes)
                        );
                        asking = Some(Prompt::Transfer(t.id));
                    }
                    Event::PairCode { pair_id, peer_name, code, .. } => {
                        println!("\n{peer_name} wants to pair with this device.");
                        println!("Does the other screen show the code {code}? [y/N]");
                        asking = Some(Prompt::Pair(pair_id));
                    }
                    Event::PairFinished { success, error, .. } => {
                        if success { println!("Paired!"); } else { println!("Pairing didn't complete: {}", error.unwrap_or_default()); }
                    }
                    Event::Started { transfer: t } if t.direction == Direction::Receive => {
                        println!("Receiving {} from {}...", describe(&t.names, t.files), t.peer_name);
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
                    Event::TextReceived { from_name, text, .. } => println!("Text from {from_name}:\n{text}"),
                    Event::Failed { error, .. } => println!("Transfer failed: {error}"),
                    Event::Cancelled { .. } => println!("Transfer cancelled."),
                    _ => {}
                }
            }
        }
    }
}

async fn send(node: &Node, target: &str, paths: Vec<PathBuf>, text: Option<String>) -> Result<()> {
    let id = resolve(node, target).await?;
    let mut events = node.events();
    let printer = tokio::spawn(async move {
        let mut last = std::time::Instant::now();
        let start = std::time::Instant::now();
        while let Ok(ev) = events.recv().await {
            if let Event::Progress { done, total, .. } = ev {
                if last.elapsed().as_millis() > 500 || done == total {
                    last = std::time::Instant::now();
                    let speed = done as f64 / start.elapsed().as_secs_f64().max(0.001);
                    println!("  {} / {}  ({}/s)", size(done), size(total), size(speed as u64));
                }
            }
        }
    });
    let started = std::time::Instant::now();
    let result = match text {
        Some(t) => node.send_text(id, t).await,
        None if paths.is_empty() => bail!("give at least one file or folder, or --text"),
        None => {
            let sel = sharere_core::transfer::collect(&paths)?;
            for s in &sel.skipped {
                println!("Skipping {} (links and special files aren't sent)", s.display());
            }
            println!(
                "Sending {} to {}... (waiting for them to accept)",
                describe(
                    &paths
                        .iter()
                        .filter_map(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .collect::<Vec<_>>(),
                    sel.file_count()
                ),
                short(&id)
            );
            node.send_selection(id, sel, None).await
        }
    };
    printer.abort();
    result?;
    println!("Done in {:.1}s.", started.elapsed().as_secs_f64());
    Ok(())
}

fn describe(names: &[String], files: u64) -> String {
    match (names, files) {
        ([one], 1) => format!("\"{one}\""),
        _ if files == 0 => "a message".into(),
        _ => format!("{files} files ({})", names.join(", ")),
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

async fn devices(node: &Node, wait: u64) -> Result<()> {
    tokio::time::sleep(Duration::from_secs(wait)).await;
    let map = node.devices().borrow().clone();
    if map.is_empty() {
        println!("No Sharere devices found on this network.");
        println!("Make sure the other laptop is running `sharere listen` on the same Wi-Fi.");
    }
    for d in map.values() {
        println!("{}  {}", d.id, device_line(d));
    }
    Ok(())
}

fn device_line(d: &sharere_core::Device) -> String {
    format!(
        "{} ({}) — {}{}",
        d.name,
        d.os,
        if d.paired { "paired" } else { "not paired" },
        if d.online { ", online" } else { ", offline" }
    )
}

enum Prompt {
    Transfer(String),
    Pair(String),
}

async fn pair(node: &Node, target: &str) -> Result<()> {
    let id = resolve(node, target).await?;
    let mut events = node.events();
    let n = node.clone();
    let mut task = tokio::spawn(async move { n.pair(id).await });
    println!("Contacting {}...", short(&id));
    let mut stdin = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            r = &mut task => {
                let dev = r??;
                println!("Paired with {}! You can now send files to it.", dev.name);
                return Ok(());
            }
            ev = events.recv() => {
                if let Ok(Event::PairCode { pair_id, peer_name, code, .. }) = ev {
                    println!("\nPairing code: {code}");
                    println!("Check that {peer_name} shows the same code, and confirm there too.");
                    println!("Same code? [y/N]");
                    let line = stdin.next_line().await?;
                    let yes = matches!(line.as_deref().map(str::trim), Some("y" | "Y" | "yes"));
                    node.confirm_pair(&pair_id, yes);
                    if yes { println!("Waiting for the other device..."); }
                }
            }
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
    Ok(())
}

fn short(id: &EndpointId) -> String {
    id.to_string()[..10].to_string()
}

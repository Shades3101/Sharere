use std::{path::PathBuf, time::Duration};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use sharere_core::{bench, default_data_dir, EndpointId, Node, NodeConfig};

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
    /// Run and stay visible to other devices (Ctrl-C to stop).
    Listen,
    /// List Sharere devices on this network.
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

    let node = Node::start(config).await?;
    let res = match cli.cmd {
        Cmd::Id => unreachable!(),
        Cmd::Listen => listen(&node).await,
        Cmd::Devices { wait } => devices(&node, wait).await,
        Cmd::Bench { target, mb, streams } => run_bench(&node, &target, mb, streams).await,
    };
    node.shutdown().await;
    res
}

async fn listen(node: &Node) -> Result<()> {
    println!("Sharere is running as \"{}\"", node.config().device_name);
    println!("Device ID: {}", node.id());
    println!("Listening on: {:?}", node.local_addrs());
    println!("Press Ctrl-C to stop.\n");
    let mut devices = node.devices();
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            changed = devices.changed() => {
                changed?;
                let map = devices.borrow_and_update().clone();
                println!("Nearby devices: {}", map.len());
                for d in map.values() {
                    println!("  {} ({}) {}", d.name, d.os, short(&d.id));
                }
            }
        }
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
        println!("{}  {} ({}, v{})  {:?}", d.id, d.name, d.os, d.version, d.addrs);
    }
    Ok(())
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
            let hits: Vec<_> = map
                .values()
                .filter(|d| d.id.to_string().starts_with(&t) || d.name.to_lowercase() == t)
                .collect();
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
    let r = bench::run(node.endpoint(), node.addr_for(id), mb * 1_000_000, streams)
        .await
        .context("benchmark failed")?;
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

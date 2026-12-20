use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use clap::Parser;
use sc_loupedeck::config::Config;
use sc_loupedeck::driver::{self, MAX_BRIGHTNESS};
use sc_loupedeck::host::{self, HostOptions};

const BUNDLE_NAME: &str = "com.cloudimperiumgames.stardeck.sdPlugin";

/// Unofficial standalone Loupedeck Live S host for Star Citizen telemetry.
#[derive(Debug, Parser)]
#[command(name = "sc-loupedeck", version, about)]
struct Cli {
    /// Path to `com.cloudimperiumgames.stardeck.sdPlugin` (auto-detected if omitted).
    #[arg(long)]
    bundle: Option<PathBuf>,

    /// Path to TOML configuration file (optional; defaults are used if omitted).
    #[arg(long, short = 'c')]
    config: Option<PathBuf>,

    /// Write a default `loupedeck.toml` configuration file to this path and exit.
    #[arg(long)]
    write_config: Option<PathBuf>,

    /// List detected USB serial ports and Loupedeck Live S devices, then exit.
    #[arg(long)]
    list_ports: bool,

    /// Explicit serial port path (e.g. `COM4` on Windows or `/dev/tty.usbmodem...` on macOS).
    #[arg(long)]
    port: Option<String>,

    /// Star Citizen telemetry passphrase override (default: auto-read from game profile).
    #[arg(long, env = "SC_TELEMETRY_PASSPHRASE")]
    passphrase: Option<String>,

    /// Enable demo mode with synthetic Star Citizen telemetry (`data` or `deaths`).
    #[arg(long, num_args = 0..=1, default_missing_value = "data")]
    demo: Option<String>,

    /// Initial display brightness (0..=10).
    #[arg(long)]
    brightness: Option<u8>,

    /// Disable haptic vibration clicks.
    #[arg(long)]
    no_haptics: bool,

    /// Start a browser-based Loupedeck Live S preview/simulator on this address (e.g. `127.0.0.1:8643`).
    #[arg(long, num_args = 0..=1, default_missing_value = "127.0.0.1:8643")]
    web: Option<SocketAddr>,

    /// Simulator-only mode: do not open USB serial; automatically starts `--web` if unset.
    #[arg(long)]
    simulate: bool,

    /// Log level filter (error, warn, info, debug).
    #[arg(long, default_value = "info", env = "SC_LOUPEDECK_LOG")]
    log: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_new(&cli.log)
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    if let Some(path) = &cli.write_config {
        Config::save_default(path)?;
        println!("wrote default configuration to {}", path.display());
        return Ok(());
    }

    if cli.list_ports {
        let live_s = driver::discover_live_s().unwrap_or_default();
        if live_s.is_empty() {
            println!("No Loupedeck Live S (VID 0x2EC2 / PID 0x0006) detected.");
        } else {
            println!("Detected Loupedeck Live S device(s):");
            for dev in live_s {
                println!(
                    "  {} (serial={:?}, product={:?})",
                    dev.path, dev.serial_number, dev.product
                );
            }
        }
        let all = driver::list_usb_ports();
        if !all.is_empty() {
            println!("\nAll visible serial ports:");
            for port in all {
                println!("  {port}");
            }
        }
        return Ok(());
    }

    let mut config = match &cli.config {
        Some(path) => Config::load(path)?,
        None => {
            let default_path = Path::new("loupedeck.toml");
            if default_path.is_file() {
                Config::load(default_path)?
            } else {
                Config::default()
            }
        }
    };

    if let Some(port) = cli.port {
        config.serial_port = Some(port);
    }
    if let Some(pass) = cli.passphrase {
        config.passphrase = Some(pass);
    }
    if let Some(demo) = cli.demo {
        config.demo_mode = demo;
    }
    if let Some(brightness) = cli.brightness {
        config.brightness = brightness.min(MAX_BRIGHTNESS);
    }
    if cli.no_haptics {
        config.haptics = false;
    }

    let bundle_dir = resolve_bundle(cli.bundle)?;
    let web_addr = if cli.simulate {
        Some(cli.web.unwrap_or_else(|| "127.0.0.1:8643".parse().unwrap()))
    } else {
        cli.web
    };

    tracing::info!("using StarDeck bundle at {}", bundle_dir.display());
    host::run(HostOptions {
        bundle_dir,
        config,
        simulate_only: cli.simulate,
        web_addr,
    })
    .await
}

fn resolve_bundle(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        if dir.join("manifest.json").is_file() {
            return Ok(dir);
        }
        bail!("--bundle {} does not contain manifest.json", dir.display());
    }

    // Check next to executable (packaged Windows layout)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if parent.join("manifest.json").is_file() {
                return Ok(parent.to_owned());
            }
            let sibling = parent.join(BUNDLE_NAME);
            if sibling.join("manifest.json").is_file() {
                return Ok(sibling);
            }
        }
    }

    // Walk up from current working directory (repo dev layout)
    if let Ok(mut dir) = std::env::current_dir() {
        loop {
            let candidate = dir.join(BUNDLE_NAME);
            if candidate.join("manifest.json").is_file() {
                return Ok(candidate);
            }
            if !dir.pop() {
                break;
            }
        }
    }

    bail!(
        "could not find `{BUNDLE_NAME}` containing `manifest.json`; \
         run `cargo xtask generate` or pass `--bundle <path>`"
    );
}

mod config;
mod ingest;
mod media;
mod stream;
mod web;
mod wyze;

use crate::config::AppConfig;
use crate::ingest::{build_ingest, MediaPacket};
use crate::stream::hub::StreamHub;
use crate::web::{build_router, AppState};
use crate::wyze::auth::{WyzeAuthClient, WyzeTokens};
use crate::wyze::devices::{
    cameras_from_static_rtsp, demo_cameras, fetch_cameras, CameraInfo,
};
use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "wyzewatcher",
    version,
    about = "Native Linux Rust server for monitoring stock-firmware Wyze Cam v3 & v4 cameras"
)]
struct Cli {
    /// Path to configuration TOML file
    #[arg(short, long, default_value = "wyzewatcher.toml", global = true)]
    config: PathBuf,

    /// Run with synthetic demo Wyze Cam v3 & v4 feeds (no credentials or hardware needed)
    #[arg(long, global = true)]
    demo: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Interactively log in to Wyze (hidden password prompt) and save only OAuth tokens (0600)
    Login,
    /// Authenticate with Wyze and list discovered cameras
    ListCameras,
    /// Connect to a single camera briefly and report stream codec/FPS diagnostics
    Probe {
        /// Camera slug ID, nickname, or MAC address
        camera: String,
        /// Probe duration in seconds
        #[arg(short, long, default_value_t = 5)]
        seconds: u64,
    },
    /// Start the local web monitoring server
    Serve {
        /// Override bind address (e.g. 0.0.0.0:8080)
        #[arg(short, long)]
        bind: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("wyzewatcher=info,tower_http=info")),
        )
        .init();

    let cli = Cli::parse();
    let mut cfg = AppConfig::load(Some(&cli.config))?;

    match cli.command {
        Commands::Login => {
            run_interactive_login(&mut cfg).await?;
        }
        Commands::ListCameras => {
            let (cameras, _) = resolve_cameras(&cfg, cli.demo).await?;
            println!(
                "{:<22} {:<15} {:<16} {:<8} {:<15} FIRMWARE",
                "ID", "MODEL", "MAC", "PROTO", "IP"
            );
            println!("{}", "-".repeat(92));
            for cam in cameras {
                println!(
                    "{:<22} {:<15} {:<16} {:<8} {:<15} {}",
                    cam.id,
                    cam.model.display_name(),
                    cam.mac,
                    cam.protocol.label(),
                    cam.ip.as_deref().unwrap_or("-"),
                    cam.firmware_ver
                );
            }
        }
        Commands::Probe { camera, seconds } => {
            let (cameras, tokens) = resolve_cameras(&cfg, cli.demo).await?;
            let target = cameras
                .into_iter()
                .find(|c| {
                    c.id.eq_ignore_ascii_case(&camera)
                        || c.nickname.eq_ignore_ascii_case(&camera)
                        || c.mac.eq_ignore_ascii_case(&camera)
                })
                .ok_or_else(|| anyhow!("Camera '{camera}' not found"))?;

            run_probe(target, tokens, Duration::from_secs(seconds)).await?;
        }
        Commands::Serve { bind } => {
            if let Some(b) = bind {
                cfg.server.bind = b;
            }
            let (cameras, tokens) = match resolve_cameras(&cfg, cli.demo).await {
                Ok(res) => res,
                Err(e) => {
                    info!(
                        "Starting without active Wyze session ({e}); open the web UI to sign in."
                    );
                    (Vec::new(), None)
                }
            };
            info!("Loaded {} camera(s)", cameras.len());

            let hub = StreamHub::new(cameras, tokens, cfg.streaming.clone());
            let bind_addr = cfg.server.bind.clone();
            let state = AppState::new(hub, Arc::new(cfg), cli.demo);
            let app = build_router(state);

            let listener = tokio::net::TcpListener::bind(&bind_addr)
                .await
                .with_context(|| format!("Failed to bind HTTP server on {bind_addr}"))?;
            info!("WyzeWatcher web dashboard listening on http://{bind_addr}");

            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown_signal())
                .await?;
        }
    }

    Ok(())
}

async fn resolve_cameras(
    cfg: &AppConfig,
    demo: bool,
) -> Result<(Vec<CameraInfo>, Option<WyzeTokens>)> {
    if demo {
        info!("Running in --demo mode with synthetic Wyze Cam v3 & v4 streams");
        return Ok((demo_cameras(), None));
    }

    if cfg.has_token_cache() || cfg.has_wyze_credentials() {
        let auth = WyzeAuthClient::new(cfg.wyze.clone())?;
        let tokens = auth.get_valid_tokens().await?;
        match fetch_cameras(&auth, &tokens, cfg).await {
            Ok(cams) => return Ok((cams, Some(tokens))),
            Err(e) => {
                warn!("Initial Wyze device fetch failed ({e}); attempting token refresh");
                let refreshed = auth.refresh_tokens(&tokens).await?;
                let cams = fetch_cameras(&auth, &refreshed, cfg).await?;
                return Ok((cams, Some(refreshed)));
            }
        }
    }

    let static_cams = cameras_from_static_rtsp(cfg);
    if !static_cams.is_empty() {
        info!(
            "No Wyze cloud tokens configured; using {} static RTSP camera(s) from config",
            static_cams.len()
        );
        return Ok((static_cams, None));
    }

    Err(anyhow!(
        "No Wyze login tokens or static RTSP cameras configured. Run `wyzewatcher login` (recommended), configure `wyzewatcher.toml`, or run with `--demo`."
    ))
}

fn prompt_line(label: &str) -> Result<String> {
    print!("{label}");
    io::stdout().flush()?;
    let mut buf = String::new();
    io::stdin().read_line(&mut buf)?;
    Ok(buf.trim().to_string())
}

async fn run_interactive_login(cfg: &mut AppConfig) -> Result<()> {
    if cfg.wyze.api_id.is_empty() {
        cfg.wyze.api_id = prompt_line("Wyze Developer API ID (Key ID): ")?;
    }
    if cfg.wyze.api_key.is_empty() {
        cfg.wyze.api_key = rpassword::prompt_password("Wyze Developer API Key (hidden): ")?;
    }

    let email = if cfg.wyze.email.is_empty() {
        prompt_line("Wyze Account Email: ")?
    } else {
        cfg.wyze.email.clone()
    };
    let password = rpassword::prompt_password("Wyze Account Password (hidden, never saved): ")?;

    let totp_key = cfg.wyze.totp_key.clone();
    let auth = WyzeAuthClient::new(cfg.wyze.clone())?;
    auth.login_and_save(&email, &password, move || {
        if let Some(secret) = totp_key.as_deref() {
            crate::wyze::auth::generate_totp(secret)
        } else {
            prompt_line("Enter 6-digit Wyze 2FA Authenticator code: ")
        }
    })
    .await?;

    println!(
        "Login succeeded! OAuth tokens saved (0600) to {}",
        cfg.wyze.token_cache.display()
    );
    println!("Your Wyze password was NOT written to disk.");
    Ok(())
}

async fn run_probe(cam: CameraInfo, tokens: Option<WyzeTokens>, duration: Duration) -> Result<()> {
    info!(
        camera = %cam.nickname,
        model = %cam.model.display_name(),
        protocol = %cam.protocol.label(),
        "Probing stream for {}s...",
        duration.as_secs()
    );

    let ingest = build_ingest(&cam, tokens);
    let (tx, mut rx) = broadcast::channel(128);
    let (stop_tx, stop_rx) = watch::channel(false);

    let handle = tokio::spawn(async move { ingest.run(tx, stop_rx).await });

    let start = Instant::now();
    let mut video_frames = 0u64;
    let mut keyframes = 0u64;
    let mut audio_frames = 0u64;
    let mut total_bytes = 0usize;
    let mut dims: Option<(u32, u32)> = None;

    let deadline = tokio::time::sleep(duration);
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => break,
            pkt = rx.recv() => {
                match pkt {
                    Ok(MediaPacket::Video(vf)) => {
                        video_frames += 1;
                        if vf.is_keyframe { keyframes += 1; }
                        total_bytes += vf.data.len();
                        if let (Some(w), Some(h)) = (vf.width, vf.height) {
                            dims = Some((w, h));
                        }
                    }
                    Ok(MediaPacket::Audio(af)) => {
                        audio_frames += 1;
                        total_bytes += af.data.len();
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }

    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;

    let elapsed = start.elapsed().as_secs_f64().max(0.001);
    let fps = video_frames as f64 / elapsed;
    let kbps = (total_bytes as f64 * 8.0) / (elapsed * 1000.0);

    println!("Probe Results for '{}' ({})", cam.nickname, cam.model.display_name());
    println!("  Protocol     : {}", cam.protocol.label());
    println!(
        "  Resolution   : {}",
        dims.map(|(w, h)| format!("{w}x{h}")).unwrap_or_else(|| "unknown".into())
    );
    println!("  Video frames : {video_frames} ({keyframes} keyframes, {fps:.1} FPS)");
    println!("  Audio frames : {audio_frames}");
    println!("  Bitrate      : {kbps:.1} kbps");
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    info!("Received Ctrl+C, shutting down WyzeWatcher...");
}

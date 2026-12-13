# WyzeWatcher — Native Linux Rust App Plan (Wyze Cam v3 & v4)

## Goal Description

Build **`wyzewatcher`**, a **single, self-contained native Linux binary written in Rust** (no Docker, no Python/Node runtime) that monitors a mixed fleet of **Wyze Cam v3** and **Wyze Cam v4** cameras running **official Wyze firmware** (no flashing required) from a local webpage on your network.

---

## Camera Compatibility Matrix (v3 & v4)

| Feature | Wyze Cam v3 (`WYZE_CAKP2JFUS`) | Wyze Cam v4 (`HL_CAM4`) |
| :--- | :--- | :--- |
| **Video Codec & Res** | H.264 (1080p HD / 360p SD) | H.264 (2.5K QHD `2560×1440` / SD sub-stream) |
| **Audio Codec** | PCM / G.711 μ-law (PCMU) / A-law | AAC (TUTK/RTSP) or Opus (KVS) |
| **Primary Ingest** | **Local LAN TUTK P2P** (`ingest::tutk`) | **Official Native RTSP** (`ingest::rtsp`, if enabled in Wyze app on 2026+ firmware) or **Local LAN TUTK P2P w/ DTLS** (`ingest::tutk`) |
| **Fallback Ingest** | — | **AWS KVS WebRTC** (`ingest::kvs`) if a firmware update blocks TUTK |
| **Browser Video** | Direct H.264 pass-through (WebRTC + MSE) — zero video transcoding | Direct H.264 pass-through (WebRTC + MSE) — zero video transcoding |
| **Browser Audio** | G.711 PCMU pass-through (WebRTC) or Opus encode | AAC pass-through (MSE) or AAC→Opus transcode (WebRTC) |

> [!TIP]
> **Wyze Cam v4 Native RTSP Bonus:**
> Official Wyze Cam v4 firmware (`4.52.17.10+`, mid-2026) added built-in RTSP directly inside the standard firmware (`Camera Settings → Advanced Settings → RTSP` in the Wyze app — no flashing required). `wyzewatcher` will support direct local RTSP via the pure-Rust `retina` crate for any v4 camera where you enable it, while still supporting TUTK P2P and KVS WebRTC automatically for v4 cameras without RTSP enabled.

```mermaid
flowchart LR
    subgraph WyzeCloud["Wyze Cloud (Auth & Discovery)"]
        WAPI["Wyze API\n(API Key + Email/Pass + TOTP)"]
        KVS["AWS KVS Signaling\n(v4 Fallback)"]
    end

    subgraph LAN["Local Network"]
        V3["Wyze Cam v3\n(WYZE_CAKP2JFUS)"]
        V4A["Wyze Cam v4\n(HL_CAM4 — RTSP on)"]
        V4B["Wyze Cam v4\n(HL_CAM4 — TUTK/KVS)"]
    end

    subgraph App["wyzewatcher (Single Native Rust Binary)"]
        AUTH["wyze::auth & devices\n(reqwest + totp-rs)"]
        TUTK["ingest::tutk\n(v3 + v4 DTLS P2P)"]
        RTSP["ingest::rtsp\n(v4 Native RTSP via retina)"]
        KVSI["ingest::kvs\n(v4 WebRTC Fallback)"]
        AUD["media::audio\n(PCMU/AAC -> Opus)"]
        HUB["stream::hub\n(H.264 + Audio Broadcast)"]
        WEB["web::server\n(axum + webrtc-rs + rust-embed)"]
    end

    AUTH <--> WAPI
    V3 -->|LAN UDP P2P| TUTK
    V4A -->|LAN RTSP| RTSP
    V4B -->|LAN UDP P2P / DTLS| TUTK
    V4B -.->|Fallback WebRTC| KVSI
    KVSI <--> KVS
    TUTK --> AUD
    RTSP --> AUD
    KVSI --> HUB
    AUD --> HUB
    HUB --> WEB
    WEB -->|HTTP + WebRTC / MSE| BR["Web Browser(s)"]
```

---

## User Review Required

> [!IMPORTANT]
> **Key Technical Trade-Off — TUTK P2P Ingest Strategy (Required for v3, optional for v4):**
> Since you have **Wyze Cam v3** cameras (which do not have built-in RTSP on stock firmware), `wyzewatcher` **must** include a TUTK P2P ingest backend. We have two options in Rust:
> - **Option A — Pure-Rust TUTK Client (Recommended long-term):** Implement the reverse-engineered TUTK UDP/RDTP framing, Wyze ENR/XXTEA handshake, and v4 DTLS/HMAC-SHA1 extensions in pure Rust (modeled on `IDisposable/docker-wyze-bridge` / `open-tutk`). *Pros:* 100% pure Rust, zero `.so` files, trivial portability across Linux machines (`x86_64`, `aarch64`). *Cons:* More upfront protocol engineering.
> - **Option B — Dynamic FFI (`libIOTCAPIs_ALL.so`) via `libloading`:** Wrap ThroughTek's compiled C shared library behind a safe Rust module. *Pros:* Faster initial bring-up for v3/v4 TUTK. *Cons:* Requires shipping a proprietary `.so` file per CPU architecture alongside the binary.
>
> *Both options sit behind the same `CameraIngest` trait, so we can start with either or swap later without touching the rest of the app.*

> [!IMPORTANT]
> **Build & Credential Prerequisites:**
> - **Rust Toolchain:** `rustc`/`cargo` is not installed yet on this machine (`gcc` and `pkg-config` are already present). Installing `rustup` is a one-time build-machine setup; the compiled release binary can then run on any compatible Linux machine without Rust installed.
> - **Wyze Developer API Credentials:** Required from the [Wyze Developer Console](https://developer-api-console.wyze.com/) (`API_ID` + `API_KEY`, free with your regular Wyze account).

> [!WARNING]
> **Official Firmware Caveat:**
> Wyze firmware updates on v3 and v4 can occasionally change TUTK handshake/DTLS details. Once your cameras are streaming smoothly, consider disabling automatic firmware updates in the Wyze app (or enabling official RTSP on your v4 cameras for maximum stability).

---

## Open Questions

Whenever you're ready to start building, let me know:

1. **TUTK Strategy:** Pure-Rust TUTK (zero external `.so` files) or FFI to `libIOTCAPIs_ALL.so` for faster initial bring-up?
2. **Wyze Cam v4 RTSP:** Do your v4 cameras already have the `Advanced Settings → RTSP` toggle in the Wyze app (if so, we can prioritize `ingest::rtsp` for v4 right away)?
3. **2FA:** Is Two-Factor Authentication (TOTP authenticator app or SMS) enabled on your Wyze account?
4. **Streaming Mode & Audio:** Do you want **on-demand** streaming (connect when a browser tab is open) or **always-on**? And do you need live **audio** in the webpage, or video-only to start?

---

## Proposed Crate & Directory Architecture

```text
wyzewatcher/
├── Cargo.toml
├── wyzewatcher.toml.example    # Config template (Wyze creds, optional v4 RTSP overrides, ports, auth)
├── .gitignore                  # Ignores wyzewatcher.toml, token cache, target/
├── deploy/
│   └── wyzewatcher.service     # Optional systemd unit for running as a Linux daemon
├── src/
│   ├── main.rs                 # CLI (`list-cameras`, `probe`, `serve`), Tokio runtime, shutdown
│   ├── config.rs               # TOML + env var config parsing & per-camera overrides
│   ├── wyze/
│   │   ├── mod.rs
│   │   ├── auth.rs             # Wyze API login (API_ID/API_KEY, TOTP 2FA, token persistence)
│   │   └── devices.rs          # Camera discovery, v3 (`WYZE_CAKP2JFUS`) & v4 (`HL_CAM4`) detection
│   ├── ingest/
│   │   ├── mod.rs              # `CameraIngest` trait + `MediaPacket` (H.264 NALUs + Audio)
│   │   ├── tutk.rs             # Local LAN TUTK P2P ingest (v3 classic + v4 DTLS/HMAC-SHA1)
│   │   ├── rtsp.rs             # Local LAN RTSP ingest via `retina` (for v4 with native RTSP on)
│   │   └── kvs.rs              # AWS KVS WebRTC fallback ingest (for v4 if TUTK/RTSP unavailable)
│   ├── media/
│   │   ├── mod.rs
│   │   ├── h264.rs             # SPS/PPS caching & Annex-B NALU framing (1080p v3 & 2.5K v4)
│   │   └── audio.rs            # Audio normalization: v3 PCM/PCMU & v4 AAC -> Opus / PCMU
│   ├── stream/
│   │   ├── mod.rs
│   │   ├── hub.rs              # Per-camera broadcast hub + on-demand/always-on lifecycle
│   │   ├── webrtc_out.rs       # Browser-facing WebRTC (WHEP: POST /api/whep/:camera_id)
│   │   └── mse_out.rs          # Fallback fMP4 / MSE over WebSocket (GET /api/mse/:camera_id)
│   └── web/
│       ├── mod.rs              # Axum router, REST API (/api/cameras), optional auth middleware
│       └── assets.rs           # `rust-embed` static file serving
└── web/                        # Embedded into the binary at compile time
    ├── index.html              # Multi-camera grid (1x1, 2x2, 3x3, fullscreen)
    ├── app.js                  # WebRTC (WHEP) + MSE fallback, auto-reconnect, audio toggle, quality
    └── styles.css              # Dark-mode monitoring UI with model/protocol/FPS badges
```

---

## Core Rust Dependencies (`Cargo.toml` Overview)

| Purpose | Crate(s) |
| :--- | :--- |
| Async runtime | `tokio` (full) |
| HTTP server & WebSockets | `axum`, `tower-http` |
| HTTP client (Wyze API) | `reqwest` (`rustls-tls`, `json`) |
| WebRTC (Browser & KVS) | `webrtc` (`webrtc-rs`) |
| RTSP Client (v4 native RTSP) | `retina` (pure Rust) |
| Audio Decoding / Opus | `symphonia` (pure-Rust AAC/PCM decode), `opus` or `audiopus` (WebRTC Opus encode) |
| Embedded Web UI | `rust-embed`, `mime_guess` |
| Serialization & Config | `serde`, `serde_json`, `toml` |
| Auth / Crypto / 2FA | `totp-rs`, `hmac`, `sha1`, `sha2`, `aes`, `md-5` |
| Logging & CLI | `tracing`, `tracing-subscriber`, `clap` |

---

## Phased Implementation Roadmap

### Phase 1: Project Skeleton, Config, & Wyze Discovery
- Initialize Cargo project, CLI (`wyzewatcher`), and `wyzewatcher.toml` / env config loader.
- Implement `wyze::auth` (`API_ID`, `API_KEY`, `WYZE_EMAIL`, `WYZE_PASSWORD`, optional `TOTP_KEY`, local token cache).
- Implement `wyze::devices` to discover all cameras and classify `WYZE_CAKP2JFUS` (v3) and `HL_CAM4` (v4) with their MAC, LAN IP, P2P ID, ENR key, and selected ingest backend.
- **Milestone:** `wyzewatcher list-cameras` lists all your v3 and v4 cameras natively.

### Phase 2: Camera Ingest Backends (v3 & v4)
- Implement `CameraIngest` trait + `media::h264` (SPS/PPS keyframe caching so browsers start displaying instantly).
- Implement **`ingest::rtsp`** (`retina`) for any v4 cameras with official RTSP enabled.
- Implement **`ingest::tutk`** for all **v3** cameras and non-RTSP **v4** cameras (supporting both classic ENR/XXTEA and v4 DTLS/HMAC-SHA1).
- Implement **`ingest::kvs`** as an automatic fallback for **v4** cameras if TUTK is blocked by firmware.
- Implement `media::audio` to normalize v3 PCMU/PCM and v4 AAC into browser-compatible Opus/PCMU.
- **Milestone:** `wyzewatcher probe "<camera>"` connects to both a v3 and a v4 camera and reports live codec, resolution (`1080p` / `2.5K`), FPS, and audio format.

### Phase 3: Broadcast Hub & Browser Streaming
- Implement `stream::hub` with on-demand startup/idle-teardown (and configurable always-on mode).
- Implement `stream::webrtc_out` (`POST /api/whep/:id`) for sub-second WebRTC playback.
- Implement `stream::mse_out` (`GET /api/mse/:id`) as a WebSocket fMP4 fallback.
- Add optional SD/HD quality selection (especially useful when viewing many 2.5K v4 feeds simultaneously in a grid).

### Phase 4: Embedded Web UI & Linux Deployment
- Build the responsive multi-camera dashboard in `web/` and embed it into the binary via `rust-embed`:
  - Grid layouts (`1x1`, `2x2`, `3x3`, fullscreen), drag/reorder or pinned order
  - Live status badges showing model (`v3` / `v4`), ingest protocol (`RTSP` / `TUTK` / `KVS`), resolution, and FPS
  - Per-camera mute/unmute, snapshot capture, and automatic reconnect with exponential backoff
  - Optional Basic/Session authentication for LAN security
- Add `deploy/wyzewatcher.service` (`systemd`) and `README.md`.

---

## Verification Plan

### Automated Tests
1. **Unit tests** (`cargo test`):
   - Config loading (TOML + env overrides + per-camera RTSP overrides)
   - Wyze API device parsing & classification for `WYZE_CAKP2JFUS` (v3) and `HL_CAM4` (v4) fixtures
   - H.264 Annex-B NALU parser & SPS/PPS injection
   - Audio normalization (PCMU & AAC fixture decoding)
   - Stream hub on-demand start/stop lifecycle with a mock `CameraIngest`
2. **Build & Lint Checks:**
   ```bash
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo build --release
   ```

### Manual Verification
1. Run `./target/release/wyzewatcher list-cameras` and confirm all v3 and v4 cameras appear with correct model detection.
2. Run `./target/release/wyzewatcher probe "<v3-cam>"` and `./target/release/wyzewatcher probe "<v4-cam>"` to verify live video + audio frames from both models.
3. Run `./target/release/wyzewatcher serve` and open `http://<host-ip>:8080` in a browser (locally and from another LAN device).
4. Verify simultaneous playback of mixed v3 (1080p) and v4 (2.5K) streams in the grid, audio toggle, fullscreen, and reconnect behavior.
5. Copy the standalone release binary (`target/release/wyzewatcher`) + `wyzewatcher.toml` to another Linux host and verify it runs with zero Docker/runtime dependencies.

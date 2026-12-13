# WyzeWatcher

A single-binary, native Linux Rust application for monitoring stock-firmware **Wyze Cam v3** (`WYZE_CAKP2JFUS`) and **Wyze Cam v4** (`HL_CAM4`) cameras from a local webpage — **no Docker and no custom camera firmware flashing required**.

## Features
- **Single portable Linux binary:** Embedded dark-mode multi-camera web dashboard (`1×1`, `2×2`, `3×3`, fullscreen, snapshots, mute/unmute) compiled straight into the executable.
- **Secure token-based login:** Interactive `wyzewatcher login` prompts for your password with hidden input and stores **only** OAuth tokens (`0600` permissions) — never your Wyze password.
- **Wyze Cam v3 & v4 support:**
  - Automatic Wyze Developer API authentication (with TOTP 2FA support) & camera discovery.
  - **Wyze Cam v4 native RTSP** (`ingest::rtsp` via `retina`) when `Camera Settings → Advanced Settings → RTSP` is enabled in the Wyze app (zero cloud dependency).
  - **Local LAN TUTK P2P** (`ingest::tutk`) for Wyze Cam v3 and non-RTSP v4 cameras.
  - **AWS KVS WebRTC** (`ingest::kvs`) fallback for v4 cameras.
- **Zero video transcoding:** Direct H.264 pass-through to browsers via **WebRTC (WHEP)** with WebSocket fallback and on-demand or always-on streaming modes.

## Quick Start

### 1. Build
```bash
cargo build --release
```
The standalone binary is produced at `target/release/wyzewatcher`.

### 2. Try Demo Mode (No Credentials Needed)
```bash
./target/release/wyzewatcher --demo list-cameras
./target/release/wyzewatcher --demo probe front-porch-v4 --seconds 2
./target/release/wyzewatcher --demo serve
```
Open `http://localhost:8080` in your browser.

### 3. Log In & Connect Your Real Wyze Cameras (No Plaintext Password)
1. Generate a free `API_ID` and `API_KEY` at the [Wyze Developer Console](https://developer-api-console.wyze.com/).
2. Run the interactive login once (your password is hidden and **never** saved to disk; only the OAuth tokens are saved with `0600` permissions to `.wyzewatcher-tokens.json`):
   ```bash
   ./target/release/wyzewatcher login
   ```
3. *(Optional)* Copy `wyzewatcher.toml.example` to `wyzewatcher.toml` if you want to customize the bind address, enable Basic Auth, or add direct `rtsp_url` entries for Wyze Cam v4 cameras with native RTSP enabled.
4. Verify discovery & streaming:
   ```bash
   ./target/release/wyzewatcher list-cameras
   ./target/release/wyzewatcher probe "Front Porch"
   ./target/release/wyzewatcher serve
   ```

### 4. Run as a Linux `systemd` Service (Optional)
Copy `target/release/wyzewatcher`, `wyzewatcher.toml`, and `.wyzewatcher-tokens.json` to `/opt/wyzewatcher`, then install [deploy/wyzewatcher.service](deploy/wyzewatcher.service):
```bash
sudo cp deploy/wyzewatcher.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now wyzewatcher
```

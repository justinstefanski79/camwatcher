const grid = document.getElementById("grid");
const summary = document.getElementById("cam-summary");
const cardTpl = document.getElementById("camera-card-tpl");
const refreshBtn = document.getElementById("refresh-btn");

const activePeers = new Map();

document.querySelectorAll(".grid-picker button").forEach((btn) => {
  btn.addEventListener("click", () => {
    document.querySelectorAll(".grid-picker button").forEach((b) => b.classList.remove("active"));
    btn.classList.add("active");
    grid.className = `camera-grid cols-${btn.dataset.cols}`;
  });
});

refreshBtn.addEventListener("click", () => loadCameras());

async function connectWhep(cam, videoEl, overlayEl, statusEl) {
  const existing = activePeers.get(cam.id);
  if (existing) {
    existing.close();
    activePeers.delete(cam.id);
  }

  overlayEl.textContent = `Connecting via WebRTC (${cam.protocol})…`;
  overlayEl.classList.remove("hidden");
  statusEl.textContent = "connecting";
  statusEl.className = "status-pill connecting";

  const pc = new RTCPeerConnection({
    iceServers: [{ urls: "stun:stun.l.google.com:19302" }],
  });
  activePeers.set(cam.id, pc);

  pc.addTransceiver("video", { direction: "recvonly" });
  pc.addTransceiver("audio", { direction: "recvonly" });

  pc.ontrack = (ev) => {
    if (ev.streams && ev.streams[0]) {
      videoEl.srcObject = ev.streams[0];
    } else {
      const ms = videoEl.srcObject || new MediaStream();
      ms.addTrack(ev.track);
      videoEl.srcObject = ms;
    }
    overlayEl.classList.add("hidden");
    statusEl.textContent = "streaming";
    statusEl.className = "status-pill streaming";
  };

  pc.onconnectionstatechange = () => {
    if (pc.connectionState === "failed" || pc.connectionState === "disconnected") {
      overlayEl.textContent = "Stream disconnected — click ↻ to retry";
      overlayEl.classList.remove("hidden");
      statusEl.textContent = "error";
      statusEl.className = "status-pill error";
    }
  };

  try {
    const offer = await pc.createOffer();
    await pc.setLocalDescription(offer);

    const resp = await fetch(`/api/whep/${encodeURIComponent(cam.id)}`, {
      method: "POST",
      headers: { "Content-Type": "application/sdp" },
      body: offer.sdp,
    });
    if (!resp.ok) {
      throw new Error(`HTTP ${resp.status}: ${await resp.text()}`);
    }
    const answerSdp = await resp.text();
    await pc.setRemoteDescription({ type: "answer", sdp: answerSdp });
  } catch (err) {
    overlayEl.textContent = `WebRTC error: ${err.message}`;
    overlayEl.classList.remove("hidden");
    statusEl.textContent = "error";
    statusEl.className = "status-pill error";
  }
}

function renderCameraCard(cam) {
  const node = cardTpl.content.cloneNode(true);
  const card = node.querySelector(".camera-card");
  card.dataset.id = cam.id;

  card.querySelector(".cam-name").textContent = cam.nickname;
  card.querySelector(".badge.model").textContent = cam.model;
  card.querySelector(".badge.proto").textContent = cam.protocol;
  const resEl = card.querySelector(".badge.res");
  resEl.textContent = cam.width && cam.height ? `${cam.width}×${cam.height}` : cam.firmware_ver || "stock";

  const statusEl = card.querySelector(".status-pill");
  const videoEl = card.querySelector("video");
  const overlayEl = card.querySelector(".overlay-msg");
  const metaEl = card.querySelector(".meta");
  metaEl.textContent = cam.ip ? `${cam.ip} • frames: ${cam.frames_received}` : `frames: ${cam.frames_received}`;

  const muteBtn = card.querySelector(".mute-btn");
  muteBtn.addEventListener("click", () => {
    videoEl.muted = !videoEl.muted;
    muteBtn.textContent = videoEl.muted ? "🔇 Muted" : "🔊 Audio";
  });

  card.querySelector(".snap-btn").addEventListener("click", () => {
    if (!videoEl.videoWidth) return;
    const canvas = document.createElement("canvas");
    canvas.width = videoEl.videoWidth;
    canvas.height = videoEl.videoHeight;
    canvas.getContext("2d").drawImage(videoEl, 0, 0);
    const link = document.createElement("a");
    link.download = `${cam.id}-${Date.now()}.png`;
    link.href = canvas.toDataURL("image/png");
    link.click();
  });

  card.querySelector(".reconnect-btn").addEventListener("click", () => {
    connectWhep(cam, videoEl, overlayEl, statusEl);
  });

  card.querySelector(".fs-btn").addEventListener("click", () => {
    if (videoEl.requestFullscreen) videoEl.requestFullscreen();
  });

  grid.appendChild(node);
  connectWhep(cam, videoEl, overlayEl, statusEl);
}

async function loadCameras() {
  for (const pc of activePeers.values()) pc.close();
  activePeers.clear();
  grid.innerHTML = "";

  try {
    const resp = await fetch("/api/cameras");
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const cameras = await resp.json();

    summary.textContent = `${cameras.length} camera${cameras.length === 1 ? "" : "s"}`;
    if (cameras.length === 0) {
      grid.innerHTML = `<div class="empty-state">No cameras configured or discovered yet. Check <code>wyzewatcher.toml</code> or run with <code>--demo</code>.</div>`;
      return;
    }
    cameras.forEach(renderCameraCard);
  } catch (err) {
    summary.textContent = "Disconnected";
    grid.innerHTML = `<div class="empty-state">Failed to load cameras: ${err.message}</div>`;
  }
}

async function pollStatus() {
  try {
    const resp = await fetch("/api/cameras");
    if (!resp.ok) return;
    const cameras = await resp.json();
    for (const cam of cameras) {
      const card = grid.querySelector(`.camera-card[data-id="${CSS.escape(cam.id)}"]`);
      if (!card) continue;
      const metaEl = card.querySelector(".meta");
      metaEl.textContent = cam.ip
        ? `${cam.ip} • frames: ${cam.frames_received}`
        : `frames: ${cam.frames_received}`;
      if (cam.width && cam.height) {
        card.querySelector(".badge.res").textContent = `${cam.width}×${cam.height}`;
      }
      if (cam.last_error) {
        const overlayEl = card.querySelector(".overlay-msg");
        overlayEl.textContent = cam.last_error;
      }
    }
  } catch (_) {}
}

loadCameras();
setInterval(pollStatus, 4000);

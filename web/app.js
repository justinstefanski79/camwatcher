const grid = document.getElementById("grid");
const summary = document.getElementById("cam-summary");
const cardTpl = document.getElementById("camera-card-tpl");
const refreshBtn = document.getElementById("refresh-btn");
const accountBtn = document.getElementById("account-btn");

const loginModal = document.getElementById("login-modal");
const loginClose = document.getElementById("login-close");
const loginForm = document.getElementById("login-form");
const loginError = document.getElementById("login-error");
const loginSubmit = document.getElementById("login-submit");
const logoutBtn = document.getElementById("logout-btn");

const mfaForm = document.getElementById("mfa-form");
const mfaError = document.getElementById("mfa-error");
const mfaSubmit = document.getElementById("mfa-submit");
const mfaBack = document.getElementById("mfa-back");

const activePeers = new Map();
let currentChallengeId = null;

document.querySelectorAll(".grid-picker button").forEach((btn) => {
  btn.addEventListener("click", () => {
    document.querySelectorAll(".grid-picker button").forEach((b) => b.classList.remove("active"));
    btn.classList.add("active");
    grid.className = `camera-grid cols-${btn.dataset.cols}`;
  });
});

refreshBtn.addEventListener("click", () => loadCameras());
accountBtn.addEventListener("click", () => openLoginModal());
loginClose.addEventListener("click", () => closeLoginModal());

mfaBack.addEventListener("click", () => {
  currentChallengeId = null;
  mfaForm.classList.add("hidden");
  loginForm.classList.remove("hidden");
  mfaError.classList.add("hidden");
});

function openLoginModal() {
  loginError.classList.add("hidden");
  mfaError.classList.add("hidden");
  mfaForm.classList.add("hidden");
  loginForm.classList.remove("hidden");
  loginModal.classList.remove("hidden");
}

function closeLoginModal() {
  loginModal.classList.add("hidden");
}

loginForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  loginError.classList.add("hidden");
  loginSubmit.disabled = true;
  loginSubmit.textContent = "Signing in…";

  try {
    const resp = await fetch("/api/auth/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        api_id: document.getElementById("f-api-id").value,
        api_key: document.getElementById("f-api-key").value,
        email: document.getElementById("f-email").value,
        password: document.getElementById("f-password").value,
      }),
    });
    const data = await resp.json();
    if (!resp.ok) {
      throw new Error(data.error || `HTTP ${resp.status}`);
    }

    if (data.status === "mfa_required") {
      currentChallengeId = data.challenge_id;
      loginForm.classList.add("hidden");
      mfaForm.classList.remove("hidden");
      document.getElementById("f-mfa-code").value = "";
      document.getElementById("f-mfa-code").focus();
      return;
    }

    document.getElementById("f-password").value = "";
    closeLoginModal();
    await checkAuthAndLoad();
  } catch (err) {
    loginError.textContent = err.message;
    loginError.classList.remove("hidden");
  } finally {
    loginSubmit.disabled = false;
    loginSubmit.textContent = "Sign In";
  }
});

mfaForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  mfaError.classList.add("hidden");
  mfaSubmit.disabled = true;
  mfaSubmit.textContent = "Verifying…";

  try {
    const resp = await fetch("/api/auth/mfa", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        challenge_id: currentChallengeId,
        code: document.getElementById("f-mfa-code").value,
      }),
    });
    const data = await resp.json();
    if (!resp.ok) {
      throw new Error(data.error || `HTTP ${resp.status}`);
    }
    document.getElementById("f-password").value = "";
    currentChallengeId = null;
    closeLoginModal();
    await checkAuthAndLoad();
  } catch (err) {
    mfaError.textContent = err.message;
    mfaError.classList.remove("hidden");
  } finally {
    mfaSubmit.disabled = false;
    mfaSubmit.textContent = "Verify & Connect";
  }
});

logoutBtn.addEventListener("click", async () => {
  await fetch("/api/auth/logout", { method: "POST" });
  logoutBtn.classList.add("hidden");
  await checkAuthAndLoad();
});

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
      grid.innerHTML = `<div class="empty-state">No cameras loaded yet. Click <strong>Wyze Login</strong> above to sign in with your Wyze account and API key.</div>`;
      return;
    }
    cameras.forEach(renderCameraCard);
  } catch (err) {
    summary.textContent = "Disconnected";
    grid.innerHTML = `<div class="empty-state">Failed to load cameras: ${err.message}</div>`;
  }
}

async function checkAuthAndLoad() {
  try {
    const resp = await fetch("/api/auth/status");
    if (resp.ok) {
      const status = await resp.json();
      if (status.demo) {
        accountBtn.textContent = "Demo Mode";
        logoutBtn.classList.add("hidden");
      } else if (status.authenticated) {
        accountBtn.textContent = "Wyze Account";
        logoutBtn.classList.remove("hidden");
      } else {
        accountBtn.textContent = "Wyze Login";
        logoutBtn.classList.add("hidden");
        openLoginModal();
      }
    }
  } catch (_) {}
  await loadCameras();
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

checkAuthAndLoad();
setInterval(pollStatus, 4000);

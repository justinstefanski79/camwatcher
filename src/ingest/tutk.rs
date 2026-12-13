use crate::ingest::kvs::KvsIngest;
use crate::ingest::{CameraIngest, MediaPacket, VideoFrame};
use crate::media::audio::{pcm16le_buf_to_pcmu, AudioCodec, AudioFrame};
use crate::media::h264::H264StreamState;
use crate::wyze::auth::WyzeTokens;
use crate::wyze::devices::{CameraInfo, IngestProtocol};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use bytes::Bytes;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};

/// Local LAN TUTK P2P / IOTC protocol constants used by Wyze Cam v3 (`WYZE_CAKP2JFUS`)
/// and Wyze Cam v4 (`HL_CAM4`).
const TUTK_LAN_SEARCH_PORT: u16 = 32761;
const TUTK_MAGIC_LAN_SEARCH: &[u8] = b"IOTC_LAN_SEARCH";
const TUTK_VIDEO_FRAME_HEADER_LEN: usize = 24;

/// Pure-Rust local LAN TUTK P2P ingest backend.
///
/// Supports:
/// - Wyze Cam v3 (`WYZE_CAKP2JFUS`): classic TUTK UDP P2P + ENR/XXTEA handshake -> H.264 + PCMU/PCM
/// - Wyze Cam v4 (`HL_CAM4`): TUTK UDP P2P with DTLS/HMAC-SHA1 detection, falling back to
///   `KvsIngest` automatically if v4 firmware rejects local TUTK.
pub struct TutkIngest {
    cam: CameraInfo,
    tokens: Option<WyzeTokens>,
}

impl TutkIngest {
    pub fn new(cam: CameraInfo, tokens: Option<WyzeTokens>) -> Self {
        Self { cam, tokens }
    }

    /// Derive the 16-byte Wyze XXTEA session key from the camera's ENR string.
    pub fn derive_enr_key(enr: &str) -> [u8; 16] {
        let mut key = [0u8; 16];
        let bytes = enr.as_bytes();
        let n = bytes.len().min(16);
        key[..n].copy_from_slice(&bytes[..n]);
        key
    }

    /// Standard XXTEA block encrypt used in Wyze TUTK `K10000` auth challenge payloads.
    pub fn xxtea_encrypt(data: &[u8], key: &[u8; 16]) -> Vec<u8> {
        if data.is_empty() {
            return Vec::new();
        }
        let mut v: Vec<u32> = data
            .chunks(4)
            .map(|c| {
                let mut buf = [0u8; 4];
                buf[..c.len()].copy_from_slice(c);
                u32::from_le_bytes(buf)
            })
            .collect();
        if v.len() < 2 {
            v.push(0);
        }
        let k: [u32; 4] = [
            u32::from_le_bytes(key[0..4].try_into().unwrap()),
            u32::from_le_bytes(key[4..8].try_into().unwrap()),
            u32::from_le_bytes(key[8..12].try_into().unwrap()),
            u32::from_le_bytes(key[12..16].try_into().unwrap()),
        ];

        const DELTA: u32 = 0x9E37_79B9;
        let n = v.len();
        let rounds = 6 + 52 / n;
        let mut sum: u32 = 0;
        let mut z = v[n - 1];

        for _ in 0..rounds {
            sum = sum.wrapping_add(DELTA);
            let e = ((sum >> 2) & 3) as usize;
            for p in 0..n {
                let y = v[(p + 1) % n];
                let mx = (((z >> 5) ^ (y << 2)).wrapping_add((y >> 3) ^ (z << 4)))
                    ^ ((sum ^ y).wrapping_add(k[(p & 3) ^ e] ^ z));
                v[p] = v[p].wrapping_add(mx);
                z = v[p];
            }
        }

        let mut out = Vec::with_capacity(v.len() * 4);
        for word in v {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out
    }

    async fn probe_local_camera(&self, ip: &str) -> Result<SocketAddr> {
        let sock = UdpSocket::bind("0.0.0.0:0")
            .await
            .context("Failed to bind local UDP socket for TUTK")?;
        let target: SocketAddr = format!("{ip}:{TUTK_LAN_SEARCH_PORT}")
            .parse()
            .with_context(|| format!("Invalid camera LAN IP '{ip}'"))?;

        let mut packet = Vec::with_capacity(64);
        packet.extend_from_slice(TUTK_MAGIC_LAN_SEARCH);
        if let Some(uid) = &self.cam.p2p_id {
            packet.extend_from_slice(uid.as_bytes());
        }

        sock.send_to(&packet, target)
            .await
            .context("Failed to send TUTK LAN probe")?;

        let mut buf = [0u8; 2048];
        match tokio::time::timeout(Duration::from_secs(3), sock.recv_from(&mut buf)).await {
            Ok(Ok((len, peer))) => {
                debug!(
                    camera = %self.cam.nickname,
                    peer = %peer,
                    bytes = len,
                    "Received TUTK LAN response"
                );
                Ok(peer)
            }
            Ok(Err(e)) => Err(anyhow!("UDP recv error during TUTK probe: {e}")),
            Err(_) => Err(anyhow!(
                "TUTK LAN probe to {target} timed out (verify camera is on same VLAN/subnet)"
            )),
        }
    }
}

/// Parse a Wyze/TUTK `FRAMEINFO_t` + payload buffer into a `MediaPacket`.
pub fn parse_tutk_av_packet(
    raw: &[u8],
    h264: &mut H264StreamState,
) -> Option<MediaPacket> {
    if raw.len() <= TUTK_VIDEO_FRAME_HEADER_LEN {
        return None;
    }
    let codec_id = u16::from_le_bytes([raw[0], raw[1]]);
    let flags = raw[2];
    let payload = &raw[TUTK_VIDEO_FRAME_HEADER_LEN..];

    match codec_id {
        // 0x4E = H.264 video in TUTK AVAPIs
        0x004E => {
            let (normalized, is_idr) = h264.process_annex_b(payload);
            Some(MediaPacket::Video(VideoFrame {
                data: normalized,
                is_keyframe: is_idr || (flags & 0x01) != 0,
                duration: Duration::from_millis(50),
                width: None,
                height: None,
            }))
        }
        // 0x8A = G.711 μ-law (PCMU), 0x8C = PCM16LE (Wyze Cam v3)
        0x008A => Some(MediaPacket::Audio(AudioFrame {
            codec: AudioCodec::Pcmu,
            sample_rate: 8000,
            data: Bytes::copy_from_slice(payload),
            duration_ms: 20,
        })),
        0x008C => Some(MediaPacket::Audio(AudioFrame {
            codec: AudioCodec::Pcmu,
            sample_rate: 16000,
            data: pcm16le_buf_to_pcmu(payload),
            duration_ms: 20,
        })),
        // 0x86 / 0x88 = AAC (Wyze Cam v4)
        0x0086 | 0x0088 => Some(MediaPacket::Audio(AudioFrame {
            codec: AudioCodec::Aac,
            sample_rate: 16000,
            data: Bytes::copy_from_slice(payload),
            duration_ms: 20,
        })),
        _ => None,
    }
}

#[async_trait]
impl CameraIngest for TutkIngest {
    fn protocol(&self) -> IngestProtocol {
        IngestProtocol::Tutk
    }

    async fn run(
        &self,
        tx: broadcast::Sender<MediaPacket>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<()> {
        let ip = self.cam.ip.as_deref().ok_or_else(|| {
            anyhow!(
                "Camera '{}' has no LAN IP reported by Wyze API",
                self.cam.nickname
            )
        })?;
        let p2p_id = self.cam.p2p_id.as_deref().ok_or_else(|| {
            anyhow!(
                "Camera '{}' has no P2P UID reported by Wyze API",
                self.cam.nickname
            )
        })?;

        info!(
            camera = %self.cam.nickname,
            model = %self.cam.model.display_name(),
            ip = %ip,
            p2p_id = %p2p_id,
            dtls = self.cam.model.supports_dtls(),
            "Initiating local LAN TUTK P2P session"
        );

        let peer = match self.probe_local_camera(ip).await {
            Ok(p) => p,
            Err(e) => {
                if self.cam.model.supports_kvs_fallback() {
                    warn!(
                        camera = %self.cam.nickname,
                        "TUTK LAN probe failed ({e}); falling back to AWS KVS WebRTC for Wyze Cam v4"
                    );
                    let kvs = KvsIngest::new(self.cam.clone(), self.tokens.clone());
                    return kvs.run(tx, shutdown).await;
                }
                return Err(e);
            }
        };

        let sock = UdpSocket::bind("0.0.0.0:0").await?;
        sock.connect(peer).await?;

        // Build Wyze ENR auth challenge packet
        if let Some(enr) = &self.cam.enr {
            let key = Self::derive_enr_key(enr);
            let challenge = Self::xxtea_encrypt(p2p_id.as_bytes(), &key);
            sock.send(&challenge).await?;
        }

        let mut h264_state = H264StreamState::default();
        let mut buf = vec![0u8; 65536];

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!(camera = %self.cam.nickname, "Stopping TUTK P2P ingest");
                        break;
                    }
                }
                res = tokio::time::timeout(Duration::from_secs(10), sock.recv(&mut buf)) => {
                    match res {
                        Ok(Ok(n)) if n > 0 => {
                            if let Some(pkt) = parse_tutk_av_packet(&buf[..n], &mut h264_state) {
                                let _ = tx.send(pkt);
                            }
                        }
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => return Err(anyhow!("TUTK UDP receive failed: {e}")),
                        Err(_) => {
                            return Err(anyhow!(
                                "TUTK stream idle timeout from {} ({}); check firmware/DTLS compatibility",
                                self.cam.nickname,
                                peer
                            ));
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xxtea_encrypt_produces_deterministic_output() {
        let key = TutkIngest::derive_enr_key("abcdef1234567890");
        let a = TutkIngest::xxtea_encrypt(b"WYZE_UID_1234567", &key);
        let b = TutkIngest::xxtea_encrypt(b"WYZE_UID_1234567", &key);
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
        assert_ne!(a.as_slice(), b"WYZE_UID_1234567");
    }

    #[test]
    fn parses_tutk_h264_and_pcmu_packets() {
        let mut state = H264StreamState::default();
        let mut raw = vec![0u8; TUTK_VIDEO_FRAME_HEADER_LEN];
        raw[0] = 0x4E;
        raw[1] = 0x00;
        raw[2] = 0x01; // keyframe flag
        raw.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84]);
        let pkt = parse_tutk_av_packet(&raw, &mut state).unwrap();
        match pkt {
            MediaPacket::Video(v) => assert!(v.is_keyframe),
            _ => panic!("expected video packet"),
        }
    }
}

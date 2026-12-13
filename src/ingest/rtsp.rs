use crate::ingest::{CameraIngest, MediaPacket, VideoFrame};
use crate::media::audio::{AudioCodec, AudioFrame};
use crate::media::h264::{avcc_to_annex_b, parse_avc_config_record, H264StreamState};
use crate::wyze::devices::{CameraInfo, IngestProtocol};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use retina::client::{Credentials, Demuxed, PlayOptions, Session, SessionOptions, SetupOptions};
use retina::codec::{CodecItem, ParametersRef};
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};
use url::Url;

/// Pure-Rust RTSP ingest powered by `retina`.
/// Ideal for Wyze Cam v4 running official mid-2026+ firmware with `Advanced Settings -> RTSP` enabled.
pub struct RtspIngest {
    cam: CameraInfo,
}

impl RtspIngest {
    pub fn new(cam: CameraInfo) -> Self {
        Self { cam }
    }
}

#[async_trait]
impl CameraIngest for RtspIngest {
    fn protocol(&self) -> IngestProtocol {
        IngestProtocol::Rtsp
    }

    async fn run(
        &self,
        tx: broadcast::Sender<MediaPacket>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<()> {
        let raw_url = self
            .cam
            .rtsp_url
            .as_deref()
            .ok_or_else(|| anyhow!("Camera '{}' has no rtsp_url configured", self.cam.nickname))?;

        let mut parsed = Url::parse(raw_url).context("Invalid RTSP URL")?;
        let creds = if !parsed.username().is_empty() {
            let user = parsed.username().to_string();
            let pass = parsed.password().unwrap_or("").to_string();
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            Some(Credentials {
                username: user,
                password: pass,
            })
        } else {
            None
        };

        info!(
            camera = %self.cam.nickname,
            url = %parsed,
            "Connecting via native RTSP (retina)"
        );

        let mut opts = SessionOptions::default().user_agent("wyzewatcher/0.1.0".to_string());
        if let Some(c) = creds {
            opts = opts.creds(Some(c));
        }

        let mut session = Session::describe(parsed, opts)
            .await
            .context("RTSP DESCRIBE failed")?;

        let mut video_idx = None;
        let mut audio_idx = None;
        let mut h264_state = H264StreamState::default();
        let mut video_dims: Option<(u32, u32)> = None;

        for (i, stream) in session.streams().iter().enumerate() {
            if stream.media() == "video" && stream.encoding_name() == "h264" && video_idx.is_none()
            {
                video_idx = Some(i);
                if let Some(ParametersRef::Video(vp)) = stream.parameters() {
                    let (sps, pps) = parse_avc_config_record(vp.extra_data());
                    h264_state.set_params(sps, pps);
                    let dims = vp.pixel_dimensions();
                    video_dims = Some((dims.0, dims.1));
                    info!(
                        camera = %self.cam.nickname,
                        width = dims.0,
                        height = dims.1,
                        "RTSP H.264 track discovered"
                    );
                }
            } else if stream.media() == "audio" && audio_idx.is_none() {
                audio_idx = Some(i);
                debug!(
                    camera = %self.cam.nickname,
                    encoding = stream.encoding_name(),
                    clock_rate = stream.clock_rate_hz(),
                    "RTSP audio track discovered"
                );
            }
        }

        let v_idx = video_idx.ok_or_else(|| anyhow!("No H.264 video track found in RTSP stream"))?;
        session
            .setup(
                v_idx,
                SetupOptions::default().transport(retina::client::Transport::Tcp(Default::default())),
            )
            .await
            .context("RTSP video SETUP failed")?;

        if let Some(a_idx) = audio_idx {
            if let Err(e) = session
                .setup(
                    a_idx,
                    SetupOptions::default()
                        .transport(retina::client::Transport::Tcp(Default::default())),
                )
                .await
            {
                warn!(camera = %self.cam.nickname, "RTSP audio SETUP failed (continuing video-only): {e}");
                audio_idx = None;
            }
        }

        let session = session
            .play(PlayOptions::default())
            .await
            .context("RTSP PLAY failed")?;
        let mut demuxed: Demuxed = session.demuxed().context("Failed to start RTSP demuxer")?;

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!(camera = %self.cam.nickname, "Stopping RTSP ingest");
                        break;
                    }
                }
                item = demuxed.next() => {
                    match item {
                        Some(Ok(CodecItem::VideoFrame(vf))) => {
                            let annex_b = avcc_to_annex_b(vf.data());
                            let (normalized, is_keyframe) = h264_state.process_annex_b(&annex_b);
                            let _ = tx.send(MediaPacket::Video(VideoFrame {
                                data: normalized,
                                is_keyframe: is_keyframe || vf.is_random_access_point(),
                                duration: Duration::from_millis(50),
                                width: video_dims.map(|d| d.0),
                                height: video_dims.map(|d| d.1),
                            }));
                        }
                        Some(Ok(CodecItem::AudioFrame(af))) => {
                            if audio_idx.is_some() {
                                let _ = tx.send(MediaPacket::Audio(AudioFrame {
                                    codec: AudioCodec::Aac,
                                    sample_rate: 16000,
                                    data: Bytes::copy_from_slice(af.data()),
                                    duration_ms: 20,
                                }));
                            }
                        }
                        Some(Ok(_)) => {}
                        Some(Err(e)) => {
                            return Err(anyhow!("RTSP stream error: {e}"));
                        }
                        None => {
                            return Err(anyhow!("RTSP stream ended unexpectedly"));
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

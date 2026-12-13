use crate::ingest::MediaPacket;
use crate::media::audio::AudioCodec;
use crate::stream::hub::CameraSlot;
use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_PCMU};
use webrtc::api::APIBuilder;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

/// Handle a browser WHEP (`POST /api/whep/:camera_id`) SDP offer and return the SDP answer.
/// Spawns a background task pumping H.264 video + PCMU audio samples into the WebRTC peer connection.
pub async fn handle_whep_offer(
    slot: Arc<CameraSlot>,
    offer_sdp: String,
    enable_audio: bool,
) -> Result<String> {
    let mut media_engine = MediaEngine::default();
    media_engine.register_default_codecs()?;
    let api = APIBuilder::new().with_media_engine(media_engine).build();

    let pc = Arc::new(
        api.new_peer_connection(RTCConfiguration {
            ice_servers: vec![RTCIceServer {
                urls: vec!["stun:stun.l.google.com:19302".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .context("Failed to create WebRTC PeerConnection")?,
    );

    let video_track = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_H264.to_owned(),
            ..Default::default()
        },
        "video".to_owned(),
        format!("wyzewatcher-{}", slot.info.id),
    ));

    pc.add_track(Arc::clone(&video_track) as Arc<dyn TrackLocal + Send + Sync>)
        .await
        .context("Failed to attach H.264 video track")?;

    let audio_track = if enable_audio {
        let track = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_PCMU.to_owned(),
                ..Default::default()
            },
            "audio".to_owned(),
            format!("wyzewatcher-{}", slot.info.id),
        ));
        pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .context("Failed to attach PCMU audio track")?;
        Some(track)
    } else {
        None
    };

    let offer = RTCSessionDescription::offer(offer_sdp).context("Invalid WebRTC SDP offer")?;
    pc.set_remote_description(offer).await?;

    let answer = pc.create_answer(None).await?;
    let mut gather_complete = pc.gathering_complete_promise().await;
    pc.set_local_description(answer).await?;

    // Wait briefly for ICE candidates so the returned SDP is self-contained (non-trickle WHEP)
    let _ = tokio::time::timeout(Duration::from_secs(3), gather_complete.recv()).await;

    let local_desc = pc
        .local_description()
        .await
        .context("Missing local SDP description after ICE gathering")?;
    let answer_sdp = local_desc.sdp;

    let cam_name = slot.info.nickname.clone();
    let pc_for_state = Arc::clone(&pc);
    let (close_tx, mut close_rx) = tokio::sync::watch::channel(false);

    pc_for_state.on_peer_connection_state_change(Box::new(move |s: RTCPeerConnectionState| {
        debug!(camera = %cam_name, state = %s, "WebRTC viewer peer state changed");
        if matches!(
            s,
            RTCPeerConnectionState::Failed
                | RTCPeerConnectionState::Disconnected
                | RTCPeerConnectionState::Closed
        ) {
            let _ = close_tx.send(true);
        }
        Box::pin(async {})
    }));

    let mut sub = slot.subscribe().await;
    let cam_label = slot.info.nickname.clone();
    tokio::spawn(async move {
        info!(camera = %cam_label, "WebRTC viewer connected");
        let mut saw_keyframe = false;

        loop {
            tokio::select! {
                _ = close_rx.changed() => {
                    if *close_rx.borrow() {
                        break;
                    }
                }
                pkt = sub.rx.recv() => {
                    match pkt {
                        Ok(MediaPacket::Video(vf)) => {
                            if !saw_keyframe && !vf.is_keyframe {
                                continue;
                            }
                            saw_keyframe = true;
                            let sample = Sample {
                                data: vf.data,
                                duration: vf.duration,
                                ..Default::default()
                            };
                            if let Err(e) = video_track.write_sample(&sample).await {
                                warn!(camera = %cam_label, "WebRTC video write error: {e}");
                                break;
                            }
                        }
                        Ok(MediaPacket::Audio(af)) => {
                            if let Some(ref at) = audio_track {
                                if af.codec == AudioCodec::Pcmu {
                                    let sample = Sample {
                                        data: af.data,
                                        duration: Duration::from_millis(af.duration_ms as u64),
                                        ..Default::default()
                                    };
                                    let _ = at.write_sample(&sample).await;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            debug!(camera = %cam_label, skipped = n, "WebRTC viewer lagged");
                            saw_keyframe = false;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }

        let _ = pc.close().await;
        info!(camera = %cam_label, "WebRTC viewer disconnected");
    });

    Ok(answer_sdp)
}

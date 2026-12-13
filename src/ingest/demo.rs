use crate::ingest::{CameraIngest, MediaPacket, VideoFrame};
use crate::wyze::devices::{CameraInfo, CameraModel, IngestProtocol};
use anyhow::Result;
use async_trait::async_trait;
use bytes::Bytes;
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tracing::info;

/// Minimal valid H.264 Baseline 16x16 SPS + PPS + IDR Annex-B frame for `--demo` mode
/// and automated pipeline verification without live cameras.
const DEMO_H264_IDR: &[u8] = &[
    // SPS (NAL type 7)
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x0A, 0xD9, 0x0F, 0x89, 0xF9, 0x61, 0x00, 0x00,
    0x03, 0x00, 0x01, 0x00, 0x00, 0x03, 0x00, 0x1E, 0x0F, 0x14, 0x2A, 0xA0,
    // PPS (NAL type 8)
    0x00, 0x00, 0x00, 0x01, 0x68, 0xCB, 0x8C, 0xB2,
    // IDR Slice (NAL type 5)
    0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00, 0x33, 0xFF,
];

pub struct DemoIngest {
    cam: CameraInfo,
}

impl DemoIngest {
    pub fn new(cam: CameraInfo) -> Self {
        Self { cam }
    }
}

#[async_trait]
impl CameraIngest for DemoIngest {
    fn protocol(&self) -> IngestProtocol {
        IngestProtocol::Demo
    }

    async fn run(
        &self,
        tx: broadcast::Sender<MediaPacket>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<()> {
        let (w, h) = match self.cam.model {
            CameraModel::CamV4 => (2560, 1440),
            _ => (1920, 1080),
        };
        info!(
            camera = %self.cam.nickname,
            width = w,
            height = h,
            "Starting synthetic demo H.264 ingest (15 FPS)"
        );

        let mut ticker = tokio::time::interval(Duration::from_millis(66));
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let _ = tx.send(MediaPacket::Video(VideoFrame {
                        data: Bytes::from_static(DEMO_H264_IDR),
                        is_keyframe: true,
                        duration: Duration::from_millis(66),
                        width: Some(w),
                        height: Some(h),
                    }));
                }
            }
        }
        Ok(())
    }
}

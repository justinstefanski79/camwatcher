pub mod demo;
pub mod kvs;
pub mod rtsp;
pub mod tutk;

use crate::media::audio::AudioFrame;
use crate::wyze::auth::WyzeTokens;
use crate::wyze::devices::{CameraInfo, IngestProtocol};
use anyhow::Result;
use async_trait::async_trait;
use bytes::Bytes;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::sync::watch;

#[derive(Debug, Clone)]
pub struct VideoFrame {
    /// Annex-B H.264 access unit (with SPS/PPS prepended on IDR keyframes)
    pub data: Bytes,
    pub is_keyframe: bool,
    pub duration: Duration,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone)]
pub enum MediaPacket {
    Video(VideoFrame),
    Audio(AudioFrame),
}

#[async_trait]
pub trait CameraIngest: Send + Sync {
    #[allow(dead_code)]
    fn protocol(&self) -> IngestProtocol;

    /// Connect to the camera and publish `MediaPacket`s until `shutdown` becomes `true` or an error occurs.
    async fn run(
        &self,
        tx: broadcast::Sender<MediaPacket>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<()>;
}

pub fn build_ingest(cam: &CameraInfo, tokens: Option<WyzeTokens>) -> Box<dyn CameraIngest> {
    match cam.protocol {
        IngestProtocol::Rtsp => Box::new(rtsp::RtspIngest::new(cam.clone())),
        IngestProtocol::Tutk => Box::new(tutk::TutkIngest::new(cam.clone(), tokens)),
        IngestProtocol::Kvs => Box::new(kvs::KvsIngest::new(cam.clone(), tokens)),
        IngestProtocol::Demo => Box::new(demo::DemoIngest::new(cam.clone())),
    }
}

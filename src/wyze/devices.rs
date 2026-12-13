use crate::config::{AppConfig, ProtocolPreference, StreamQuality};
use crate::wyze::auth::{WyzeAuthClient, WyzeTokens};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;

const OBJECT_LIST_URL: &str = "https://api.wyzecam.com/app/v2/home_page/get_object_list";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraModel {
    /// Wyze Cam v3 (`WYZE_CAKP2JFUS`)
    CamV3,
    /// Wyze Cam v4 (`HL_CAM4`)
    CamV4,
    /// Other Wyze camera model
    Other(String),
}

impl CameraModel {
    pub fn from_product_model(model: &str) -> Self {
        match model {
            "WYZE_CAKP2JFUS" => Self::CamV3,
            "HL_CAM4" => Self::CamV4,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            Self::CamV3 => "Wyze Cam v3".to_string(),
            Self::CamV4 => "Wyze Cam v4".to_string(),
            Self::Other(m) => format!("Wyze ({m})"),
        }
    }

    pub fn supports_dtls(&self) -> bool {
        matches!(self, Self::CamV4)
    }

    pub fn supports_kvs_fallback(&self) -> bool {
        matches!(self, Self::CamV4)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IngestProtocol {
    Rtsp,
    Tutk,
    Kvs,
    Demo,
}

impl IngestProtocol {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Rtsp => "RTSP",
            Self::Tutk => "TUTK",
            Self::Kvs => "KVS",
            Self::Demo => "DEMO",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraInfo {
    /// URL-safe slug identifier (derived from nickname or MAC)
    pub id: String,
    pub nickname: String,
    pub mac: String,
    pub product_model: String,
    pub model: CameraModel,
    pub firmware_ver: String,
    pub ip: Option<String>,
    pub p2p_id: Option<String>,
    pub p2p_type: Option<i32>,
    pub enr: Option<String>,
    pub is_online: bool,
    pub protocol: IngestProtocol,
    pub rtsp_url: Option<String>,
    pub quality: StreamQuality,
}

#[derive(Debug, Deserialize)]
struct ObjectListResponse {
    code: String,
    msg: Option<String>,
    data: Option<ObjectListData>,
}

#[derive(Debug, Deserialize)]
struct ObjectListData {
    #[serde(default)]
    device_list: Vec<RawDevice>,
}

#[derive(Debug, Deserialize)]
struct RawDevice {
    mac: String,
    nickname: String,
    product_model: String,
    product_type: String,
    #[serde(default)]
    firmware_ver: String,
    #[serde(default)]
    enr: Option<String>,
    #[serde(default)]
    conn_state: i32,
    #[serde(default)]
    device_params: RawDeviceParams,
}

#[derive(Debug, Default, Deserialize)]
struct RawDeviceParams {
    #[serde(default)]
    ip: Option<String>,
    #[serde(default)]
    p2p_id: Option<String>,
    #[serde(default)]
    p2p_type: Option<i32>,
}

pub fn slugify(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    slug.trim_end_matches('-').to_string()
}

pub async fn fetch_cameras(
    auth: &WyzeAuthClient,
    tokens: &WyzeTokens,
    cfg: &AppConfig,
) -> Result<Vec<CameraInfo>> {
    let ts = Utc::now().timestamp_millis();
    let body = json!({
        "access_token": tokens.access_token,
        "app_name": "com.hualai",
        "app_ver": "com.hualai___2.50.0.437",
        "app_version": "2.50.0.437",
        "phone_id": "wyzewatcher-linux",
        "phone_system_type": "1",
        "sc": "a626948714654991afd3c0dbd7cdb901",
        "sv": "41267de22d1847c8b99bfba2658f88d7",
        "ts": ts,
    });

    let raw_text = auth
        .http()
        .post(OBJECT_LIST_URL)
        .json(&body)
        .send()
        .await
        .context("Failed to fetch Wyze device list")?
        .text()
        .await
        .context("Failed to read Wyze device list response")?;

    parse_cameras_from_json(&raw_text, cfg)
}

pub fn parse_cameras_from_json(raw_json: &str, cfg: &AppConfig) -> Result<Vec<CameraInfo>> {
    let resp: ObjectListResponse =
        serde_json::from_str(raw_json).context("Failed to parse Wyze get_object_list JSON")?;

    if resp.code != "1" {
        return Err(anyhow!(
            "Wyze get_object_list returned error code {}: {}",
            resp.code,
            resp.msg.unwrap_or_default()
        ));
    }

    let devices = resp.data.map(|d| d.device_list).unwrap_or_default();
    let mut cameras = Vec::new();

    for dev in devices {
        if !dev.product_type.eq_ignore_ascii_case("Camera") {
            continue;
        }

        let ov = cfg.find_camera_override(&dev.nickname, &dev.mac);
        if let Some(o) = ov {
            if !o.enabled {
                continue;
            }
        }

        let model = CameraModel::from_product_model(&dev.product_model);
        let rtsp_url = ov.and_then(|o| o.rtsp_url.clone());
        let quality = ov
            .and_then(|o| o.quality)
            .unwrap_or(cfg.streaming.quality);

        let protocol = match ov.map(|o| o.protocol).unwrap_or(ProtocolPreference::Auto) {
            ProtocolPreference::Rtsp => IngestProtocol::Rtsp,
            ProtocolPreference::Tutk => IngestProtocol::Tutk,
            ProtocolPreference::Kvs => IngestProtocol::Kvs,
            ProtocolPreference::Auto => {
                if rtsp_url.is_some() {
                    IngestProtocol::Rtsp
                } else {
                    IngestProtocol::Tutk
                }
            }
        };

        let mut id = slugify(&dev.nickname);
        if id.is_empty() {
            id = dev.mac.to_ascii_lowercase();
        }

        cameras.push(CameraInfo {
            id,
            nickname: dev.nickname,
            mac: dev.mac,
            product_model: dev.product_model,
            model,
            firmware_ver: dev.firmware_ver,
            ip: dev.device_params.ip,
            p2p_id: dev.device_params.p2p_id,
            p2p_type: dev.device_params.p2p_type,
            enr: dev.enr,
            is_online: dev.conn_state == 1,
            protocol,
            rtsp_url,
            quality,
        });
    }

    Ok(cameras)
}

/// Build cameras directly from `[[cameras]]` RTSP entries when running without Wyze cloud credentials.
pub fn cameras_from_static_rtsp(cfg: &AppConfig) -> Vec<CameraInfo> {
    cfg.cameras
        .iter()
        .filter(|c| c.enabled && c.rtsp_url.is_some())
        .enumerate()
        .map(|(idx, c)| CameraInfo {
            id: slugify(&c.name),
            nickname: c.name.clone(),
            mac: format!("STATIC{:06X}", idx + 1),
            product_model: "HL_CAM4".to_string(),
            model: CameraModel::CamV4,
            firmware_ver: "native-rtsp".to_string(),
            ip: None,
            p2p_id: None,
            p2p_type: None,
            enr: None,
            is_online: true,
            protocol: IngestProtocol::Rtsp,
            rtsp_url: c.rtsp_url.clone(),
            quality: c.quality.unwrap_or(cfg.streaming.quality),
        })
        .collect()
}

/// Build synthetic v3 & v4 cameras for `--demo` mode (verifying UI & WebRTC without live hardware).
pub fn demo_cameras() -> Vec<CameraInfo> {
    vec![
        CameraInfo {
            id: "front-porch-v4".to_string(),
            nickname: "Front Porch (Demo v4)".to_string(),
            mac: "D03F27000001".to_string(),
            product_model: "HL_CAM4".to_string(),
            model: CameraModel::CamV4,
            firmware_ver: "4.52.17.13".to_string(),
            ip: Some("192.168.1.50".to_string()),
            p2p_id: Some("DEMO_V4_P2P".to_string()),
            p2p_type: Some(2),
            enr: None,
            is_online: true,
            protocol: IngestProtocol::Demo,
            rtsp_url: None,
            quality: StreamQuality::Hd,
        },
        CameraInfo {
            id: "backyard-v3".to_string(),
            nickname: "Backyard (Demo v3)".to_string(),
            mac: "2CAA8E000002".to_string(),
            product_model: "WYZE_CAKP2JFUS".to_string(),
            model: CameraModel::CamV3,
            firmware_ver: "4.36.11.8391".to_string(),
            ip: Some("192.168.1.51".to_string()),
            p2p_id: Some("DEMO_V3_P2P".to_string()),
            p2p_type: Some(2),
            enr: None,
            is_online: true,
            protocol: IngestProtocol::Demo,
            rtsp_url: None,
            quality: StreamQuality::Hd,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CameraOverride;

    #[test]
    fn classifies_v3_and_v4_cameras_from_wyze_json() {
        let fixture = r#"{
            "code": "1",
            "msg": "",
            "data": {
                "device_list": [
                    {
                        "mac": "2CAA8E112233",
                        "nickname": "Backyard",
                        "product_model": "WYZE_CAKP2JFUS",
                        "product_type": "Camera",
                        "firmware_ver": "4.36.11.8391",
                        "enr": "abcdef1234567890",
                        "conn_state": 1,
                        "device_params": {
                            "ip": "192.168.1.40",
                            "p2p_id": "P2P_V3_ID",
                            "p2p_type": 2
                        }
                    },
                    {
                        "mac": "D03F27445566",
                        "nickname": "Front Porch",
                        "product_model": "HL_CAM4",
                        "product_type": "Camera",
                        "firmware_ver": "4.52.17.13",
                        "enr": "1234567890abcdef",
                        "conn_state": 1,
                        "device_params": {
                            "ip": "192.168.1.41",
                            "p2p_id": "P2P_V4_ID",
                            "p2p_type": 2
                        }
                    },
                    {
                        "mac": "AABBCC778899",
                        "nickname": "Living Room Plug",
                        "product_model": "WLPP1",
                        "product_type": "Plug",
                        "conn_state": 1,
                        "device_params": {}
                    }
                ]
            }
        }"#;

        let mut cfg = AppConfig::default();
        cfg.cameras.push(CameraOverride {
            name: "Front Porch".to_string(),
            rtsp_url: Some("rtsp://user:pass@192.168.1.41/live".to_string()),
            enabled: true,
            quality: Some(StreamQuality::Hd),
            protocol: ProtocolPreference::Auto,
        });

        let cams = parse_cameras_from_json(fixture, &cfg).unwrap();
        assert_eq!(cams.len(), 2);

        let v3 = &cams[0];
        assert_eq!(v3.id, "backyard");
        assert_eq!(v3.model, CameraModel::CamV3);
        assert_eq!(v3.protocol, IngestProtocol::Tutk);
        assert!(v3.is_online);

        let v4 = &cams[1];
        assert_eq!(v4.id, "front-porch");
        assert_eq!(v4.model, CameraModel::CamV4);
        assert_eq!(v4.protocol, IngestProtocol::Rtsp);
        assert!(v4.model.supports_dtls());
        assert!(v4.model.supports_kvs_fallback());
    }
}

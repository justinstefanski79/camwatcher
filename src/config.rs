use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct AppConfig {
    #[serde(default)]
    pub wyze: WyzeConfig,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub streaming: StreamingConfig,
    #[serde(default)]
    pub cameras: Vec<CameraOverride>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct WyzeConfig {
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub api_id: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub totp_key: Option<String>,
    #[serde(default = "default_token_cache")]
    pub token_cache: PathBuf,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerConfig {
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default)]
    pub auth_username: Option<String>,
    #[serde(default)]
    pub auth_password: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: default_bind(),
            auth_username: None,
            auth_password: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamMode {
    #[default]
    OnDemand,
    AlwaysOn,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamQuality {
    #[default]
    Hd,
    Sd,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StreamingConfig {
    #[serde(default)]
    pub mode: StreamMode,
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_secs: u64,
    #[serde(default)]
    pub quality: StreamQuality,
    #[serde(default = "default_true")]
    pub enable_audio: bool,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            mode: StreamMode::OnDemand,
            idle_timeout_secs: default_idle_timeout(),
            quality: StreamQuality::Hd,
            enable_audio: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolPreference {
    #[default]
    Auto,
    Rtsp,
    Tutk,
    Kvs,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CameraOverride {
    /// Camera nickname or MAC address (case-insensitive match)
    pub name: String,
    /// Optional direct LAN RTSP URL (e.g., Wyze Cam v4 native RTSP)
    #[serde(default)]
    pub rtsp_url: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub quality: Option<StreamQuality>,
    #[serde(default)]
    pub protocol: ProtocolPreference,
}

fn default_token_cache() -> PathBuf {
    PathBuf::from(".wyzewatcher-tokens.json")
}

fn default_bind() -> String {
    "0.0.0.0:8080".to_string()
}

fn default_idle_timeout() -> u64 {
    30
}

fn default_true() -> bool {
    true
}

impl AppConfig {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let mut cfg = if let Some(p) = path {
            if p.exists() {
                let raw = std::fs::read_to_string(p)
                    .with_context(|| format!("Failed to read config file {}", p.display()))?;
                toml::from_str::<AppConfig>(&raw)
                    .with_context(|| format!("Failed to parse TOML in {}", p.display()))?
            } else {
                AppConfig::default()
            }
        } else {
            AppConfig::default()
        };

        cfg.apply_env_overrides();
        Ok(cfg)
    }

    pub fn apply_env_overrides(&mut self) {
        if let Ok(v) = std::env::var("WYZE_EMAIL") {
            self.wyze.email = v;
        }
        if let Ok(v) = std::env::var("WYZE_PASSWORD") {
            self.wyze.password = v;
        }
        if let Ok(v) = std::env::var("API_ID") {
            self.wyze.api_id = v;
        }
        if let Ok(v) = std::env::var("API_KEY") {
            self.wyze.api_key = v;
        }
        if let Ok(v) = std::env::var("TOTP_KEY") {
            if !v.is_empty() {
                self.wyze.totp_key = Some(v);
            }
        }
        if let Ok(v) = std::env::var("WYZEWATCHER_BIND") {
            self.server.bind = v;
        }
        if let Ok(v) = std::env::var("WB_USERNAME") {
            if !v.is_empty() {
                self.server.auth_username = Some(v);
            }
        }
        if let Ok(v) = std::env::var("WB_PASSWORD") {
            if !v.is_empty() {
                self.server.auth_password = Some(v);
            }
        }
    }

    pub fn find_camera_override(&self, nickname: &str, mac: &str) -> Option<&CameraOverride> {
        self.cameras.iter().find(|c| {
            c.name.eq_ignore_ascii_case(nickname) || c.name.eq_ignore_ascii_case(mac)
        })
    }

    pub fn has_wyze_credentials(&self) -> bool {
        !self.wyze.email.is_empty()
            && !self.wyze.password.is_empty()
            && !self.wyze.api_id.is_empty()
            && !self.wyze.api_key.is_empty()
    }

    pub fn has_token_cache(&self) -> bool {
        self.wyze.token_cache.exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_toml_config() {
        let raw = r#"
[wyze]
email = "alice@example.com"
password = "secret"
api_id = "id123"
api_key = "key456"
totp_key = "JBSWY3DPEHPK3PXP"

[server]
bind = "127.0.0.1:9090"
auth_username = "admin"
auth_password = "pw"

[streaming]
mode = "always_on"
idle_timeout_secs = 45
quality = "sd"
enable_audio = false

[[cameras]]
name = "Front Porch"
rtsp_url = "rtsp://user:pass@192.168.1.50/live"
quality = "hd"
"#;
        let cfg: AppConfig = toml::from_str(raw).unwrap();
        assert_eq!(cfg.wyze.email, "alice@example.com");
        assert_eq!(cfg.server.bind, "127.0.0.1:9090");
        assert_eq!(cfg.streaming.mode, StreamMode::AlwaysOn);
        assert_eq!(cfg.streaming.quality, StreamQuality::Sd);
        assert!(!cfg.streaming.enable_audio);
        assert_eq!(cfg.cameras.len(), 1);
        let ov = cfg.find_camera_override("front porch", "AABBCC").unwrap();
        assert_eq!(
            ov.rtsp_url.as_deref(),
            Some("rtsp://user:pass@192.168.1.50/live")
        );
    }
}

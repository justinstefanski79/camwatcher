use crate::config::WyzeConfig;
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use md5::{Digest, Md5};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;
use totp_rs::{Algorithm, Secret, TOTP};
use tracing::{debug, info, warn};

const WYZE_LOGIN_URL: &str = "https://auth-prod.api.wyze.com/api/user/login";
const WYZE_REFRESH_URL: &str = "https://api.wyzecam.com/app/user/refresh_token";
const APP_NAME: &str = "com.hualai";
const APP_VER: &str = "com.hualai___2.50.0.437";
const SC: &str = "9f275790cab94a72ad206c8876429f3c";
const SV: &str = "9d74946e652647e9b6c9d59326aef104";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WyzeTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub user_id: Option<String>,
    pub obtained_at: DateTime<Utc>,
}

/// Outcome of step 1 of Wyze login (before optional TOTP 2FA).
#[derive(Debug, Clone)]
pub enum LoginStepResult {
    Authenticated(WyzeTokens),
    MfaRequired {
        verification_id: String,
        password_hash: String,
    },
}

#[derive(Debug, Deserialize)]
struct LoginResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    user_id: Option<String>,
    mfa_options: Option<Vec<String>>,
    mfa_details: Option<MfaDetails>,
    #[serde(alias = "errorCode")]
    error_code: Option<serde_json::Value>,
    #[serde(alias = "message", alias = "msg")]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MfaDetails {
    totp_apps: Option<Vec<TotpApp>>,
}

#[derive(Debug, Deserialize)]
struct TotpApp {
    app_id: String,
}

#[derive(Debug, Deserialize)]
struct RefreshResponse {
    code: String,
    msg: Option<String>,
    data: Option<RefreshData>,
}

#[derive(Debug, Deserialize)]
struct RefreshData {
    access_token: String,
    refresh_token: String,
}

/// Wyze's login API expects triple-MD5 of the plaintext password.
pub fn hash_wyze_password(password: &str) -> String {
    let mut current = password.as_bytes().to_vec();
    for _ in 0..3 {
        let digest = Md5::digest(&current);
        current = hex::encode(digest).into_bytes();
    }
    String::from_utf8(current).expect("hex is valid utf-8")
}

/// Generate a 6-digit TOTP code from a Base32 secret.
pub fn generate_totp(secret_b32: &str) -> Result<String> {
    let clean = secret_b32.trim().replace(' ', "").to_uppercase();
    let secret = Secret::Encoded(clean)
        .to_bytes()
        .map_err(|e| anyhow!("Invalid Base32 TOTP secret: {e}"))?;
    let totp = TOTP::new_unchecked(Algorithm::SHA1, 6, 1, 30, secret);
    totp.generate_current()
        .map_err(|e| anyhow!("Failed to generate TOTP code: {e}"))
}

pub struct WyzeAuthClient {
    http: Client,
    cfg: WyzeConfig,
}

impl WyzeAuthClient {
    pub fn new(cfg: WyzeConfig) -> Result<Self> {
        let http = Client::builder()
            .user_agent("wyzewatcher/0.1.0")
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .context("Failed to create HTTP client")?;
        Ok(Self { http, cfg })
    }

    pub fn http(&self) -> &Client {
        &self.http
    }

    /// Load cached tokens if available, otherwise authenticate with Wyze.
    pub async fn get_valid_tokens(&self) -> Result<WyzeTokens> {
        if let Ok(cached) = load_tokens(&self.cfg.token_cache) {
            debug!("Loaded cached Wyze tokens from {}", self.cfg.token_cache.display());
            return Ok(cached);
        }
        let tokens = self.login().await?;
        if let Err(e) = save_tokens(&self.cfg.token_cache, &tokens) {
            warn!("Could not persist Wyze token cache: {e}");
        }
        Ok(tokens)
    }

    pub async fn login(&self) -> Result<WyzeTokens> {
        let email = self.cfg.email.clone();
        let password = self.cfg.password.clone();
        let totp_key = self.cfg.totp_key.clone();
        self.login_with_credentials(&email, &password, move || {
            let secret = totp_key.as_deref().ok_or_else(|| {
                anyhow!(
                    "Wyze account requires 2FA (TOTP). Run `wyzewatcher login` interactively or set `TOTP_KEY`."
                )
            })?;
            generate_totp(secret)
        })
        .await
    }

    /// Authenticate with explicit credentials (e.g. from interactive `wyzewatcher login`)
    /// and persist ONLY the resulting OAuth tokens (`0600`) to `token_cache`.
    pub async fn login_and_save<F>(
        &self,
        email: &str,
        password: &str,
        mfa_code_provider: F,
    ) -> Result<WyzeTokens>
    where
        F: FnOnce() -> Result<String>,
    {
        let tokens = self
            .login_with_credentials(email, password, mfa_code_provider)
            .await?;
        save_tokens(&self.cfg.token_cache, &tokens).with_context(|| {
            format!(
                "Failed to save Wyze token cache to {}",
                self.cfg.token_cache.display()
            )
        })?;
        Ok(tokens)
    }

    pub fn save_tokens_to_cache(&self, tokens: &WyzeTokens) -> Result<()> {
        save_tokens(&self.cfg.token_cache, tokens).with_context(|| {
            format!(
                "Failed to save Wyze token cache to {}",
                self.cfg.token_cache.display()
            )
        })
    }

    pub fn clear_token_cache(&self) -> Result<()> {
        if self.cfg.token_cache.exists() {
            std::fs::remove_file(&self.cfg.token_cache)?;
        }
        Ok(())
    }

    /// Step 1 of login: submit email + password. Returns either tokens or an MFA challenge.
    pub async fn begin_login(&self, email: &str, password: &str) -> Result<LoginStepResult> {
        if email.is_empty() || password.is_empty() {
            return Err(anyhow!("Wyze email and password are required"));
        }
        if self.cfg.api_id.is_empty() || self.cfg.api_key.is_empty() {
            return Err(anyhow!(
                "API_ID and API_KEY from https://developer-api-console.wyze.com/ are required"
            ));
        }

        info!("Authenticating with Wyze Developer API as {email}");
        let password_hash = hash_wyze_password(password);

        let http_resp = self
            .http
            .post(WYZE_LOGIN_URL)
            .header("keyid", &self.cfg.api_id)
            .header("apikey", &self.cfg.api_key)
            .json(&json!({
                "email": email,
                "password": password_hash,
            }))
            .send()
            .await
            .context("Failed to contact Wyze login API")?;

        let resp = parse_login_http_response(http_resp).await?;

        if let (Some(access), Some(refresh)) = (resp.access_token, resp.refresh_token) {
            return Ok(LoginStepResult::Authenticated(WyzeTokens {
                access_token: access,
                refresh_token: refresh,
                user_id: resp.user_id,
                obtained_at: Utc::now(),
            }));
        }

        if let Some(opts) = resp.mfa_options {
            if opts.iter().any(|o| o == "TotpVerificationCode") {
                let verification_id = resp
                    .mfa_details
                    .and_then(|d| d.totp_apps)
                    .and_then(|apps| apps.into_iter().next())
                    .map(|a| a.app_id)
                    .ok_or_else(|| anyhow!("Wyze 2FA response missing TOTP app_id"))?;
                return Ok(LoginStepResult::MfaRequired {
                    verification_id,
                    password_hash,
                });
            }
            return Err(anyhow!(
                "Wyze account requires unsupported 2FA method: {:?}. Enable Authenticator App (TOTP).",
                opts
            ));
        }

        Err(anyhow!(
            "Wyze login failed (code={:?}): {}",
            resp.error_code,
            resp.description.unwrap_or_else(|| "unknown error".into())
        ))
    }

    /// Step 2 of login (when 2FA TOTP is enabled): submit the 6-digit code.
    pub async fn complete_totp_login(
        &self,
        email: &str,
        password_hash: &str,
        verification_id: &str,
        code: &str,
    ) -> Result<WyzeTokens> {
        info!("Submitting TOTP 2FA verification code");
        let http_resp = self
            .http
            .post(WYZE_LOGIN_URL)
            .header("keyid", &self.cfg.api_id)
            .header("apikey", &self.cfg.api_key)
            .json(&json!({
                "email": email,
                "password": password_hash,
                "mfa_type": "TotpVerificationCode",
                "verification_id": verification_id,
                "verification_code": code.trim(),
            }))
            .send()
            .await
            .context("Failed to submit Wyze 2FA login")?;

        let mfa_resp = parse_login_http_response(http_resp).await?;

        if let (Some(access), Some(refresh)) = (mfa_resp.access_token, mfa_resp.refresh_token) {
            return Ok(WyzeTokens {
                access_token: access,
                refresh_token: refresh,
                user_id: mfa_resp.user_id,
                obtained_at: Utc::now(),
            });
        }

        Err(anyhow!(
            "Wyze 2FA login failed (code={:?}): {}",
            mfa_resp.error_code,
            mfa_resp.description.unwrap_or_default()
        ))
    }

    async fn login_with_credentials<F>(
        &self,
        email: &str,
        password: &str,
        mfa_code_provider: F,
    ) -> Result<WyzeTokens>
    where
        F: FnOnce() -> Result<String>,
    {
        match self.begin_login(email, password).await? {
            LoginStepResult::Authenticated(tokens) => Ok(tokens),
            LoginStepResult::MfaRequired {
                verification_id,
                password_hash,
            } => {
                let code = mfa_code_provider()?;
                self.complete_totp_login(email, &password_hash, &verification_id, &code)
                    .await
            }
        }
    }

    pub async fn refresh_tokens(&self, current: &WyzeTokens) -> Result<WyzeTokens> {
        let ts = Utc::now().timestamp_millis();
        let resp: RefreshResponse = self
            .http
            .post(WYZE_REFRESH_URL)
            .json(&json!({
                "app_ver": APP_VER,
                "app_name": APP_NAME,
                "phone_id": "wyzewatcher-linux",
                "refresh_token": current.refresh_token,
                "sc": SC,
                "sv": SV,
                "ts": ts,
            }))
            .send()
            .await
            .context("Failed to refresh Wyze token")?
            .json()
            .await
            .context("Failed to parse Wyze refresh response")?;

        if resp.code == "1" {
            if let Some(data) = resp.data {
                let updated = WyzeTokens {
                    access_token: data.access_token,
                    refresh_token: data.refresh_token,
                    user_id: current.user_id.clone(),
                    obtained_at: Utc::now(),
                };
                let _ = save_tokens(&self.cfg.token_cache, &updated);
                return Ok(updated);
            }
        }
        Err(anyhow!(
            "Wyze token refresh failed (code={}): {}",
            resp.code,
            resp.msg.unwrap_or_default()
        ))
    }
}

async fn parse_login_http_response(http_resp: reqwest::Response) -> Result<LoginResponse> {
    let status = http_resp.status();
    let reset_by = http_resp
        .headers()
        .get("x-ratelimit-reset-by")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = http_resp
        .text()
        .await
        .context("Failed to read Wyze login response body")?;

    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_hint = reset_by
            .map(|r| format!(" Try again after {r}."))
            .unwrap_or_else(|| " Please wait a few minutes and try again.".to_string());
        return Err(anyhow!(
            "Wyze rate-limited login attempts (HTTP 429).{retry_hint}"
        ));
    }

    if body.trim().is_empty() {
        return Err(anyhow!(
            "Wyze login API returned HTTP {status} with an empty response body"
        ));
    }

    match serde_json::from_str::<LoginResponse>(&body) {
        Ok(parsed) => {
            if !status.is_success() && parsed.access_token.is_none() && parsed.mfa_options.is_none()
            {
                return Err(anyhow!(
                    "Wyze login rejected (HTTP {status}, code={:?}): {}",
                    parsed.error_code,
                    parsed
                        .description
                        .unwrap_or_else(|| body.chars().take(200).collect())
                ));
            }
            Ok(parsed)
        }
        Err(e) => Err(anyhow!(
            "Wyze login API returned HTTP {status} with unexpected body ({e}): {}",
            body.chars().take(200).collect::<String>()
        )),
    }
}

fn load_tokens(path: &Path) -> Result<WyzeTokens> {
    let raw = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw)?)
}

fn save_tokens(path: &Path, tokens: &WyzeTokens) -> Result<()> {
    let raw = serde_json::to_string_pretty(tokens)?;
    std::fs::write(path, raw)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triple_md5_matches_known_vector() {
        // md5("test") -> 098f6bcd4621d373cade4e832627b4f6
        // md5("098f6bcd4621d373cade4e832627b4f6") -> fb469d7ef430b0baf0cab6c436e70375
        // md5("fb469d7ef430b0baf0cab6c436e70375") -> 25ab3b38f7afc116f18fa9821e44d561
        assert_eq!(
            hash_wyze_password("test"),
            "25ab3b38f7afc116f18fa9821e44d561"
        );
    }

    #[test]
    fn generates_six_digit_totp() {
        let code = generate_totp("JBSWY3DPEHPK3PXP").unwrap();
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
    }
}

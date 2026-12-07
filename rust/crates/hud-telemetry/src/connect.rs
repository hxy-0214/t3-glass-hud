//! Native T3 Connect client:
//! - Windows DPAPI (`CryptProtectData`/`CryptUnprotectData`) with exact `t3-glass-hud:{origin}:{env}` entropy
//! - Pure-Rust ES256 DPoP JWT signing (`p256` PKCS#8 DER, byte-compatible with existing `t3-connect.json`)
//! - Persistent `WinHTTP` HTTPS/2 keep-alive connection + WebSocket `orchestration.subscribeThread` push
//! - Exact projection extraction matching `t3_connect.py`

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use base64::Engine;
use hud_core::source::SourcePolicy;
use hud_core::state::ActivityState;
use hud_core::stream::{compute_rate_stats, RateSample, RateStats};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts, WinHttpWebSocketClose, WinHttpWebSocketCompleteUpgrade,
    WinHttpWebSocketReceive, WinHttpWebSocketSend, WINHTTP_ACCESS_TYPE_NO_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
    WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, WINHTTP_PROTOCOL_FLAG_HTTP2,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WINHTTP_WEB_SOCKET_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

use crate::caption::{
    caption_thread_ids, effort_for_model, model_base, model_display_name, parse_iso_timestamp_ms,
};

const READ_SCOPE: &str = "orchestration:read";
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const TOKEN_EXCHANGE_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectFile {
    pub origin: String,
    pub environment_id: String,
    pub source: String,
    pub authorization: String,
}

impl ConnectFile {
    pub fn policy(&self) -> SourcePolicy {
        match self.source.as_str() {
            "local" => SourcePolicy::Local,
            "remote" => SourcePolicy::Remote,
            _ => SourcePolicy::Auto,
        }
    }

    pub fn entropy(&self) -> Vec<u8> {
        format!("t3-glass-hud:{}:{}", self.origin, self.environment_id).into_bytes()
    }
}

pub fn read_connect_source(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let file: ConnectFile = serde_json::from_str(&raw).ok()?;
    Some(file.source)
}

pub fn set_connect_source(path: &Path, source: &str) -> Result<(), String> {
    if !matches!(source, "auto" | "local" | "remote") {
        return Err(format!("invalid source policy: {source}"));
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("read t3-connect.json failed: {e}"))?;
    let mut file: ConnectFile =
        serde_json::from_str(&raw).map_err(|e| format!("parse t3-connect.json failed: {e}"))?;
    file.source = source.to_owned();
    let out = serde_json::to_string(&file).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, out).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Deserialize)]
struct SealedPayload {
    token: String,
    #[serde(default)]
    private_key: Option<String>,
    #[serde(default)]
    expires_at: f64,
}

pub fn dpapi_unprotect(cipher: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let mut ent_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &mut in_blob,
            None,
            Some(&mut ent_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("DPAPI CryptUnprotectData failed: {e}"))?;
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData as *mut _)));
        Ok(slice)
    }
}

pub fn dpapi_protect(plain: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut ent_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &mut in_blob,
            PCWSTR::null(),
            Some(&mut ent_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("DPAPI CryptProtectData failed: {e}"))?;
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData as *mut _)));
        Ok(slice)
    }
}

#[derive(Debug, Clone)]
pub struct RemoteReading {
    pub thread_id: String,
    pub environment_id: String,
    pub provider: Option<String>,
    pub model_display: Option<String>,
    pub model_id: Option<String>,
    pub model_is_selection: bool,
    pub effort: Option<String>,
    pub is_generating: bool,
    pub activity_state: ActivityState,
    pub used_tokens: Option<u64>,
    pub max_tokens: Option<u64>,
    pub used_pct_x10: Option<u32>,
    pub cached_pct_x10: Option<u32>,
    pub stats: RateStats,
    pub speed_mode: String,
    pub total_output_tokens: Option<u64>,
    pub stream_item: Option<(String, String, u64, Option<u64>)>,
    pub run_id: Option<String>,
}

/// Persistent WinHTTP HTTPS/2 + WebSocket client for T3 Connect.
pub struct ConnectClient {
    pub file: ConnectFile,
    config_path: PathBuf,
    host: String,
    port: u16,
    token: String,
    key: Option<SigningKey>,
    private_key_b64: Option<String>,
    expires_at: f64,
    session: *mut std::ffi::c_void,
    connection: *mut std::ffi::c_void,
    verified_until: Option<Instant>,
    catalog_until: Option<Instant>,
    pub catalog_loaded: bool,
    threads: Vec<(String, String, String)>,
}

unsafe impl Send for ConnectClient {}

impl ConnectClient {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let file: ConnectFile = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let cipher = B64_STD
            .decode(file.authorization.trim())
            .map_err(|e| format!("invalid base64 authorization: {e}"))?;
        let plain = dpapi_unprotect(&cipher, &file.entropy())?;
        let payload: SealedPayload =
            serde_json::from_slice(&plain).map_err(|e| format!("invalid sealed payload: {e}"))?;
        let private_key_b64 = payload.private_key.clone();
        let key = match payload.private_key {
            Some(ref b64) => {
                let der = B64_STD
                    .decode(b64.trim())
                    .map_err(|e| format!("invalid private_key base64: {e}"))?;
                Some(
                    SigningKey::from_pkcs8_der(&der)
                        .map_err(|e| format!("invalid PKCS8 P-256 key: {e}"))?,
                )
            }
            None => None,
        };
        let (host, port) = parse_https_origin(&file.origin)?;
        let ua = to_wide("T3GlassHUD/1.11.1");
        let session = unsafe {
            WinHttpOpen(
                PCWSTR(ua.as_ptr()),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if session.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        unsafe {
            let _ = WinHttpSetTimeouts(session, 3000, 3000, 4000, 5000);
            let proto = WINHTTP_PROTOCOL_FLAG_HTTP2;
            let _ = WinHttpSetOption(
                Some(session),
                WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
                Some(std::slice::from_raw_parts(
                    (&proto as *const u32) as *const u8,
                    std::mem::size_of::<u32>(),
                )),
            );
        }
        let wide_host = to_wide(&host);
        let connection = unsafe { WinHttpConnect(session, PCWSTR(wide_host.as_ptr()), port, 0) };
        if connection.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(session);
            }
            return Err("WinHttpConnect failed".into());
        }
        Ok(Self {
            file,
            config_path: path.to_path_buf(),
            host,
            port,
            token: payload.token,
            key,
            private_key_b64,
            expires_at: payload.expires_at,
            session,
            connection,
            verified_until: None,
            catalog_until: None,
            catalog_loaded: false,
            threads: Vec::new(),
        })
    }

    fn dpop_proof(&self, method: &str, path: &str, token: Option<&str>) -> Option<String> {
        let key = self.key.as_ref()?;
        let pub_pt = key.verifying_key().to_encoded_point(false);
        let x = B64_URL.encode(pub_pt.x()?);
        let y = B64_URL.encode(pub_pt.y()?);
        let header = json!({
            "typ": "dpop+jwt",
            "alg": "ES256",
            "jwk": { "kty": "EC", "crv": "P-256", "x": x, "y": y }
        });
        let iat = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path_no_q = path.split('?').next().unwrap_or(path);
        let mut claims = json!({
            "jti": Uuid::new_v4().to_string(),
            "iat": iat,
            "htm": method,
            "htu": format!("{}{}", self.file.origin, path_no_q),
        });
        if let Some(tok) = token {
            let digest = Sha256::digest(tok.as_bytes());
            claims["ath"] = Value::String(B64_URL.encode(digest));
        }
        let h_b64 = B64_URL.encode(serde_json::to_vec(&header).ok()?);
        let c_b64 = B64_URL.encode(serde_json::to_vec(&claims).ok()?);
        let msg = format!("{h_b64}.{c_b64}");
        let sig: Signature = key.sign(msg.as_bytes());
        let s_b64 = B64_URL.encode(sig.to_bytes());
        Some(format!("{msg}.{s_b64}"))
    }

    fn http_request_json(
        &self,
        method: &str,
        path: &str,
        extra_headers: &str,
        body_bytes: Option<&[u8]>,
    ) -> Result<Value, String> {
        let verb = to_wide(method);
        let wpath = to_wide(path);
        let req = unsafe {
            WinHttpOpenRequest(
                self.connection,
                PCWSTR(verb.as_ptr()),
                PCWSTR(wpath.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if req.is_null() {
            return Err("WinHttpOpenRequest failed".into());
        }
        let mut headers = String::from(
            "Accept: application/json\r\nx-t3-orchestration-protocol: 2\r\n",
        );
        headers.push_str(extra_headers);
        let headers_trimmed = headers.trim_end_matches("\r\n");
        let wheaders = to_wide(headers_trimmed);
        let (opt_ptr, opt_len) = match body_bytes {
            Some(b) if !b.is_empty() => (Some(b.as_ptr() as *const _), b.len() as u32),
            _ => (None, 0),
        };
        let result = (|| {
            unsafe {
                WinHttpSendRequest(
                    req,
                    Some(&wheaders[..wheaders.len() - 1]),
                    opt_ptr,
                    opt_len,
                    opt_len,
                    0,
                )
                .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;
                WinHttpReceiveResponse(req, ptr::null_mut())
                    .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;
            }
            let mut status: u32 = 0;
            let mut status_len = std::mem::size_of::<u32>() as u32;
            unsafe {
                WinHttpQueryHeaders(
                    req,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    PCWSTR::null(),
                    Some((&mut status as *mut u32) as *mut _),
                    &mut status_len,
                    ptr::null_mut(),
                )
                .map_err(|e| format!("WinHttpQueryHeaders failed: {e}"))?;
            }
            let mut body = Vec::with_capacity(4096);
            loop {
                let mut avail = 0u32;
                unsafe {
                    WinHttpQueryDataAvailable(req, &mut avail)
                        .map_err(|e| format!("WinHttpQueryDataAvailable failed: {e}"))?;
                }
                if avail == 0 {
                    break;
                }
                if body.len() + (avail as usize) > MAX_RESPONSE_BYTES {
                    return Err("remote projection exceeds size limit".into());
                }
                let start = body.len();
                body.resize(start + avail as usize, 0);
                let mut read = 0u32;
                unsafe {
                    WinHttpReadData(req, body[start..].as_mut_ptr() as *mut _, avail, &mut read)
                        .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
                }
                body.truncate(start + read as usize);
                if read == 0 {
                    break;
                }
            }
            if status != 200 {
                let mut rh_buf = [0u16; 1024];
                let mut rh_len = (rh_buf.len() * 2) as u32;
                let rh = unsafe {
                    if WinHttpQueryHeaders(
                        req,
                        22, // WINHTTP_QUERY_RAW_HEADERS_CRLF
                        PCWSTR::null(),
                        Some(rh_buf.as_mut_ptr() as *mut _),
                        &mut rh_len,
                        ptr::null_mut(),
                    )
                    .is_ok()
                    {
                        String::from_utf16_lossy(&rh_buf[..(rh_len as usize / 2)])
                            .replace("\r\n", " | ")
                    } else {
                        String::new()
                    }
                };
                let snippet = String::from_utf8_lossy(&body[..body.len().min(300)]);
                return Err(format!("HTTP {status} on {path}: body={snippet:?} hdrs={rh:?}"));
            }
            serde_json::from_slice::<Value>(&body).map_err(|e| format!("invalid JSON: {e}"))
        })();
        unsafe {
            let _ = WinHttpCloseHandle(req);
        }
        result
    }

    fn http_get_json(&self, path: &str, authorized: bool) -> Result<Value, String> {
        let mut extra = String::new();
        if authorized {
            if let Some(proof) = self.dpop_proof("GET", path, Some(&self.token)) {
                extra.push_str(&format!(
                    "Authorization: DPoP {}\r\nDPoP: {}\r\n",
                    self.token, proof
                ));
            } else {
                extra.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
            }
        }
        self.http_request_json("GET", path, &extra, None)
    }

    fn verify_environment(&self) -> Result<(), String> {
        let desc = self.http_get_json("/.well-known/t3/environment", false)?;
        if desc.get("environmentId").and_then(Value::as_str) != Some(self.file.environment_id.as_str())
        {
            return Err("environmentId mismatch".into());
        }
        Ok(())
    }

    fn persist_sealed_token(&mut self) -> Result<(), String> {
        let mut payload = json!({ "token": self.token });
        if let Some(ref pk) = self.private_key_b64 {
            payload["private_key"] = Value::String(pk.clone());
            payload["expires_at"] = Value::from(self.expires_at);
        }
        let plain = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        let sealed = dpapi_protect(&plain, &self.file.entropy())?;
        let auth_b64 = B64_STD.encode(sealed);

        // Preserve any concurrent source switch while persisting refreshed authorization
        let mut current = fs::read_to_string(&self.config_path)
            .ok()
            .and_then(|s| serde_json::from_str::<ConnectFile>(&s).ok())
            .unwrap_or_else(|| self.file.clone());
        if current.origin == self.file.origin && current.environment_id == self.file.environment_id {
            current.authorization = auth_b64.clone();
            let out = serde_json::to_string(&current).map_err(|e| e.to_string())?;
            let tmp = self.config_path.with_extension("tmp");
            fs::write(&tmp, out).map_err(|e| e.to_string())?;
            fs::rename(&tmp, &self.config_path).map_err(|e| e.to_string())?;
            self.file = current;
        }
        Ok(())
    }

    /// Exchanges the current DPoP-bound access token for a fresh one via `/oauth/token`
    /// (exact 1:1 port of `t3_connect.py:ConnectClient.exchange`) and re-seals `t3-connect.json`.
    pub fn refresh_token(&mut self) -> Result<(), String> {
        self.verify_environment()?;
        let proof = self
            .dpop_proof("POST", "/oauth/token", None)
            .ok_or("missing P-256 DPoP key for token refresh")?;
        let body = format!(
            "grant_type={}&subject_token={}&subject_token_type={}&requested_token_type={}",
            url_encode_segment(TOKEN_EXCHANGE_GRANT),
            url_encode_segment(&self.token),
            url_encode_segment(ACCESS_TOKEN_TYPE),
            url_encode_segment(ACCESS_TOKEN_TYPE),
        );
        let extra = format!(
            "Content-Type: application/x-www-form-urlencoded\r\nDPoP: {proof}\r\n"
        );
        let reply = self.http_request_json("POST", "/oauth/token", &extra, Some(body.as_bytes()))?;
        let token_type = reply.get("token_type").and_then(Value::as_str);
        let scope = reply.get("scope").and_then(Value::as_str);
        let new_token = reply.get("access_token").and_then(Value::as_str);
        let expires_in = reply.get("expires_in").and_then(Value::as_u64);
        match (token_type, scope, new_token, expires_in) {
            (Some("DPoP"), Some(sc), Some(tok), Some(exp))
                if sc == READ_SCOPE && !tok.is_empty() && exp > 0 =>
            {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                self.token = tok.to_owned();
                self.expires_at = now + exp as f64;
                let _ = self.persist_sealed_token();
                Ok(())
            }
            _ => Err("remote /oauth/token did not issue orchestration:read DPoP token".into()),
        }
    }

    pub fn verify(&mut self) -> Result<(), String> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let mut refreshed = false;
        if self.key.is_some() && self.expires_at - now_secs <= 120.0 {
            self.refresh_token()?;
            refreshed = true;
        } else {
            self.verify_environment()?;
        }
        let session = match self.http_get_json("/api/auth/session", true) {
            Ok(s) => s,
            Err(_) if self.key.is_some() && !refreshed => {
                self.refresh_token()?;
                refreshed = true;
                self.http_get_json("/api/auth/session", true)?
            }
            Err(e) => return Err(e),
        };
        let is_valid = |s: &Value| {
            let ok_auth = s.get("authenticated").and_then(Value::as_bool) == Some(true);
            let ok_scope = s
                .get("scopes")
                .and_then(Value::as_array)
                .is_some_and(|a| a.len() == 1 && a[0].as_str() == Some(READ_SCOPE));
            ok_auth && ok_scope
        };
        if !is_valid(&session) {
            if self.key.is_some() && !refreshed {
                self.refresh_token()?;
                let retry = self.http_get_json("/api/auth/session", true)?;
                if !is_valid(&retry) {
                    return Err("remote session lacks exact orchestration:read scope".into());
                }
            } else {
                return Err("remote session lacks exact orchestration:read scope".into());
            }
        }
        self.verified_until = Some(Instant::now() + Duration::from_secs(30));
        Ok(())
    }

    pub fn matching_threads(&mut self, caption: &str) -> Result<Vec<String>, String> {
        let now = Instant::now();
        if self.verified_until.is_none_or(|t| now >= t) {
            self.verify()?;
        }
        if self.catalog_until.is_none_or(|t| now >= t) {
            let shell = self.http_get_json("/api/orchestration/shell", true)?;
            let projects: HashMap<String, String> = shell
                .get("projects")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| {
                            Some((
                                p.get("id")?.as_str()?.to_owned(),
                                p.get("title")?.as_str()?.trim().to_owned(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            self.threads = shell
                .get("threads")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|t| t.get("deletedAt").is_none_or(Value::is_null) && t.get("archivedAt").is_none_or(Value::is_null))
                        .filter_map(|t| {
                            let id = t.get("id")?.as_str()?.to_owned();
                            let title = t.get("title")?.as_str()?.trim().to_owned();
                            let pid = t.get("projectId")?.as_str()?;
                            let pname = projects.get(pid).cloned().unwrap_or_default();
                            Some((id, title, pname))
                        })
                        .collect()
                })
                .unwrap_or_default();
            self.catalog_loaded = true;
            self.catalog_until = Some(now + Duration::from_secs(5));
        }
        Ok(self.cached_matches(caption))
    }

    pub fn cached_matches(&self, caption: &str) -> Vec<String> {
        caption_thread_ids(caption, &self.threads)
            .into_iter()
            .collect()
    }

    /// Persistent HTTP/2 bounded snapshot fetch (reuses TCP+TLS session; single RTT).
    pub fn fetch_metrics(&mut self, thread_id: &str) -> Result<RemoteReading, String> {
        if self.verified_until.is_none_or(|t| Instant::now() >= t) {
            self.verify()?;
        }
        let path = format!(
            "/api/orchestration/threads/{}/bounded?deferWork=1&compactTurnItems=1",
            url_encode_segment(thread_id)
        );
        let payload = self.http_get_json(&path, true)?;
        projection_metrics(&payload, &self.file.environment_id, thread_id)
    }

    /// Probe/open a native WinHTTP WebSocket to `/ws` using the existing `orchestration:read` auth,
    /// send an `orchestration.subscribeThread` JSON-RPC request (`afterSequence`), and read push frames.
    pub fn probe_ws_subscribe(
        &self,
        thread_id: &str,
        after_sequence: u64,
    ) -> Result<String, String> {
        let verb = to_wide("GET");
        let wpath = to_wide("/ws");
        let req = unsafe {
            WinHttpOpenRequest(
                self.connection,
                PCWSTR(verb.as_ptr()),
                PCWSTR(wpath.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if req.is_null() {
            return Err("WinHttpOpenRequest(/ws) failed".into());
        }
        let ok_opt = unsafe {
            WinHttpSetOption(Some(req), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None)
        };
        if let Err(e) = ok_opt {
            unsafe {
                let _ = WinHttpCloseHandle(req);
            }
            return Err(format!("WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET failed: {e}"));
        }
        let mut headers = String::from("x-t3-orchestration-protocol: 2\r\n");
        if let Some(proof) = self.dpop_proof("GET", "/ws", Some(&self.token)) {
            headers.push_str(&format!("Authorization: DPoP {}\r\nDPoP: {}\r\n", self.token, proof));
        } else {
            headers.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
        }
        let wheaders = to_wide(&headers);
        let send = unsafe {
            WinHttpSendRequest(req, Some(&wheaders[..wheaders.len() - 1]), None, 0, 0, 0)
                .and_then(|_| WinHttpReceiveResponse(req, ptr::null_mut()))
        };
        if let Err(e) = send {
            unsafe {
                let _ = WinHttpCloseHandle(req);
            }
            return Err(format!("WS handshake failed: {e}"));
        }
        let ws = unsafe { WinHttpWebSocketCompleteUpgrade(req, None) };
        unsafe {
            let _ = WinHttpCloseHandle(req);
        }
        if ws.is_null() {
            return Err("WinHttpWebSocketCompleteUpgrade failed".into());
        }
        let rpc = json!({
            "id": Uuid::new_v4().to_string(),
            "body": {
                "_tag": "orchestration.subscribeThread",
                "threadId": thread_id,
                "afterSequence": after_sequence
            }
        });
        let msg = rpc.to_string();
        let send_rc = unsafe {
            WinHttpWebSocketSend(
                ws,
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                Some(msg.as_bytes()),
            )
        };
        let mut out = String::new();
        if send_rc == 0 {
            let mut buf = vec![0u8; 8192];
            let mut read = 0u32;
            let mut btype = WINHTTP_WEB_SOCKET_BUFFER_TYPE::default();
            let rrc = unsafe {
                WinHttpWebSocketReceive(
                    ws,
                    buf.as_mut_ptr() as *mut _,
                    buf.len() as u32,
                    &mut read,
                    &mut btype,
                )
            };
            if rrc == 0 {
                out = String::from_utf8_lossy(&buf[..read as usize]).into_owned();
            }
        }
        unsafe {
            let _ = WinHttpWebSocketClose(ws, 1000, None, 0);
            let _ = WinHttpCloseHandle(ws);
        }
        Ok(out)
    }

    pub fn host(&self) -> &str {
        &self.host
    }
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for ConnectClient {
    fn drop(&mut self) {
        unsafe {
            if !self.connection.is_null() {
                let _ = WinHttpCloseHandle(self.connection);
            }
            if !self.session.is_null() {
                let _ = WinHttpCloseHandle(self.session);
            }
        }
    }
}

pub fn projection_metrics(
    payload: &Value,
    environment: &str,
    thread_id: &str,
) -> Result<RemoteReading, String> {
    let proj = payload.get("projection").unwrap_or(&Value::Null);
    let thread = proj.get("thread").unwrap_or(&Value::Null);
    if thread.get("id").and_then(Value::as_str) != Some(thread_id)
        || thread.get("deletedAt").is_some_and(|v| !v.is_null())
    {
        return Err("remote returned mismatched or deleted thread".into());
    }
    let provider_id = thread.get("activeProviderThreadId").and_then(Value::as_str);
    let provider = proj
        .get("providerThreads")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|p| provider_id.is_some() && p.get("id").and_then(Value::as_str) == provider_id)
        })
        .unwrap_or(&Value::Null);

    let mut runs: Vec<&Value> = proj
        .get("runs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|r| r.get("threadId").and_then(Value::as_str) == Some(thread_id))
                .collect()
        })
        .unwrap_or_default();
    runs.sort_by_key(|r| r.get("ordinal").and_then(Value::as_u64).unwrap_or(0));
    let run = runs.last().copied().unwrap_or(&Value::Null);
    let status = run.get("status").and_then(Value::as_str).unwrap_or("");
    let generating = matches!(status, "preparing" | "starting" | "running");
    let mut activity = if generating {
        ActivityState::Working
    } else {
        ActivityState::Idle
    };
    let run_id_owned = run.get("id").and_then(Value::as_str).map(str::to_owned);
    let mut stream_item: Option<(String, String, u64, Option<u64>)> = None;
    if generating {
        if let Some(run_id) = run.get("id").and_then(Value::as_str) {
            let mut items: Vec<&Value> = proj
                .get("turnItems")
                .and_then(Value::as_array)
                .map(|a| a.iter().collect())
                .unwrap_or_default();
            if let Some(vis) = proj.get("visibleTurnItems").and_then(Value::as_array) {
                for row in vis {
                    if let Some(it) = row.get("item") {
                        items.push(it);
                    }
                }
            }
            if let Some(cur) = items
                .into_iter()
                .filter(|i| {
                    i.get("threadId").and_then(Value::as_str) == Some(thread_id)
                        && i.get("runId").and_then(Value::as_str) == Some(run_id)
                        && i.get("providerThreadId").and_then(Value::as_str) == provider_id
                })
                .max_by_key(|i| i.get("ordinal").and_then(Value::as_u64).unwrap_or(0))
            {
                if cur.get("status").and_then(Value::as_str) == Some("running") {
                    match cur.get("type").and_then(Value::as_str) {
                        Some("reasoning") => activity = ActivityState::Reasoning,
                        Some("assistant_message")
                            if cur.get("streaming").and_then(Value::as_bool) == Some(true) =>
                        {
                            activity = ActivityState::Streaming;
                            if let (Some(iid), Some(txt)) = (
                                cur.get("id").and_then(Value::as_str),
                                cur.get("text").and_then(Value::as_str),
                            ) {
                                let updated_ms = parse_iso_timestamp_ms(cur.get("updatedAt"))
                                    .unwrap_or_else(crate::local::now_epoch_ms);
                                let started_ms = parse_iso_timestamp_ms(cur.get("startedAt"));
                                stream_item = Some((iid.to_owned(), txt.to_owned(), updated_ms, started_ms));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    let mut turns: Vec<&Value> = proj
        .get("providerTurns")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|t| {
                    provider_id.is_some()
                        && t.get("providerThreadId").and_then(Value::as_str) == provider_id
                        && t.get("promptDropped").and_then(Value::as_bool) != Some(true)
                })
                .collect()
        })
        .unwrap_or_default();
    turns.sort_by_key(|t| t.get("ordinal").and_then(Value::as_u64).unwrap_or(0));

    let ctx = provider.get("contextUsage").unwrap_or(&Value::Null);
    let mut used = ctx.get("usedTokens").and_then(Value::as_u64);
    let mut maximum = ctx.get("maxTokens").and_then(Value::as_u64);
    let updated = parse_iso_timestamp_ms(ctx.get("updatedAt")).unwrap_or(0);
    for t in turns.iter().rev() {
        let u = t.get("tokenUsage").unwrap_or(&Value::Null);
        let stamp = parse_iso_timestamp_ms(u.get("updatedAt")).unwrap_or(0);
        if let Some(ut) = u.get("usedTokens").and_then(Value::as_u64) {
            if stamp > updated || used.is_none() {
                used = Some(ut);
                if let Some(mt) = u.get("maxTokens").and_then(Value::as_u64) {
                    maximum = Some(mt);
                }
                break;
            }
        }
    }
    let used_pct_x10 = match (used, maximum) {
        (Some(u), Some(m)) if m > 0 => {
            Some((((u as f64) * 1000.0 / (m as f64)).round() as u32).min(1000))
        }
        _ => None,
    };

    let mut cached_pct_x10: Option<u32> = None;
    for t in turns.iter().rev() {
        let tu = t.get("turnTokenUsage").unwrap_or(&Value::Null);
        let inp = tu.get("inputTokens").and_then(Value::as_u64);
        let cached = tu.get("cachedInputTokens").and_then(Value::as_u64);
        if let (Some(i), Some(c)) = (inp, cached) {
            if i > 0 {
                cached_pct_x10 = Some((((c as f64) * 1000.0 / (i as f64)).round() as u32).min(1000));
                break;
            }
        }
    }

    let executed_model = run.get("executedModel").and_then(Value::as_str);
    let reported_model = run
        .pointer("/reportedModelSelection/model")
        .and_then(Value::as_str);
    let mut model = executed_model.or(reported_model);
    let run_model = run.pointer("/modelSelection/model").and_then(Value::as_str);
    let thread_model = thread
        .pointer("/modelSelection/model")
        .and_then(Value::as_str);
    let mut selected_model = run_model.or(thread_model);

    let thread_sel = [(thread_model, thread.pointer("/modelSelection/options"))];
    if !generating
        && thread_model.map(model_base) != model.or(run_model).map(model_base)
        && effort_for_model(thread_model, &thread_sel).is_some()
    {
        selected_model = thread_model;
        model = None;
    }

    let display_model = model.or(selected_model);
    let rate_base = display_model.map(model_base).unwrap_or("");
    let mut samples = Vec::new();
    let mut total_out = 0u64;
    let mut latest_turn_model: Option<&str> = None;
    if !rate_base.is_empty() {
        for t in &turns {
            let tm_opt = t.get("model").and_then(Value::as_str);
            let tm = tm_opt.unwrap_or(rate_base);
            if model_base(tm) != rate_base {
                continue;
            }
            if let Some(m_raw) = tm_opt {
                latest_turn_model = Some(m_raw);
            }
            if t.get("status").and_then(Value::as_str) != Some("completed") {
                continue;
            }
            let out = t.pointer("/turnTokenUsage/outputTokens").and_then(Value::as_u64);
            let st = parse_iso_timestamp_ms(t.get("startedAt"));
            let en = parse_iso_timestamp_ms(t.get("completedAt"));
            if let (Some(cnt), Some(st), Some(en)) = (out, st, en) {
                total_out = total_out.saturating_add(cnt);
                if en > st {
                    samples.push(RateSample {
                        model_id: rate_base.to_owned(),
                        tokens: cnt,
                        duration_ms: en - st,
                        ended_at_ms: en,
                    });
                }
            }
        }
    }
    let stats = compute_rate_stats(&samples, rate_base);
    let run_sels = [
        (run_model, run.pointer("/modelSelection/options")),
        (executed_model, None),
        (reported_model, None),
        (latest_turn_model, None),
    ];
    let mut sels = Vec::with_capacity(5);
    if generating {
        sels.extend_from_slice(&run_sels);
        sels.extend_from_slice(&thread_sel);
    } else {
        sels.extend_from_slice(&thread_sel);
        sels.extend_from_slice(&run_sels);
    }
    let effort = effort_for_model(display_model, &sels).map(str::to_owned);
    let empty_cat = HashMap::new();
    Ok(RemoteReading {
        thread_id: format!("{environment}:{thread_id}"),
        environment_id: environment.to_owned(),
        provider: provider
            .get("driver")
            .and_then(Value::as_str)
            .map(str::to_owned),
        model_display: model_display_name(display_model, &empty_cat),
        model_id: display_model.map(str::to_owned),
        model_is_selection: selected_model.is_some() && model.is_none(),
        effort,
        is_generating: generating,
        activity_state: activity,
        used_tokens: used,
        max_tokens: maximum,
        used_pct_x10,
        cached_pct_x10,
        speed_mode: if samples.is_empty() {
            "waiting".into()
        } else {
            "last_turn".into()
        },
        total_output_tokens: if samples.is_empty() {
            None
        } else {
            Some(total_out)
        },
        stats,
        stream_item,
        run_id: run_id_owned,
    })
}

fn parse_https_origin(origin: &str) -> Result<(String, u16), String> {
    let rest = origin
        .strip_prefix("https://")
        .ok_or("origin must start with https://")?;
    let rest = rest.trim_end_matches('/');
    if let Some((h, p)) = rest.rsplit_once(':') {
        let port: u16 = p.parse().map_err(|_| "invalid port")?;
        Ok((h.to_owned(), port))
    } else {
        Ok((rest.to_owned(), 443))
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn url_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_exchange_uses_rfc8693_ietf_access_token_urn() {
        assert_eq!(
            TOKEN_EXCHANGE_GRANT,
            "urn:ietf:params:oauth:grant-type:token-exchange"
        );
        assert_eq!(
            ACCESS_TOKEN_TYPE,
            "urn:ietf:params:oauth:token-type:access_token"
        );
    }

    #[test]
    fn remote_projection_extracts_throughput_effort_and_cache_while_running() {
        let payload = json!({
            "projection": {
                "thread": {
                    "id": "tid-1",
                    "activeProviderThreadId": "pt-1",
                    "modelSelection": { "model": "gemini-4-carbon" }
                },
                "providerThreads": [{
                    "id": "pt-1",
                    "driver": "antigravity",
                    "contextUsage": { "usedTokens": 457000, "maxTokens": 1048576 }
                }],
                "runs": [{
                    "id": "run-51",
                    "threadId": "tid-1",
                    "ordinal": 51,
                    "status": "running",
                    "executedModel": null,
                    "modelSelection": { "model": "gemini-4-carbon" }
                }],
                "providerTurns": [
                    {
                        "providerThreadId": "pt-1",
                        "ordinal": 49,
                        "status": "completed",
                        "model": "gemini-4-carbon-high",
                        "startedAt": "2026-12-03T12:00:00.000Z",
                        "completedAt": "2026-12-03T12:10:00.000Z",
                        "turnTokenUsage": { "inputTokens": 100000, "cachedInputTokens": 98000, "outputTokens": 6000 }
                    },
                    {
                        "providerThreadId": "pt-1",
                        "ordinal": 50,
                        "status": "completed",
                        "model": "gemini-4-carbon-high",
                        "startedAt": "2026-12-03T12:20:00.000Z",
                        "completedAt": "2026-12-03T12:30:00.000Z",
                        "turnTokenUsage": { "inputTokens": 200000, "cachedInputTokens": 198000, "outputTokens": 12000 }
                    },
                    {
                        "providerThreadId": "pt-1",
                        "ordinal": 51,
                        "status": "running",
                        "model": null,
                        "startedAt": "2026-12-03T12:40:00.000Z"
                    }
                ]
            }
        });
        let r = projection_metrics(&payload, "env-remote", "tid-1").expect("metrics");
        assert_eq!(r.model_display.as_deref(), Some("Gemini 4 Carbon"));
        assert_eq!(r.effort.as_deref(), Some("High"));
        assert_eq!(r.cached_pct_x10, Some(990));
        assert_eq!(r.total_output_tokens, Some(18000));
        assert_eq!(r.stats.last_rate_tenths, Some(200)); // 12000 / 600s = 20.0 tok/s
        assert_eq!(r.stats.peak_rate_tenths, Some(200));
        assert_eq!(r.stats.avg_rate_tenths, Some(150)); // 18000 / 1200s = 15.0 tok/s
    }
}

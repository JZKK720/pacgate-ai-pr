//! Native Rust client for the bundled `ima-skill` OpenAPI endpoints.
//!
//! WHY THIS EXISTS. The deer-flow lane reaches IMA by running
//! `node /mnt/skills/public/ima-skill/ima_api.cjs <apiPath> '<json>' '{}'` inside
//! its sandbox image, which ships node. The Rust lane (`pacgate-api`, in-process
//! agent loop behind `/api/chat` and `/api/workflows/:id/execute`) runs on
//! `debian:bookworm-slim` with no node, no python and no curl, so the bundled
//! script is unreachable from it. This module is the same wire contract as
//! `ima_api.cjs` (v1.1.10) implemented over `reqwest`:
//!
//!   POST https://ima.qq.com/<apiPath>
//!   headers: ima-openapi-clientid, ima-openapi-apikey, ima-openapi-ctx: skill_version=1.1.10
//!   body:    JSON object
//!   reply:   `{"code":0,...}` on success; non-zero `code` on business error
//!
//! Credentials are read the same way the bundled skill's runtime does: from the
//! provisioning directory (`data/ima/client_id`, `data/ima/api_key`, mounted at
//! `/root/.config/ima` in deer-flow and at `/data/ima` in pacgate-api), then the
//! `IMA_CLIENT_ID` / `IMA_OPENAPI_CLIENTID` and `IMA_API_KEY` /
//! `IMA_OPENAPI_APIKEY` environment variables. They are sent only to the
//! configured base URL (`ima.qq.com`) and are never logged or echoed in errors.
//!
//! Only the note and knowledge-base families the bundled skill documents are
//! allowlisted. `openapi/mcp_cloud_agent/*` (used only by a node helper that
//! uploads a local image path) and `openapi/check_skill_update` are not
//! model-callable from this lane.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

pub const IMA_DEFAULT_BASE_URL: &str = "https://ima.qq.com";
/// Mirrors `deploy/client-bundle/deer-flow-skills/ima-skill/meta.json` (`version`).
/// Pinned here on purpose: `crates/` cannot read the mounted seed tree at build
/// time, and `scripts/test-bundled-legal-skills.ps1` already pins the seed's
/// `meta.json` bytes.
pub const IMA_SKILL_VERSION: &str = "1.1.10";
pub const IMA_TIMEOUT: Duration = Duration::from_secs(30);

/// The note and knowledge-base endpoints the bundled `ima-skill` documents.
/// Anything else is refused before a request is made.
pub const IMA_ALLOWED_PATHS: &[&str] = &[
    // notes
    "openapi/note/v1/list_note",
    "openapi/note/v1/list_notebook",
    "openapi/note/v1/search_note",
    "openapi/note/v1/get_doc_content",
    "openapi/note/v1/import_doc",
    "openapi/note/v1/append_doc",
    // knowledge base
    "openapi/wiki/v1/search_knowledge_base",
    "openapi/wiki/v1/get_knowledge_base",
    "openapi/wiki/v1/get_knowledge_list",
    "openapi/wiki/v1/search_knowledge",
    "openapi/wiki/v1/check_repeated_names",
    "openapi/wiki/v1/create_media",
    "openapi/wiki/v1/add_knowledge",
    "openapi/wiki/v1/import_urls",
    "openapi/wiki/v1/get_media_info",
    "openapi/wiki/v1/get_addable_knowledge_base_list",
];

/// Same text `ima_api.cjs` prints when no credential file or variable is found.
pub const IMA_MISSING_CREDENTIALS_MSG: &str =
    "未找到 IMA 凭证（clientId / apiKey）。请设置 IMA_CLIENT_ID 和 IMA_API_KEY 环境变量，或将凭证放置在 ~/.config/ima/ 目录下。";

#[derive(Clone)]
pub struct ImaConfig {
    /// Credential directory holding `client_id` and `api_key` files.
    pub config_dir: PathBuf,
    /// API origin; overridable so tests can point at a local server.
    pub base_url: String,
    /// Optional COS origin override for the upload PUT (tests only). `None`
    /// uses the real `https://<bucket>.cos.<region>.myqcloud.com` host.
    pub cos_endpoint: Option<String>,
}

impl ImaConfig {
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
            base_url: IMA_DEFAULT_BASE_URL.to_string(),
            cos_endpoint: None,
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    pub fn with_cos_endpoint(mut self, origin: impl Into<String>) -> Self {
        self.cos_endpoint = Some(origin.into());
        self
    }
}

impl std::fmt::Debug for ImaConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImaConfig")
            .field("config_dir", &self.config_dir)
            .field("base_url", &self.base_url)
            .field("cos_endpoint", &self.cos_endpoint)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImaError {
    #[error("{0}")]
    MissingCredentials(String),
    #[error("IMA apiPath '{0}' is not in the allowlist")]
    PathNotAllowed(String),
    #[error("IMA request body must be a JSON object")]
    InvalidBody,
    #[error("IMA request to {0} failed: {1}")]
    Transport(String, String),
    #[error("IMA returned HTTP {0} for {1}: {2}")]
    Http(u16, String, String),
}

fn read_trimmed(path: &Path) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn env_first(names: &[&str]) -> String {
    for name in names {
        if let Ok(value) = std::env::var(name) {
            let trimmed = value.trim().to_string();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
    }
    String::new()
}

/// Pure credential resolution: file values win, then environment values.
fn resolve_credentials(
    file_client_id: &str,
    file_api_key: &str,
    env_client_id: &str,
    env_api_key: &str,
) -> Result<(String, String), ImaError> {
    let client_id = if file_client_id.is_empty() { env_client_id } else { file_client_id };
    let api_key = if file_api_key.is_empty() { env_api_key } else { file_api_key };
    if client_id.is_empty() || api_key.is_empty() {
        return Err(ImaError::MissingCredentials(
            IMA_MISSING_CREDENTIALS_MSG.to_string(),
        ));
    }
    Ok((client_id.to_string(), api_key.to_string()))
}

/// Resolve `(client_id, api_key)`: files in `config_dir` first (the provisioned
/// route the bundled skill documents), then environment variables.
pub fn load_credentials(config_dir: &Path) -> Result<(String, String), ImaError> {
    let file_client_id = read_trimmed(&config_dir.join("client_id"));
    let file_api_key = read_trimmed(&config_dir.join("api_key"));
    let env_client_id = env_first(&["IMA_CLIENT_ID", "IMA_OPENAPI_CLIENTID"]);
    let env_api_key = env_first(&["IMA_API_KEY", "IMA_OPENAPI_APIKEY"]);
    resolve_credentials(&file_client_id, &file_api_key, &env_client_id, &env_api_key)
}

pub fn is_allowed_api_path(api_path: &str) -> bool {
    IMA_ALLOWED_PATHS.contains(&api_path)
}

/// Cap an error body so a failure message stays readable in the transcript.
fn brief(body: &str) -> String {
    let trimmed = body.trim();
    let mut out: String = trimmed.chars().take(600).collect();
    if trimmed.chars().count() > 600 {
        out.push('…');
    }
    out
}

/// Execute one allowlisted IMA OpenAPI call and return the decoded JSON reply
/// (or the raw text when the reply is not JSON).
pub async fn call(
    config: &ImaConfig,
    api_path: &str,
    body: &Value,
) -> Result<Value, ImaError> {
    if !is_allowed_api_path(api_path) {
        return Err(ImaError::PathNotAllowed(api_path.to_string()));
    }
    if !body.is_object() {
        return Err(ImaError::InvalidBody);
    }
    let (client_id, api_key) = load_credentials(&config.config_dir)?;
    let url = format!(
        "{}/{}",
        config.base_url.trim_end_matches('/'),
        api_path.trim_start_matches('/')
    );
    let client = pacgate_core::http::local_service_client(Some(IMA_TIMEOUT));
    let response = client
        .post(&url)
        .header("ima-openapi-clientid", client_id)
        .header("ima-openapi-apikey", api_key)
        .header("ima-openapi-ctx", format!("skill_version={IMA_SKILL_VERSION}"))
        .header("Content-Type", "application/json")
        .json(body)
        .send()
        .await
        .map_err(|e| ImaError::Transport(api_path.to_string(), e.to_string()))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| ImaError::Transport(api_path.to_string(), e.to_string()))?;
    if !status.is_success() {
        return Err(ImaError::Http(
            status.as_u16(),
            api_path.to_string(),
            brief(&text),
        ));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Ok(value),
        Err(_) => Ok(json!({ "raw": brief(&text) })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pacgate-ima-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_creds(dir: &Path, id: &str, key: &str) {
        std::fs::write(dir.join("client_id"), format!("{id}\n")).unwrap();
        std::fs::write(dir.join("api_key"), format!("{key}\n")).unwrap();
    }

    #[test]
    fn the_allowlist_covers_exactly_the_documented_note_and_wiki_endpoints() {
        for p in [
            "openapi/note/v1/list_note",
            "openapi/note/v1/search_note",
            "openapi/note/v1/get_doc_content",
            "openapi/wiki/v1/search_knowledge_base",
            "openapi/wiki/v1/search_knowledge",
            "openapi/wiki/v1/add_knowledge",
        ] {
            assert!(is_allowed_api_path(p), "{p} must be allowed");
        }
        for p in [
            "openapi/check_skill_update",
            "openapi/mcp_cloud_agent/upload_temp_file",
            "openapi/mcp_cloud_agent/get_access_url",
            "openapi/note/v1/list_note/../../evil",
            "",
            "https://evil.example/openapi/wiki/v1/search_knowledge_base",
        ] {
            assert!(!is_allowed_api_path(p), "{p:?} must be refused");
        }
        assert_eq!(IMA_ALLOWED_PATHS.len(), 16);
    }

    #[test]
    fn credentials_are_read_from_the_provisioning_directory() {
        let dir = temp_dir("creds");
        write_creds(&dir, "cid-123", "key-456");
        let (id, key) = load_credentials(&dir).unwrap();
        assert_eq!(id, "cid-123");
        assert_eq!(key, "key-456");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn credential_precedence_is_files_then_environment_then_missing() {
        // Files win over the environment, matching ima_api.cjs.
        assert_eq!(
            resolve_credentials("file-id", "file-key", "env-id", "env-key").unwrap(),
            ("file-id".to_string(), "file-key".to_string())
        );
        // A partial file falls back to the environment for the missing half.
        assert_eq!(
            resolve_credentials("file-id", "", "env-id", "env-key").unwrap(),
            ("file-id".to_string(), "env-key".to_string())
        );
        // Environment only still works (a non-container deployment without data/ima).
        assert_eq!(
            resolve_credentials("", "", "env-id", "env-key").unwrap(),
            ("env-id".to_string(), "env-key".to_string())
        );
        // One half missing is a missing-credentials error, never a half-signed request.
        assert!(matches!(
            resolve_credentials("file-id", "", "", ""),
            Err(ImaError::MissingCredentials(_))
        ));
    }

    #[test]
    fn missing_credentials_report_the_skill_message_not_a_panic() {
        let dir = temp_dir("nocreds");
        // Make sure the process environment cannot satisfy the lookup in CI.
        for k in ["IMA_CLIENT_ID", "IMA_OPENAPI_CLIENTID", "IMA_API_KEY", "IMA_OPENAPI_APIKEY"] {
            std::env::remove_var(k);
        }
        let err = load_credentials(&dir).unwrap_err();
        assert_eq!(
            err.to_string(),
            IMA_MISSING_CREDENTIALS_MSG,
            "must match ima_api.cjs's message so the model reports the same remedy"
        );
        assert!(err.to_string().contains("未找到 IMA 凭证"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn call_sends_the_documented_headers_and_body_to_the_base_url() {
        let dir = temp_dir("call");
        write_creds(&dir, "client-abc", "apikey-xyz");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_thread = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = vec![0u8; 65536];
                // Read headers first to size the body.
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let mut full = req.clone();
                if let Some(idx) = full.find("\r\n\r\n") {
                    let header_part = full[..idx].to_lowercase();
                    let len = header_part
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    let have = full.len() - (idx + 4);
                    if len > have {
                        let mut rest = vec![0u8; len - have];
                        let m = stream.read(&mut rest).unwrap_or(0);
                        full.push_str(&String::from_utf8_lossy(&rest[..m]));
                    }
                }
                seen_thread.lock().unwrap().push(full);
                let body = r#"{"code":0,"msg":"ok","data":{"knowledge_base_list":[]}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let config = ImaConfig::new(&dir).with_base_url(format!("http://127.0.0.1:{port}"));
        let reply = call(
            &config,
            "openapi/wiki/v1/search_knowledge_base",
            &json!({"query": "", "cursor": "", "limit": 1}),
        )
        .await
        .expect("call succeeds against the mock server");
        assert_eq!(reply["code"], json!(0));

        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        let lower = req.to_lowercase();
        assert!(req.starts_with("POST /openapi/wiki/v1/search_knowledge_base "), "request line: {}", &req[..req.len().min(80)]);
        assert!(lower.contains("ima-openapi-clientid: client-abc"), "missing client header: {req}");
        assert!(lower.contains("ima-openapi-apikey: apikey-xyz"), "missing api key header");
        assert!(lower.contains("ima-openapi-ctx: skill_version=1.1.10"), "missing ctx header: {req}");
        assert!(lower.contains("content-type: application/json"));
        assert!(req.contains(r#""query":"""#) || req.contains(r#""query": ""#), "body: {req}");
        assert!(req.contains(r#""limit":1"#) || req.contains(r#""limit": 1"#), "body: {req}");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_non_zero_business_code_is_returned_verbatim_and_http_errors_become_ima_error() {
        let dir = temp_dir("err");
        write_creds(&dir, "c", "k");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = vec![0u8; 65536];
                let _ = stream.read(&mut buf);
                let body = r#"{"code":-100,"msg":"缺少必需参数：apiPath。"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        let config = ImaConfig::new(&dir).with_base_url(format!("http://127.0.0.1:{port}/"));
        let reply = call(&config, "openapi/note/v1/list_note", &json!({})).await.unwrap();
        assert_eq!(reply["code"], json!(-100));
        assert_eq!(reply["msg"], json!("缺少必需参数：apiPath。"));

        // Path not allowlisted: refused before any credentials are touched.
        let err = call(&config, "openapi/check_skill_update", &json!({})).await.unwrap_err();
        assert!(matches!(err, ImaError::PathNotAllowed(_)));
        // Non-object body refused.
        let err = call(&config, "openapi/note/v1/list_note", &json!([1, 2])).await.unwrap_err();
        assert_eq!(err, ImaError::InvalidBody);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn an_http_error_is_reported_with_status_and_endpoint_but_never_the_key() {        let dir = temp_dir("http");
        write_creds(&dir, "c", "super-secret-key-value");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = vec![0u8; 65536];
                let _ = stream.read(&mut buf);
                let body = r#"{"msg":"unauthorized"}"#;
                let resp = format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        let config = ImaConfig::new(&dir).with_base_url(format!("http://127.0.0.1:{port}"));
        let err = call(&config, "openapi/wiki/v1/search_knowledge_base", &json!({})).await.unwrap_err();
        let text = err.to_string();
        assert!(text.contains("401"), "{text}");
        assert!(text.contains("openapi/wiki/v1/search_knowledge_base"), "{text}");
        assert!(!text.contains("super-secret-key-value"), "error must not echo the api key: {text}");
        std::fs::remove_dir_all(&dir).ok();
    }
}

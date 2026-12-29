//! Native Rust port of the bundled ima-skill knowledge-base FILE UPLOAD
//! workflow (`check_repeated_names` -> `create_media` -> signed COS PUT ->
//! `add_knowledge`), so the Rust legal-journey lane can upload images and other
//! bundled assets to the user's IMA knowledge base.
//!
//! WHY THIS EXISTS. In the deer-flow lane the model uploads a file by running
//! `knowledge-base/scripts/preflight-check.cjs` and then `cos-upload.cjs` with
//! node. The `pacgate-api` image has no node, and the generic `ima_api` tool
//! only reaches `https://ima.qq.com`: the bytes go to a short-lived Tencent COS
//! bucket (`<bucket>.cos.<region>.myqcloud.com`) that the model cannot sign
//! for. `create_media` and `add_knowledge` were allowlisted for `ima_api`, but
//! nothing could perform the upload in between, so "上传图片到 IMA 知识库" was
//! unreachable from the Rust lane.
//!
//! `openapi/mcp_cloud_agent/*` (the temporary-URL pair `note-images.cjs --url`
//! calls) is NOT a substitute: probed 2026-12-29 with real provisioned local
//! credentials it answers `{"code":100001,"msg":"session ID is required"}` -
//! it needs an IMA MCP cloud-proxy session. Local credentials cannot use it.
//!
//! WHERE THE BYTES COME FROM. Only files inside the bundled read-only skill
//! seeds (e.g. `pacgate-legal-quotation/assets/pacgate-logo.png`), addressed
//! through the same path guard as `read_skill_file`. Matter documents are
//! deliberately NOT a source: the egress gate (`pacgate-api/src/egress.rs`)
//! refuses `pending`/`blocked` bodies and serves `sanitized` documents only as
//! redacted text, and shipping an original client binary to a third-party cloud
//! would be a second exit around that gate. Do not add one here.
//!
//! Wire contract, identical to ima-skill 1.1.10's `preflight-check.cjs` and
//! `cos-upload.cjs`:
//!   - preflight: extension -> media_type/content_type, per-type size caps,
//!     image signature (PNG/JPEG/WebP) must match the extension.
//!   - COS PUT Authorization `q-sign-algorithm=sha1` over
//!     `content-length` and `host` (the two headers upstream signs), plus the
//!     short-lived `x-cos-security-token` from `create_media`.
//!   - The user's IMA API key is never sent to COS; COS errors never echo the
//!     temporary secret key or token.

use std::time::Duration;

use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use crate::ima::{self, ImaConfig, ImaError};

const MB: usize = 1024 * 1024;

/// Upper bound on a COS PUT body; mirrors `cos-upload.cjs`'s default timeout
/// rather than its shorter interactive one so a large asset over a slow link
/// still completes.
pub const IMA_COS_TIMEOUT: Duration = Duration::from_secs(300);

/// Hard cap on an asset this module will read from a skill seed. The largest
/// per-type cap in `preflight-check.cjs` for file-uploadable types is EPUB at
/// 50 MB; anything bigger is refused before a byte is read.
pub const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum UploadError {
    #[error("{0}")]
    Preflight(String),
    #[error("{0}")]
    Ima(String),
    #[error("{0}")]
    Conflict(String),
    #[error("IMA {path} returned code {code}: {msg}")]
    ImaCode { path: String, code: i64, msg: String },
    #[error("IMA {path} response is missing {field}")]
    Missing { path: String, field: &'static str },
    #[error("COS upload failed (HTTP {0}): {1}")]
    Cos(u16, String),
    #[error("COS upload transport error: {0}")]
    CosTransport(String),
}

impl From<ImaError> for UploadError {
    fn from(error: ImaError) -> Self {
        UploadError::Ima(error.to_string())
    }
}

/// What the preflight decided about one candidate file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedFile {
    pub file_ext: String,
    pub media_type: i64,
    pub content_type: &'static str,
    pub size: usize,
}

/// Extension -> (media_type, content_type), transcribed from
/// `knowledge-base/scripts/preflight-check.cjs` (the file-uploadable subset of
/// the MediaType enum).
fn extension_map(ext: &str) -> Option<(i64, &'static str)> {
    Some(match ext {
        "pdf" => (1, "application/pdf"),
        "doc" => (3, "application/msword"),
        "docx" => (3, "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "ppt" => (4, "application/vnd.ms-powerpoint"),
        "pptx" => (4, "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "xls" => (5, "application/vnd.ms-excel"),
        "xlsx" => (5, "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "csv" => (5, "text/csv"),
        "md" | "markdown" => (7, "text/markdown"),
        "png" => (9, "image/png"),
        "jpg" | "jpeg" => (9, "image/jpeg"),
        "webp" => (9, "image/webp"),
        "txt" => (13, "text/plain"),
        "xmind" => (14, "application/x-xmind"),
        "mp3" => (15, "audio/mpeg"),
        "m4a" => (15, "audio/x-m4a"),
        "wav" => (15, "audio/wav"),
        "aac" => (15, "audio/aac"),
        "html" => (20, "text/html"),
        "epub" => (21, "application/epub+zip"),
        _ => return None,
    })
}

/// Per-type size caps from `preflight-check.cjs` (`SIZE_LIMITS`, default 200 MB).
fn size_limit(media_type: i64) -> usize {
    match media_type {
        5 | 7 | 13 | 14 | 20 => 10 * MB,
        9 => 30 * MB,
        21 => 50 * MB,
        _ => 200 * MB,
    }
}

const UNSUPPORTED_VIDEO_EXT: &[&str] = &[
    "mp4", "avi", "mov", "mkv", "wmv", "flv", "webm", "m4v", "rmvb", "rm", "3gp",
];

/// Real image signature (PNG / JPEG / WebP), mirroring `detectImageType`.
pub fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn format_size(bytes: usize) -> String {
    if bytes < MB {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    }
}

/// The preflight gate: refuse before any upload step, exactly as the bundled
/// script does (`pass=false` is final, never "try anyway").
pub fn preflight(file_name: &str, bytes: &[u8]) -> Result<ValidatedFile, UploadError> {
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if UNSUPPORTED_VIDEO_EXT.contains(&ext.as_str()) {
        return Err(UploadError::Preflight(format!(
            "Video files (.{ext}) are not supported as uploads; only the IMA desktop app can add them."
        )));
    }
    if ext == "mhtml" {
        return Err(UploadError::Preflight(
            "Web pages must be added via URL (import_urls), not as a file upload.".to_string(),
        ));
    }
    let Some((media_type, content_type)) = extension_map(&ext) else {
        let shown = if ext.is_empty() { "(none)".to_string() } else { format!(".{ext}") };
        return Err(UploadError::Preflight(format!(
            "Unrecognized file extension {shown}. This file type is not supported for upload."
        )));
    };
    let limit = size_limit(media_type).min(MAX_UPLOAD_BYTES);
    if bytes.len() > limit {
        return Err(UploadError::Preflight(format!(
            "File size {} exceeds the {} limit for this file type.",
            format_size(bytes.len()),
            format_size(limit)
        )));
    }
    if media_type == 9 {
        let Some(detected) = detect_image_mime(bytes) else {
            return Err(UploadError::Preflight(
                "Image signature is invalid or unsupported. PNG, JPEG, and WebP files are supported."
                    .to_string(),
            ));
        };
        if detected != content_type {
            return Err(UploadError::Preflight(format!(
                "Image MIME type {content_type} does not match its actual signature ({detected})."
            )));
        }
    }
    Ok(ValidatedFile {
        file_ext: ext,
        media_type,
        content_type,
        size: bytes.len(),
    })
}

/// `report.pdf` + `20261229153000` -> `report_20261229153000.pdf`. The bundled
/// guide's "keep both" remedy for a repeated name (never used silently: only
/// when the caller passes `keep_both`, which the model does after the user
/// chooses to keep both).
pub fn renamed_with_timestamp(file_name: &str, stamp: &str) -> String {
    match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem}_{stamp}.{ext}"),
        _ => format!("{file_name}_{stamp}"),
    }
}

type HmacSha1 = Hmac<Sha1>;

fn hmac_sha1_hex(key: &str, data: &str) -> String {
    let mut mac = HmacSha1::new_from_slice(key.as_bytes()).expect("HMAC accepts any key length");
    mac.update(data.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn sha1_hex(data: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(data.as_bytes());
    hex::encode(hasher.finalize())
}

/// COS object host for the bucket/region `create_media` returned, identical to
/// `cos-upload.cjs`: `<bucket>.cos.<region>.myqcloud.com`.
pub fn cos_upload_host(bucket: &str, region: &str) -> String {
    format!("{bucket}.cos.{region}.myqcloud.com")
}

/// COS PUT Object `Authorization` header (`q-sign-algorithm=sha1`), signing
/// the same two headers upstream signs, in the same sorted order.
#[allow(clippy::too_many_arguments)]
pub fn cos_authorization(
    secret_id: &str,
    secret_key: &str,
    pathname: &str,
    content_length: u64,
    host: &str,
    start_time: &str,
    expired_time: &str,
) -> String {
    let key_time = format!("{start_time};{expired_time}");
    let sign_key = hmac_sha1_hex(secret_key, &key_time);
    let http_string = format!(
        "put\n{pathname}\n\ncontent-length={content_length}&host={host}\n"
    );
    let string_to_sign = format!("sha1\n{key_time}\n{}\n", sha1_hex(&http_string));
    let signature = hmac_sha1_hex(&sign_key, &string_to_sign);
    format!(
        "q-sign-algorithm=sha1&q-ak={secret_id}&q-sign-time={key_time}&q-key-time={key_time}\
         &q-header-list=content-length;host&q-url-param-list=&q-signature={signature}"
    )
}

struct CosCredential {
    token: String,
    secret_id: String,
    secret_key: String,
    start_time: String,
    expired_time: String,
    bucket_name: String,
    region: String,
    cos_key: String,
}

fn secret_string(value: &Value, field: &str) -> Option<String> {
    match value.get(field)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

impl std::fmt::Debug for CosCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token or the temporary secret key.
        f.debug_struct("CosCredential")
            .field("bucket_name", &self.bucket_name)
            .field("region", &self.region)
            .field("cos_key", &self.cos_key)
            .finish_non_exhaustive()
    }
}

fn parse_credential(path: &str, reply: &Value) -> Result<(String, CosCredential), UploadError> {
    let data = reply.get("data").cloned().unwrap_or(Value::Null);
    let media_id = data
        .get("media_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or(UploadError::Missing { path: path.to_string(), field: "data.media_id" })?
        .to_string();
    let c = data
        .get("cos_credential")
        .ok_or(UploadError::Missing { path: path.to_string(), field: "data.cos_credential" })?;
    let need = |field: &'static str| {
        secret_string(c, field).ok_or(UploadError::Missing {
            path: path.to_string(),
            field,
        })
    };
    let cos_key = need("cos_key")?;
    // The key is interpolated into the URL path and the signed pathname. COS
    // keys are path segments; refuse anything that could reshape the URL.
    if cos_key.starts_with('/')
        || cos_key
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '?' | '#' | '\\'))
    {
        return Err(UploadError::Ima(format!(
            "IMA {path} returned a cos_key that cannot be used in a URL path"
        )));
    }
    Ok((
        media_id,
        CosCredential {
            token: need("token")?,
            secret_id: need("secret_id")?,
            secret_key: need("secret_key")?,
            start_time: need("start_time")?,
            expired_time: need("expired_time")?,
            bucket_name: need("bucket_name")?,
            region: need("region")?,
            cos_key,
        },
    ))
}

fn brief(body: &str) -> String {
    let trimmed = body.trim();
    let mut out: String = trimmed.chars().take(600).collect();
    if trimmed.chars().count() > 600 {
        out.push('…');
    }
    out
}

/// Every IMA call in this module must answer `code == 0`; anything else is
/// IMA's own refusal and ends the workflow before the next step runs.
fn ensure_ok(path: &str, reply: &Value) -> Result<(), UploadError> {
    match reply.get("code").and_then(|v| v.as_i64()) {
        Some(0) | None => Ok(()),
        Some(code) => {
            let msg = reply
                .get("msg")
                .and_then(|v| v.as_str())
                .unwrap_or("IMA returned a non-zero code");
            Err(UploadError::ImaCode { path: path.to_string(), code, msg: msg.to_string() })
        }
    }
}

async fn cos_put(
    config: &ImaConfig,
    cred: &CosCredential,
    content_type: &str,
    bytes: &[u8],
) -> Result<(), UploadError> {
    let host = cos_upload_host(&cred.bucket_name, &cred.region);
    let pathname = format!("/{}", cred.cos_key);
    let url = match config.cos_endpoint.as_deref() {
        // Test/development override. The signature still names the real COS
        // host, so a real COS endpoint cannot be redirected by accident.
        Some(origin) => format!("{}{}", origin.trim_end_matches('/'), pathname),
        None => format!("https://{host}{pathname}"),
    };
    let authorization = cos_authorization(
        &cred.secret_id,
        &cred.secret_key,
        &pathname,
        bytes.len() as u64,
        &host,
        &cred.start_time,
        &cred.expired_time,
    );
    let client = pacgate_core::http::local_service_client(Some(IMA_COS_TIMEOUT));
    let response = client
        .put(&url)
        .header("Content-Type", content_type)
        .header("Content-Length", bytes.len().to_string())
        .header("Authorization", authorization)
        .header("x-cos-security-token", &cred.token)
        .body(bytes.to_vec())
        .send()
        .await
        .map_err(|e| UploadError::CosTransport(e.to_string()))?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let text = response.text().await.unwrap_or_default();
    Err(UploadError::Cos(status.as_u16(), brief(&text)))
}

/// One knowledge-base upload: preflight -> repeated-name check (with the
/// guide's user-chosen `keep_both` remedy) -> `create_media` -> COS PUT ->
/// `add_knowledge`.
pub struct UploadRequest<'a> {
    pub knowledge_base_id: &'a str,
    pub folder_id: Option<&'a str>,
    /// Original file name with extension; also the `add_knowledge` title unless
    /// `keep_both` renames it.
    pub file_name: &'a str,
    pub bytes: &'a [u8],
    /// The user chose "保留两者": append `_YYYYMMDDHHmmss` instead of refusing.
    pub keep_both: bool,
}

const P_CHECK: &str = "openapi/wiki/v1/check_repeated_names";
const P_CREATE: &str = "openapi/wiki/v1/create_media";
const P_ADD: &str = "openapi/wiki/v1/add_knowledge";

pub async fn upload_bytes(config: &ImaConfig, req: &UploadRequest<'_>) -> Result<Value, UploadError> {
    let kb = req.knowledge_base_id.trim();
    if kb.is_empty() {
        return Err(UploadError::Preflight("knowledge_base_id is required".to_string()));
    }
    let validated = preflight(req.file_name, req.bytes)?;
    let file_name = if req.keep_both {
        renamed_with_timestamp(req.file_name, &chrono::Utc::now().format("%Y%m%d%H%M%S").to_string())
    } else {
        req.file_name.to_string()
    };

    let mut check = json!({
        "params": [{ "name": file_name, "media_type": validated.media_type }],
        "knowledge_base_id": kb,
    });
    if let Some(folder) = req.folder_id.filter(|f| !f.trim().is_empty()) {
        check["folder_id"] = json!(folder.trim());
    }
    let check_reply = ima::call(config, P_CHECK, &check).await?;
    ensure_ok(P_CHECK, &check_reply)?;
    let repeated = check_reply
        .pointer("/data/results/0/is_repeated")
        .and_then(|v| v.as_bool())
        .ok_or(UploadError::Missing { path: P_CHECK.to_string(), field: "data.results[0].is_repeated" })?;
    if repeated && !req.keep_both {
        return Err(UploadError::Conflict(format!(
            "IMA knowledge base already has a file named '{file_name}'. Ask the user: keep both \
             (retry with keep_both=true to append a timestamp) or cancel. Overwriting is not supported."
        )));
    }

    let create_body = json!({
        "file_name": file_name,
        "file_size": validated.size,
        "content_type": validated.content_type,
        "knowledge_base_id": kb,
        "file_ext": validated.file_ext,
    });
    let create_reply = ima::call(config, P_CREATE, &create_body).await?;
    ensure_ok(P_CREATE, &create_reply)?;
    let (media_id, cred) = parse_credential(P_CREATE, &create_reply)?;

    // Any failure here stops the workflow: add_knowledge is never called for
    // bytes that did not land in COS.
    cos_put(config, &cred, validated.content_type, req.bytes).await?;

    let mut add = json!({
        "media_type": validated.media_type,
        "media_id": media_id,
        "title": file_name,
        "knowledge_base_id": kb,
        "file_info": {
            "cos_key": cred.cos_key,
            "file_size": validated.size,
            "file_name": file_name,
        },
    });
    if let Some(folder) = req.folder_id.filter(|f| !f.trim().is_empty()) {
        add["folder_id"] = json!(folder.trim());
    }
    let add_reply = ima::call(config, P_ADD, &add).await?;
    ensure_ok(P_ADD, &add_reply)?;
    let final_media_id = add_reply
        .pointer("/data/media_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&media_id);

    Ok(json!({
        "added": true,
        "title": file_name,
        "media_type": validated.media_type,
        "size": validated.size,
        "knowledge_base_id": kb,
        "media_id": final_media_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const PNG: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D];

    fn temp_creds(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pacgate-ima-upload-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("client_id"), "cid-upload\n").unwrap();
        std::fs::write(dir.join("api_key"), "key-upload-secret\n").unwrap();
        dir
    }

    /// The signature vector was produced by running the upstream
    /// `cos-upload.cjs` `buildAuthorization` under node with these exact inputs.
    #[test]
    fn cos_authorization_matches_the_upstream_node_script_byte_for_byte() {
        let host = cos_upload_host("ima-share-kb-1258344701", "accelerate");
        assert_eq!(host, "ima-share-kb-1258344701.cos.accelerate.myqcloud.com");
        let auth = cos_authorization(
            "AKIDtestvector",
            "secretkey-test-vector",
            "/5/YjkbAasBxV5yj26Pna9G8B/file_manager/01a2bf2e99da7c7c89e4c21c8c75a53f.png",
            7233,
            &host,
            "1798503832",
            "1798547032",
        );
        assert_eq!(
            auth,
            "q-sign-algorithm=sha1&q-ak=AKIDtestvector&q-sign-time=1798503832;1798547032\
             &q-key-time=1798503832;1798547032&q-header-list=content-length;host\
             &q-url-param-list=&q-signature=9610736ff59f72a1869ac92b12b1f95c5474e4e6"
        );
    }

    #[test]
    fn preflight_mirrors_the_bundled_script_type_and_size_rules() {
        let ok = preflight("pacgate-logo.png", PNG).unwrap();
        assert_eq!(ok.media_type, 9);
        assert_eq!(ok.content_type, "image/png");
        assert_eq!(ok.file_ext, "png");
        assert_eq!(ok.size, PNG.len());

        assert_eq!(preflight("report.PDF", b"%PDF-1.7").unwrap().media_type, 1);
        assert_eq!(preflight("memo.docx", b"PK").unwrap().media_type, 3);
        assert_eq!(preflight("notes.md", b"# x").unwrap().media_type, 7);

        // An image whose bytes do not carry the declared signature is refused.
        let bad = preflight("fake.png", b"not an image at all").unwrap_err();
        assert!(bad.to_string().contains("Image signature is invalid"), "{bad}");
        // A real PNG renamed to .jpg is a MIME/signature mismatch.
        let mismatch = preflight("logo.jpg", PNG).unwrap_err();
        assert!(mismatch.to_string().contains("does not match its actual signature"), "{mismatch}");
        // Videos and unknown extensions are refused with a reason.
        assert!(preflight("clip.mp4", b"x").unwrap_err().to_string().contains("Video files"));
        assert!(preflight("archive.exe", b"x").unwrap_err().to_string().contains("Unrecognized file extension"));
        assert!(preflight("noext", b"x").is_err());
        // Markdown caps at 10 MB in the bundled script.
        let big = vec![b'a'; 10 * MB + 1];
        let too_big = preflight("notes.md", &big).unwrap_err();
        assert!(too_big.to_string().contains("exceeds"), "{too_big}");
        assert_eq!(size_limit(9), 30 * MB);
        assert_eq!(size_limit(1), 200 * MB);
    }

    #[test]
    fn keep_both_appends_a_timestamp_before_the_extension() {
        assert_eq!(renamed_with_timestamp("report.pdf", "20261229153000"), "report_20261229153000.pdf");
        assert_eq!(renamed_with_timestamp("logo.png", "20261229153000"), "logo_20261229153000.png");
        assert_eq!(renamed_with_timestamp("noext", "20261229153000"), "noext_20261229153000");
    }

    // ── Mock servers ────────────────────────────────────────────────────────

    /// Read one HTTP/1.1 request (headers + exact content-length body) and
    /// reply with a JSON body on a fresh connection.
    fn read_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let header_end;
        loop {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return (String::from_utf8_lossy(&buf).to_string(), Vec::new());
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let len = head
            .lines()
            .find_map(|l| {
                let lower = l.to_ascii_lowercase();
                lower
                    .strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        while buf.len() < header_end + len {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let body = buf[header_end..buf.len().min(header_end + len)].to_vec();
        (head, body)
    }

    fn respond_json(stream: &mut std::net::TcpStream, body: &str) {
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    }

    struct MockIma {
        base_url: String,
        requests: Arc<Mutex<Vec<(String, Value)>>>,
    }

    /// Mock IMA OpenAPI: `repeated` drives check_repeated_names, `create_code`
    /// drives create_media's business code. Records every (api_path, body).
    fn spawn_mock_ima(repeated: bool, create_code: i64) -> MockIma {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (head, body) = read_request(&mut stream);
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .trim_start_matches('/')
                    .to_string();
                let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let reply = match path.as_str() {
                    "openapi/wiki/v1/check_repeated_names" => json!({
                        "code": 0, "msg": "success",
                        "data": { "results": [{ "name": "x", "is_repeated": repeated }] }
                    }),
                    "openapi/wiki/v1/create_media" if create_code != 0 => json!({
                        "code": create_code, "msg": "知识库不存在或无权写入。"
                    }),
                    "openapi/wiki/v1/create_media" => json!({
                        "code": 0, "msg": "success",
                        "data": {
                            "media_id": "img_mock_1",
                            "cos_credential": {
                                "token": "tmp-token-value",
                                "secret_id": "AKIDmock",
                                "secret_key": "mock-secret-key",
                                "start_time": "1000",
                                "expired_time": "2000",
                                "appid": "1",
                                "bucket_name": "mock-bucket",
                                "region": "accelerate",
                                "custom_domain": "",
                                "cos_key": "5/path/logo.png"
                            }
                        }
                    }),
                    "openapi/wiki/v1/add_knowledge" => json!({
                        "code": 0, "msg": "success", "data": { "media_id": "img_mock_1" }
                    }),
                    _ => json!({"code": -100, "msg": "unexpected path"}),
                };
                seen.lock().unwrap().push((path, parsed));
                respond_json(&mut stream, &reply.to_string());
            }
        });
        MockIma { base_url: format!("http://127.0.0.1:{port}"), requests }
    }

    /// (request head, raw body) captured by the mock COS server.
    type CosRequests = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    struct MockCos {
        origin: String,
        requests: CosRequests,
    }

    fn spawn_mock_cos(status_line: &'static str) -> MockCos {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests: CosRequests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (head, body) = read_request(&mut stream);
                let ok = status_line.starts_with("200");
                seen.lock().unwrap().push((head, body));
                let resp = if ok {
                    "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                } else {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 19\r\nConnection: close\r\n\r\n<Error>AccessDenied</Error>"
                        .to_string()
                };
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        MockCos { origin: format!("http://127.0.0.1:{port}"), requests }
    }

    fn lower_headers(head: &str) -> String {
        head.to_ascii_lowercase()
    }

    #[tokio::test]
    async fn upload_runs_the_four_step_gate_and_never_sends_ima_credentials_to_cos() {
        let creds = temp_creds("ok");
        let ima_mock = spawn_mock_ima(false, 0);
        let cos_mock = spawn_mock_cos("200 OK");
        let config = ImaConfig::new(&creds)
            .with_base_url(&ima_mock.base_url)
            .with_cos_endpoint(&cos_mock.origin);
        let bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];

        let result = upload_bytes(
            &config,
            &UploadRequest {
                knowledge_base_id: "kb_1",
                folder_id: Some("folder_9"),
                file_name: "pacgate-logo.png",
                bytes: &bytes,
                keep_both: false,
            },
        )
        .await
        .expect("mock upload succeeds");
        assert_eq!(result["added"], json!(true));
        assert_eq!(result["title"], json!("pacgate-logo.png"));
        assert_eq!(result["media_type"], json!(9));
        assert_eq!(result["media_id"], json!("img_mock_1"));

        // IMA was called in gate order with the documented bodies.
        let calls = ima_mock.requests.lock().unwrap().clone();
        let paths: Vec<&str> = calls.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "openapi/wiki/v1/check_repeated_names",
                "openapi/wiki/v1/create_media",
                "openapi/wiki/v1/add_knowledge",
            ]
        );
        assert_eq!(
            calls[0].1,
            json!({"params":[{"name":"pacgate-logo.png","media_type":9}],"knowledge_base_id":"kb_1","folder_id":"folder_9"})
        );
        assert_eq!(
            calls[1].1,
            json!({"file_name":"pacgate-logo.png","file_size":12,"content_type":"image/png","knowledge_base_id":"kb_1","file_ext":"png"})
        );
        // title is the file name verbatim and file_info echoes cos_key/size/name.
        assert_eq!(
            calls[2].1,
            json!({
                "media_type": 9, "media_id": "img_mock_1", "title": "pacgate-logo.png",
                "knowledge_base_id": "kb_1",
                "file_info": {"cos_key": "5/path/logo.png", "file_size": 12, "file_name": "pacgate-logo.png"},
                "folder_id": "folder_9"
            })
        );

        // COS received the original bytes, signed with the temporary credential.
        let cos_calls = cos_mock.requests.lock().unwrap().clone();
        assert_eq!(cos_calls.len(), 1);
        let (head, body) = &cos_calls[0];
        assert_eq!(body, &bytes, "COS must receive the original bytes untouched");
        let lower = lower_headers(head);
        assert!(head.starts_with("PUT /5/path/logo.png "), "request line: {}", &head[..head.len().min(60)]);
        assert!(lower.contains("x-cos-security-token: tmp-token-value"), "{lower}");
        assert!(lower.contains("content-type: image/png"), "{lower}");
        assert!(lower.contains("authorization: q-sign-algorithm=sha1&q-ak=akidmock&"), "{lower}");
        assert!(lower.contains("&q-header-list=content-length;host&q-url-param-list=&q-signature="), "{lower}");
        // The user's IMA API key / client id never leave ima.qq.com.
        assert!(!lower.contains("key-upload-secret"), "IMA api key leaked to COS: {lower}");
        assert!(!lower.contains("cid-upload"), "IMA client id leaked to COS: {lower}");
        assert!(!lower.contains("ima-openapi"), "IMA headers leaked to COS: {lower}");

        std::fs::remove_dir_all(&creds).ok();
    }

    #[tokio::test]
    async fn a_repeated_name_stops_before_create_media_until_the_user_keeps_both() {
        let creds = temp_creds("dup");
        let ima_mock = spawn_mock_ima(true, 0);
        let cos_mock = spawn_mock_cos("200 OK");
        let config = ImaConfig::new(&creds)
            .with_base_url(&ima_mock.base_url)
            .with_cos_endpoint(&cos_mock.origin);

        let refused = upload_bytes(
            &config,
            &UploadRequest {
                knowledge_base_id: "kb_1",
                folder_id: None,
                file_name: "pacgate-logo.png",
                bytes: PNG,
                keep_both: false,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(refused, UploadError::Conflict(_)), "{refused:?}");
        assert!(refused.to_string().contains("keep_both=true"), "{refused}");
        assert_eq!(
            ima_mock.requests.lock().unwrap().len(),
            1,
            "nothing beyond the name check may run for a repeated name"
        );
        assert!(cos_mock.requests.lock().unwrap().is_empty());

        // keep_both=true: the guide's remedy - append _YYYYMMDDHHmmss, keep the extension.
        let kept = upload_bytes(
            &config,
            &UploadRequest {
                knowledge_base_id: "kb_1",
                folder_id: None,
                file_name: "pacgate-logo.png",
                bytes: PNG,
                keep_both: true,
            },
        )
        .await
        .expect("keep_both upload succeeds");
        let title = kept["title"].as_str().unwrap();
        let matched = title.len() == "pacgate-logo_".len() + 14 + ".png".len()
            && title.starts_with("pacgate-logo_")
            && title.ends_with(".png")
            && title["pacgate-logo_".len()..title.len() - 4].chars().all(|c| c.is_ascii_digit());
        assert!(matched, "title {title:?} must be pacgate-logo_<14 digits>.png");
        let calls = ima_mock.requests.lock().unwrap().clone();
        let add = calls.last().unwrap();
        assert_eq!(add.0, "openapi/wiki/v1/add_knowledge");
        assert_eq!(add.1["title"], json!(title));
        assert_eq!(add.1["file_info"]["file_name"], json!(title));

        std::fs::remove_dir_all(&creds).ok();
    }

    #[tokio::test]
    async fn a_failed_ima_step_or_cos_put_stops_before_add_knowledge() {
        // create_media refuses: no COS PUT, no add_knowledge.
        let creds = temp_creds("biz");
        let ima_mock = spawn_mock_ima(false, 220004);
        let cos_mock = spawn_mock_cos("200 OK");
        let config = ImaConfig::new(&creds)
            .with_base_url(&ima_mock.base_url)
            .with_cos_endpoint(&cos_mock.origin);
        let err = upload_bytes(
            &config,
            &UploadRequest {
                knowledge_base_id: "kb_1",
                folder_id: None,
                file_name: "pacgate-logo.png",
                bytes: PNG,
                keep_both: false,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            UploadError::ImaCode {
                path: "openapi/wiki/v1/create_media".to_string(),
                code: 220004,
                msg: "知识库不存在或无权写入。".to_string(),
            }
        );
        assert!(cos_mock.requests.lock().unwrap().is_empty(), "no bytes may be sent after a refused create_media");
        let paths: Vec<String> = ima_mock.requests.lock().unwrap().iter().map(|(p, _)| p.clone()).collect();
        assert!(!paths.iter().any(|p| p.ends_with("add_knowledge")));

        // COS refuses: add_knowledge must not run, and the error must not echo secrets.
        let creds2 = temp_creds("cos");
        let ima_mock2 = spawn_mock_ima(false, 0);
        let cos_mock2 = spawn_mock_cos("403 Forbidden");
        let config2 = ImaConfig::new(&creds2)
            .with_base_url(&ima_mock2.base_url)
            .with_cos_endpoint(&cos_mock2.origin);
        let err = upload_bytes(
            &config2,
            &UploadRequest {
                knowledge_base_id: "kb_1",
                folder_id: None,
                file_name: "pacgate-logo.png",
                bytes: PNG,
                keep_both: false,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, UploadError::Cos(403, _)), "{err:?}");
        let text = err.to_string();
        assert!(!text.contains("mock-secret-key") && !text.contains("tmp-token-value"), "{text}");
        let paths2: Vec<String> = ima_mock2.requests.lock().unwrap().iter().map(|(p, _)| p.clone()).collect();
        assert_eq!(
            paths2,
            vec!["openapi/wiki/v1/check_repeated_names", "openapi/wiki/v1/create_media"],
            "add_knowledge must not be called when the COS upload failed"
        );

        std::fs::remove_dir_all(&creds).ok();
        std::fs::remove_dir_all(&creds2).ok();
    }

    #[tokio::test]
    async fn preflight_refusals_never_touch_the_network() {
        let creds = temp_creds("pre");
        let ima_mock = spawn_mock_ima(false, 0);
        let cos_mock = spawn_mock_cos("200 OK");
        let config = ImaConfig::new(&creds)
            .with_base_url(&ima_mock.base_url)
            .with_cos_endpoint(&cos_mock.origin);
        let err = upload_bytes(
            &config,
            &UploadRequest {
                knowledge_base_id: "kb_1",
                folder_id: None,
                file_name: "fake.png",
                bytes: b"plain text pretending to be a png",
                keep_both: false,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, UploadError::Preflight(_)), "{err:?}");
        assert!(ima_mock.requests.lock().unwrap().is_empty());
        assert!(cos_mock.requests.lock().unwrap().is_empty());
        std::fs::remove_dir_all(&creds).ok();
    }
}

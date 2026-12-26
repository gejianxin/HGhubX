//! Boa pure-Rust JS sandbox runtime with capability-scoped Rust host primitives
//! (`host.fetch`, `host.htmlQuery`, `host.crypto`, `host.storage`, `host.info`).

use super::crypto::{run_crypto_op, CryptoVault};
use super::manifest::SourcePackage;
use super::store::SourceStore;
use boa_engine::object::ObjectInitializer;
use boa_engine::property::Attribute;
use boa_engine::{js_string, Context, JsArgs, JsResult, JsValue, NativeFunction, Source};
use dom_query::Document;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

static ACTIVE_SOURCE_EPOCH: AtomicU64 = AtomicU64::new(1);

pub(super) fn active_source_epoch() -> u64 {
    ACTIVE_SOURCE_EPOCH.load(Ordering::Acquire)
}

pub(super) fn cancel_active_source_calls() {
    ACTIVE_SOURCE_EPOCH.fetch_add(1, Ordering::AcqRel);
}

pub(super) async fn probe_http_clearance_recheck(
    _url: &str,
    _allowed_origins: &[String],
    _cookie_origins: &[String],
    _cookies: std::collections::BTreeMap<String, String>,
    _learned_ua: Option<&str>,
) -> Result<bool, String> {
    Ok(false)
}

const MAX_STACK_BYTES: usize = 512 * 1024;
const DEFAULT_TIMEOUT_SECS: u64 = 12;
const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
const MAX_HTML_RESULTS: usize = 5000;
const MAX_REDIRECTS: usize = 5;
const MAX_EPHEMERAL_KEYS: usize = 16;
const MAX_LOOP_ITERATIONS: u64 = 2_000_000;
const MAX_COOKIE_NAME_BYTES: usize = 128;
const MAX_COOKIE_VALUE_BYTES: usize = 4096;

pub(crate) fn is_valid_cookie_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_COOKIE_NAME_BYTES
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
                )
        })
}

pub(crate) fn is_valid_cookie_value(val: &str) -> bool {
    val.len() <= MAX_COOKIE_VALUE_BYTES
        && val.bytes().all(|b| b >= 0x20 && b != 0x7f && b != b';')
}

struct SandboxHost {
    media_capture: Option<crate::media_session::Capture>,
    store: Arc<SourceStore>,
    source_id: String,
    allowed_origins: Vec<String>,
    handle: tokio::runtime::Handle,
    check_only: bool,
    deadline: Instant,
    crypto_vault: CryptoVault,
}

thread_local! {
    static ACTIVE_HOST: RefCell<Option<SandboxHost>> = const { RefCell::new(None) };
}

struct HostGuard;
impl Drop for HostGuard {
    fn drop(&mut self) {
        ACTIVE_HOST.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

fn origin_string(u: &url::Url) -> String {
    u.origin().ascii_serialization()
}

fn origin_allowed(target: &url::Url, allowed: &[String]) -> bool {
    let target_origin = origin_string(target);
    allowed.iter().any(|entry| {
        url::Url::parse(entry)
            .ok()
            .is_some_and(|u| origin_string(&u).eq_ignore_ascii_case(&target_origin))
    })
}

fn is_forbidden_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "host" | "connection" | "keep-alive" | "transfer-encoding" | "upgrade" | "proxy-authorization" | "cookie"
    )
}

async fn send_host_attempt(
    method_upper: &str,
    target: &url::Url,
    headers: &HashMap<String, String>,
    body: Option<&str>,
    timeout: Duration,
    public_dns: bool,
) -> Result<reqwest::Response, (String, bool)> {
    let (pinned_url, client) = crate::net::client_for_dns(target.as_str(), public_dns)
        .await
        .map_err(|e| (e, true))?;
    let req_method = reqwest::Method::from_bytes(method_upper.as_bytes())
        .map_err(|_| ("无效的 HTTP 方法".to_string(), true))?;
    let mut req = client.request(req_method, pinned_url).timeout(timeout);
    for (k, v) in headers {
        if !is_forbidden_header(k) {
            req = req.header(k.as_str(), v.as_str());
        }
    }
    if let Some(b) = body {
        if matches!(method_upper, "POST" | "PUT" | "DELETE") {
            req = req.body(b.to_string());
        }
    }
    req.send().await.map_err(|e| {
        let pre_connect = e.is_connect();
        let msg = crate::net::err_text(&e);
        let safe_before_request = pre_connect
            || msg.contains("InvalidContentType")
            || msg.contains("corrupt message")
            || msg.contains("handshake")
            || msg.contains("DNS")
            || msg.contains("dns");
        (msg, safe_before_request)
    })
}

/// Strictly validated HTTP fetch shared by `host.fetch` and `source_import` / `source_check_update`.
pub(crate) async fn host_http_request(
    method: &str,
    raw_url: &str,
    headers: &HashMap<String, String>,
    body: Option<&str>,
    allowed_origins: Option<&[String]>,
    max_response_bytes: usize,
    timeout_secs: u64,
) -> Result<Value, String> {
    host_http_request_with_body_limit(
        method,
        raw_url,
        headers,
        body,
        allowed_origins,
        MAX_REQUEST_BODY_BYTES,
        max_response_bytes,
        timeout_secs,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn host_http_request_with_body_limit(
    method: &str,
    raw_url: &str,
    headers: &HashMap<String, String>,
    body: Option<&str>,
    allowed_origins: Option<&[String]>,
    max_request_body_bytes: usize,
    max_response_bytes: usize,
    timeout_secs: u64,
) -> Result<Value, String> {
    host_http_request_inner(
        method,
        raw_url,
        headers,
        body,
        allowed_origins,
        max_request_body_bytes,
        max_response_bytes,
        timeout_secs,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn host_http_request_inner(
    method: &str,
    raw_url: &str,
    headers: &HashMap<String, String>,
    body: Option<&str>,
    allowed_origins: Option<&[String]>,
    max_request_body_bytes: usize,
    max_response_bytes: usize,
    timeout_secs: u64,
    media_capture: Option<&crate::media_session::Capture>,
) -> Result<Value, String> {
    let method_upper = method.trim().to_ascii_uppercase();
    if !matches!(method_upper.as_str(), "GET" | "POST" | "HEAD" | "PUT" | "DELETE") {
        return Err(format!("不支持的 HTTP 方法：{method_upper}"));
    }
    if let Some(b) = body {
        if b.len() > max_request_body_bytes {
            return Err("请求体超出上限".into());
        }
    }

    let mut current = crate::network_policy::parse_target(raw_url)?;
    if current.scheme() != "https" && crate::network_policy::strict_security() {
        return Err("严格模式下仅允许 https:// 请求".into());
    }
    if let Some(origins) = allowed_origins {
        if !origin_allowed(&current, origins) {
            return Err(format!(
                "SEC_POLICY_ALLOWLIST: 目标域名未在视频源 manifest.network 白名单内：{}",
                origin_string(&current)
            ));
        }
    }

    let strict = crate::network_policy::strict_security();
    let is_idempotent = matches!(method_upper.as_str(), "GET" | "HEAD");
    let timeout = Duration::from_secs(timeout_secs.clamp(2, 20));
    let mut issued = crate::media_session::Issued::default();
    for hop in 0..=MAX_REDIRECTS {
        let host = current
            .host_str()
            .ok_or_else(|| "URL 缺少主机名".to_string())?
            .to_string();
        if current.scheme() != "https" && strict {
            return Err("严格模式下仅允许 https:// 请求".into());
        }
        let proxy_active = crate::net::proxy_active(&current);
        let use_public_dns = !proxy_active && crate::net::prefers_public_dns(&host);
        let mut resp = match send_host_attempt(
            &method_upper,
            &current,
            headers,
            body,
            timeout,
            use_public_dns,
        )
        .await
        {
            Ok(r) => {
                if use_public_dns {
                    crate::net::mark_public_dns(&host, true);
                }
                r
            }
            Err((first_err, safe_pre_connect)) => {
                if use_public_dns {
                    crate::net::mark_public_dns(&host, false);
                }
                crate::net::heal_client(&first_err);
                let can_fallback = !proxy_active
                    && crate::media_dns::eligible(&current, &first_err)
                    && (is_idempotent || safe_pre_connect);
                if can_fallback {
                    let retry_public = !use_public_dns;
                    match send_host_attempt(
                        &method_upper,
                        &current,
                        headers,
                        body,
                        timeout,
                        retry_public,
                    )
                    .await
                    {
                        Ok(r) => {
                            if retry_public {
                                crate::net::mark_public_dns(&host, true);
                            }
                            r
                        }
                        Err((retry_err, _)) => {
                            if retry_public {
                                crate::net::mark_public_dns(&host, false);
                            }
                            if retry_public && retry_err.contains("备用 DNS") {
                                return Err(first_err);
                            }
                            return Err(retry_err);
                        }
                    }
                } else {
                    return Err(first_err);
                }
            }
        };
        if media_capture.is_some() {
            issued.capture(&current, resp.headers());
        }
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECTS {
                return Err("重定向次数超出上限".into());
            }
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "重定向缺少 Location 头".to_string())?;
            let next = crate::network_policy::redirect_target(&current, loc)?;
            if let Some(origins) = allowed_origins {
                if !origin_allowed(&next, origins) {
                    return Err(format!(
                        "重定向目标不在 manifest.network 白名单内：{}",
                        origin_string(&next)
                    ));
                }
            }
            current = next;
            continue;
        }

        let mut resp_headers = serde_json::Map::new();
        for (k, v) in resp.headers() {
            let name = k.as_str().to_ascii_lowercase();
            if name == "set-cookie" {
                continue;
            }
            if let Ok(val) = v.to_str() {
                resp_headers.insert(name, json!(val));
            }
        }

        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| crate::net::err_text(&e))? {
            if bytes.len() + chunk.len() > max_response_bytes {
                return Err(format!("响应体超出上限（{} KB）", max_response_bytes / 1024));
            }
            bytes.extend_from_slice(&chunk);
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let ok = (200..300).contains(&status);
        if ok {
            if let Some(capture) = media_capture {
                capture.accept(issued);
            }
        }
        return Ok(json!({
            "ok": ok,
            "status": status,
            "url": current.as_str(),
            "headers": resp_headers,
            "text": text,
        }));
    }
    Err("重定向异常终止".into())
}

fn run_html_query(html: &str, selector: &str) -> Result<Value, String> {
    if html.len() > MAX_HTML_BYTES {
        return Err("HTML 文本超出解析上限（2 MB）".into());
    }
    if selector.trim().is_empty() || selector.len() > 256 {
        return Err("CSS 选择器无效".into());
    }
    let doc = Document::from(html);
    let mut items = Vec::new();
    for node in doc.select(selector).iter().take(MAX_HTML_RESULTS) {
        let mut attrs = serde_json::Map::new();
        if let Some(el) = node.nodes().first() {
            for attr in el.attrs() {
                attrs.insert(attr.name.local.to_string(), json!(attr.value.to_string()));
            }
        }
        items.push(json!({
            "text": node.text().to_string(),
            "html": node.inner_html().to_string(),
            "attrs": attrs,
        }));
    }
    Ok(Value::Array(items))
}

const HOST_SHIM_JS: &str = r#"
(function() {
  const raw = globalThis.__HOST_BRIDGE__;
  function unwrap(jsonStr) {
    const res = JSON.parse(jsonStr);
    if (res && res.__hostError) {
      const err = new Error(String(res.__hostError));
      err.__isHostError = true;
      throw err;
    }
    return res;
  }
  function cryptoCall(obj) {
    return unwrap(raw.crypto(JSON.stringify(obj)));
  }
  function compressReq(op, input) {
    if (typeof input === "string") return { op, text: input };
    return Object.assign({}, input || {}, { op });
  }
  function decompressReq(op, input) {
    if (typeof input === "string") return { op, b64: input };
    return Object.assign({}, input || {}, { op });
  }
  globalThis.host = Object.freeze({
    info: Object.freeze(JSON.parse(raw.infoJson)),
    auth: Object.freeze({ token: raw.authToken || null }),
    fetch(req) {
      return unwrap(raw.fetch(JSON.stringify(req || {})));
    },
    fetchAsync(req) {
      try {
        return Promise.resolve(unwrap(raw.fetch(JSON.stringify(req || {}))));
      } catch (e) {
        return Promise.reject(e);
      }
    },
    browserFetch(req) {
      const m = req && req.method ? String(req.method).trim().toUpperCase() : "GET";
      if (m !== "GET") {
        const err = new Error("browserFetch only supports GET");
        err.__isHostError = true;
        throw err;
      }
      return unwrap(raw.fetch(JSON.stringify(req || {})));
    },
    htmlQuery(html, selector) {
      return unwrap(raw.htmlQuery(String(html ?? ""), String(selector ?? "")));
    },
    crypto: Object.freeze({
      sha256Hex(text) { return cryptoCall({ op: "sha256Hex", text: String(text ?? "") }).hex; },
      md5Hex(text) { return cryptoCall({ op: "md5Hex", text: String(text ?? "") }).hex; },
      sha1Hex(text) { return cryptoCall({ op: "sha1Hex", text: String(text ?? "") }).hex; },
      sha384Hex(text) { return cryptoCall({ op: "sha384Hex", text: String(text ?? "") }).hex; },
      sha512Hex(text) { return cryptoCall({ op: "sha512Hex", text: String(text ?? "") }).hex; },
      hash(opts) { return cryptoCall(Object.assign({}, opts, { op: "hash" })); },
      hashHex(alg, data) {
        const req = typeof data === "string"
          ? { op: "hash", alg: String(alg ?? ""), text: data }
          : Object.assign({}, data, { op: "hash", alg: String(alg ?? "") });
        return cryptoCall(req).hex;
      },
      randomBytes(len) { return cryptoCall({ op: "randomBytes", len: len || 16 }); },
      base64Encode(text) { return cryptoCall({ op: "base64Encode", text: String(text ?? "") }); },
      base64Decode(b64) { return cryptoCall({ op: "base64Decode", b64: String(b64 ?? "") }).text; },
      base64ToHex(b64) { return cryptoCall({ op: "base64ToHex", b64: String(b64 ?? "") }).hex; },
      hexToBase64(hex) { return cryptoCall({ op: "hexToBase64", hex: String(hex ?? "") }); },
      utf8ToHex(text) { return cryptoCall({ op: "utf8ToHex", text: String(text ?? "") }).hex; },
      hexToUtf8(hex) { return cryptoCall({ op: "hexToUtf8", hex: String(hex ?? "") }).text; },
      ecdhP256Create() { return cryptoCall({ op: "ecdhP256Create" }); },
      ecdhP256Derive(handle, peerPubB64Url, saltB64Url, infos) {
        return cryptoCall({ op: "ecdhP256Derive", handle, peerPubB64Url, saltB64Url, infos }).keysB64;
      },
      aes256GcmEncrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aes256GcmEncrypt" })); },
      aes256GcmDecrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aes256GcmDecrypt" })); },
      aesGcmEncrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aesGcmEncrypt" })); },
      aesGcmDecrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aesGcmDecrypt" })); },
      aesCbcEncrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aesCbcEncrypt" })); },
      aesCbcDecrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aesCbcDecrypt" })); },
      aesEcbEncrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aesEcbEncrypt" })); },
      aesEcbDecrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aesEcbDecrypt" })); },
      aesCtrEncrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aesCtrEncrypt" })); },
      aesCtrDecrypt(opts) { return cryptoCall(Object.assign({}, opts, { op: "aesCtrDecrypt" })); },
      hmacSha256(opts) { return cryptoCall(Object.assign({}, opts, { op: "hmacSha256" })); },
      hmacMd5(opts) { return cryptoCall(Object.assign({}, opts, { op: "hmacMd5" })); },
      hmacSha1(opts) { return cryptoCall(Object.assign({}, opts, { op: "hmacSha1" })); },
      hmacSha512(opts) { return cryptoCall(Object.assign({}, opts, { op: "hmacSha512" })); },
      hmac(opts) { return cryptoCall(Object.assign({}, opts, { op: "hmac" })); },
      pbkdf2(opts) { return cryptoCall(Object.assign({}, opts, { op: "pbkdf2" })); },
      hkdf(opts) { return cryptoCall(Object.assign({}, opts, { op: "hkdf" })); },
      gzipCompress(input) { return cryptoCall(compressReq("gzipCompress", input)); },
      gzip(input) { return cryptoCall(compressReq("gzipCompress", input)); },
      gzipDecompress(input) { return cryptoCall(decompressReq("gzipDecompress", input)); },
      gunzip(input) { return cryptoCall(decompressReq("gzipDecompress", input)); },
      zlibDeflate(input) { return cryptoCall(compressReq("zlibDeflate", input)); },
      zlibInflate(input) { return cryptoCall(decompressReq("zlibInflate", input)); },
      deflateRaw(input) { return cryptoCall(compressReq("deflateRaw", input)); },
      inflateRaw(input) { return cryptoCall(decompressReq("inflateRaw", input)); },
    }),
    storage: Object.freeze({
      get(key) {
        const res = unwrap(raw.storageGet(String(key ?? "")));
        return res.value ?? null;
      },
      set(key, val) {
        unwrap(raw.storageSet(String(key ?? ""), val === null || val === undefined ? "" : String(val), val === null || val === undefined));
      },
    }),
  });
  delete globalThis.__HOST_BRIDGE__;
})();
"#;

/// Execute one method on a QuickJS source package in a bounded, isolated sandbox.
pub async fn invoke_source(
    store: Arc<SourceStore>,
    pkg: impl Into<Arc<SourcePackage>>,
    method: &str,
    input: Value,
    timeout_secs: Option<u64>,
) -> Result<Value, String> {
    invoke_source_with_ctx(store, pkg, method, input, None, None, timeout_secs).await
}

pub async fn invoke_source_with_ctx(
    store: Arc<SourceStore>,
    pkg: impl Into<Arc<SourcePackage>>,
    method: &str,
    input: Value,
    auth_token: Option<String>,
    base_override: Option<String>,
    timeout_secs: Option<u64>,
) -> Result<Value, String> {
    invoke_source_in_scope(
        store, pkg, method, input, Some((auth_token, base_override)), timeout_secs,
    )
    .await
}

/// A check belongs to the installed package, not the currently active line.
pub(super) async fn invoke_source_for_check(
    store: Arc<SourceStore>,
    pkg: impl Into<Arc<SourcePackage>>,
    method: &str,
    input: Value,
) -> Result<Value, String> {
    invoke_source_in_scope(store, pkg, method, input, None, Some(12)).await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn invoke_active_source_with_ctx(
    store: Arc<SourceStore>,
    pkg: Arc<SourcePackage>,
    method: &str,
    input: Value,
    auth_token: Option<String>,
    base_override: Option<String>,
    timeout_secs: Option<u64>,
    _active_epoch: u64,
) -> Result<Value, String> {
    invoke_source_with_ctx(store, pkg, method, input, auth_token, base_override, timeout_secs).await
}

pub(super) async fn invoke_source_init_ephemeral(
    store: Arc<SourceStore>,
    pkg: Arc<SourcePackage>,
    timeout_secs: Option<u64>,
) -> Result<Value, String> {
    invoke_source(store, pkg, "init", json!({}), timeout_secs).await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn invoke_source_with_fallback(
    store: Arc<SourceStore>,
    pkg: Arc<SourcePackage>,
    method: &str,
    input: Value,
    fallback_method: &str,
    fallback_input: Value,
    auth_token: Option<String>,
    base_override: Option<String>,
    timeout_secs: Option<u64>,
    _active_epoch: Option<u64>,
) -> Result<Value, String> {
    match invoke_source_with_ctx(
        store.clone(),
        pkg.clone(),
        method,
        input,
        auth_token.clone(),
        base_override.clone(),
        timeout_secs,
    )
    .await
    {
        Ok(val) => Ok(val),
        Err(_) => {
            invoke_source_with_ctx(
                store,
                pkg,
                fallback_method,
                fallback_input,
                auth_token,
                base_override,
                timeout_secs,
            )
            .await
        }
    }
}

fn js_str_arg(args: &[JsValue], idx: usize, ctx: &mut Context) -> JsResult<String> {
    Ok(args.get_or_undefined(idx).to_string(ctx)?.to_std_string_escaped())
}

fn host_fetch_fn(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let req_json = js_str_arg(args, 0, ctx)?;
    let out = ACTIVE_HOST.with(|cell| {
        let guard = cell.borrow();
        let Some(host) = guard.as_ref() else {
            return json!({ "__hostError": "宿主上下文已释放" }).to_string();
        };
        if Instant::now() >= host.deadline {
            return json!({ "__hostError": "视频源脚本执行超时，已强制中止" }).to_string();
        }
        let parsed: Value = match serde_json::from_str(&req_json) {
            Ok(v) => v,
            Err(e) => return json!({ "__hostError": format!("fetch 参数无效：{e}") }).to_string(),
        };
        let url = parsed.get("url").and_then(Value::as_str).unwrap_or("");
        let method = parsed.get("method").and_then(Value::as_str).unwrap_or("GET");
        let body = parsed.get("body").and_then(Value::as_str);
        let timeout_ms = parsed.get("timeoutMs").and_then(Value::as_u64).unwrap_or(10_000);
        let mut headers = HashMap::new();
        if let Some(obj) = parsed.get("headers").and_then(Value::as_object) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    headers.insert(k.clone(), s.to_string());
                }
            }
        }
        let request = host_http_request_inner(
            method,
            url,
            &headers,
            body,
            Some(host.allowed_origins.as_slice()),
            MAX_REQUEST_BODY_BYTES,
            MAX_RESPONSE_BYTES,
            (timeout_ms / 1000).max(2),
            host.media_capture.as_ref(),
        );
        let check_only = host.check_only;
        let deadline = host.deadline;
        let result = host.handle.block_on(async {
            if check_only {
                return tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), request)
                    .await
                    .map_err(|_| "请求超时".to_string())?;
            }
            request.await
        });
        match result {
            Ok(v) => v.to_string(),
            Err(e) => json!({ "__hostError": e }).to_string(),
        }
    });
    Ok(JsValue::from(boa_engine::JsString::from(out.as_str())))
}

fn host_html_query_fn(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let html = js_str_arg(args, 0, ctx)?;
    let selector = js_str_arg(args, 1, ctx)?;
    let out = match run_html_query(&html, &selector) {
        Ok(v) => v.to_string(),
        Err(e) => json!({ "__hostError": e }).to_string(),
    };
    Ok(JsValue::from(boa_engine::JsString::from(out.as_str())))
}

fn host_crypto_fn(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let op_json = js_str_arg(args, 0, ctx)?;
    let out = ACTIVE_HOST.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(host) = guard.as_mut() else {
            return json!({ "__hostError": "宿主上下文已释放" }).to_string();
        };
        let parsed: Value = match serde_json::from_str(&op_json) {
            Ok(v) => v,
            Err(e) => return json!({ "__hostError": format!("crypto 参数无效：{e}") }).to_string(),
        };
        match run_crypto_op(&mut host.crypto_vault, &parsed) {
            Ok(v) => v.to_string(),
            Err(e) => json!({ "__hostError": e }).to_string(),
        }
    });
    Ok(JsValue::from(boa_engine::JsString::from(out.as_str())))
}

fn host_storage_get_fn(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = js_str_arg(args, 0, ctx)?;
    let out = ACTIVE_HOST.with(|cell| {
        let guard = cell.borrow();
        let Some(host) = guard.as_ref() else {
            return json!({ "__hostError": "宿主上下文已释放" }).to_string();
        };
        let val = host.store.kv_get(&host.source_id, &key);
        json!({ "value": val }).to_string()
    });
    Ok(JsValue::from(boa_engine::JsString::from(out.as_str())))
}

fn host_storage_set_fn(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = js_str_arg(args, 0, ctx)?;
    let val = js_str_arg(args, 1, ctx)?;
    let clear = args.get_or_undefined(2).to_boolean();
    let out = ACTIVE_HOST.with(|cell| {
        let guard = cell.borrow();
        let Some(host) = guard.as_ref() else {
            return json!({ "__hostError": "宿主上下文已释放" }).to_string();
        };
        match host.store.kv_set(&host.source_id, &key, (!clear).then_some(val)) {
            Ok(()) => json!({ "ok": true }).to_string(),
            Err(e) => json!({ "__hostError": e }).to_string(),
        }
    });
    Ok(JsValue::from(boa_engine::JsString::from(out.as_str())))
}

async fn invoke_source_in_scope(
    store: Arc<SourceStore>,
    pkg: impl Into<Arc<SourcePackage>>,
    method: &str,
    input: Value,
    line_context: Option<(Option<String>, Option<String>)>,
    timeout_secs: Option<u64>,
) -> Result<Value, String> {
    let pkg: Arc<SourcePackage> = pkg.into();
    let method_owned = method.to_string();
    let input_json = serde_json::to_string(&input).map_err(|e| format!("序列化输入失败：{e}"))?;
    let handle = tokio::runtime::Handle::current();
    let timeout = timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).clamp(1, 20);
    let media_capture = if method == "playback" && line_context.is_some() {
        crate::media_session::Capture::current()
    } else {
        None
    };

    tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + Duration::from_secs(timeout);
        let mut allowed_origins = pkg.manifest.network.origins.clone();
        allowed_origins.extend(pkg.manifest.network.publish_origins.clone());
        let check_only = line_context.is_none();
        let (auth_token, active_line) = match line_context {
            Some((auth_token, base_override)) => {
                allowed_origins.extend(crate::lines::trusted_mirrors_snapshot());
                let active_line = base_override.unwrap_or_else(crate::net::base);
                if pkg.manifest.capabilities.lines
                    && !active_line.is_empty()
                    && !allowed_origins.iter().any(|o| o.eq_ignore_ascii_case(&active_line))
                {
                    allowed_origins.push(active_line.clone());
                }
                (auth_token, active_line)
            }
            None => (None, String::new()),
        };
        let base_url = if !active_line.is_empty()
            && url::Url::parse(&active_line)
                .ok()
                .is_some_and(|u| origin_allowed(&u, &allowed_origins))
        {
            active_line
        } else {
            pkg.manifest
                .network
                .origins
                .first()
                .cloned()
                .unwrap_or_default()
        };

        let info_json = json!({
            "sourceId": pkg.manifest.id,
            "name": pkg.manifest.name,
            "version": pkg.manifest.version,
            "baseUrl": base_url,
            "origins": pkg.manifest.network.origins,
            "mediaOrigins": pkg.manifest.network.media_origins,
            "publishOrigins": pkg.manifest.network.publish_origins,
            "networkMode": if pkg.manifest.network.is_browser_mode() { "browser" } else { "direct" },
            "limits": {
                "maxHtmlBytes": MAX_HTML_BYTES,
                "maxResponseBytes": MAX_RESPONSE_BYTES,
                "timeoutMs": timeout * 1000,
            }
        })
        .to_string();

        ACTIVE_HOST.with(|cell| {
            *cell.borrow_mut() = Some(SandboxHost {
                media_capture,
                store,
                source_id: pkg.manifest.id.clone(),
                allowed_origins,
                handle,
                check_only,
                deadline,
                crypto_vault: CryptoVault::new(),
            });
        });
        let _guard = HostGuard;

        let mut ctx = Context::default();
        ctx.runtime_limits_mut().set_stack_size_limit(MAX_STACK_BYTES);
        ctx.runtime_limits_mut().set_loop_iteration_limit(MAX_LOOP_ITERATIONS);

        let bridge = ObjectInitializer::new(&mut ctx)
            .property(
                js_string!("infoJson"),
                boa_engine::JsString::from(info_json.as_str()),
                Attribute::READONLY,
            )
            .property(
                js_string!("authToken"),
                boa_engine::JsString::from(auth_token.unwrap_or_default().as_str()),
                Attribute::READONLY,
            )
            .function(NativeFunction::from_fn_ptr(host_fetch_fn), js_string!("fetch"), 1)
            .function(NativeFunction::from_fn_ptr(host_html_query_fn), js_string!("htmlQuery"), 2)
            .function(NativeFunction::from_fn_ptr(host_crypto_fn), js_string!("crypto"), 1)
            .function(NativeFunction::from_fn_ptr(host_storage_get_fn), js_string!("storageGet"), 1)
            .function(NativeFunction::from_fn_ptr(host_storage_set_fn), js_string!("storageSet"), 3)
            .build();

        ctx.register_global_property(js_string!("__HOST_BRIDGE__"), bridge, Attribute::all())
            .map_err(|e| format!("注入宿主桥接失败：{e}"))?;

        ctx.eval(Source::from_bytes(HOST_SHIM_JS.as_bytes()))
            .map_err(|e| format!("初始化宿主桥接脚本失败：{e}"))?;

        let wrapped = format!(
            "const __mod = {{ exports: {{}} }};\n(function(module, exports, host) {{\n{}\n}})(__mod, __mod.exports, globalThis.host);\nglobalThis.__SOURCE__ = (__mod.exports && Object.keys(__mod.exports).length) ? __mod.exports : (globalThis.source || __mod.exports);\n",
            pkg.code
        );
        ctx.eval(Source::from_bytes(wrapped.as_bytes()))
            .map_err(|e| format!("加载视频源脚本失败：{e}"))?;

        ctx.register_global_property(
            js_string!("__CALL_METHOD__"),
            boa_engine::JsString::from(method_owned.as_str()),
            Attribute::all(),
        )
        .map_err(|e| format!("写入方法名失败：{e}"))?;
        ctx.register_global_property(
            js_string!("__CALL_INPUT__"),
            boa_engine::JsString::from(input_json.as_str()),
            Attribute::all(),
        )
        .map_err(|e| format!("写入方法参数失败：{e}"))?;

        let invoke_script = r#"
            (function() {
              const src = globalThis.__SOURCE__;
              if (!src || typeof src !== "object") {
                throw new Error("视频源未导出有效对象（module.exports）");
              }
              const method = globalThis.__CALL_METHOD__;
              const fn = src[method];
              if (typeof fn !== "function") {
                if (method === "init") return JSON.stringify({ ok: true });
                return JSON.stringify({ __unsupported: true, method });
              }
              const input = JSON.parse(globalThis.__CALL_INPUT__);
              try {
                const out = fn.call(src, input, globalThis.host);
                return JSON.stringify(out === undefined ? null : out);
              } catch (err) {
                const msg = err && typeof err === "object" && "message" in err
                  ? String(err.message ?? "")
                  : String(err ?? "");
                const trimmed = msg.trim();
                const status = err && typeof err === "object" && "status" in err
                  ? Number(err.status)
                  : NaN;
                if (trimmed === "401" || status === 401 || /^HTTP 401\b/.test(trimmed)) {
                  return JSON.stringify({ __authError: 401 });
                }
                if (/^HTTP \d{3}\b/.test(trimmed)) {
                  return JSON.stringify({ __httpError: trimmed });
                }
                if (err && typeof err === "object" && err.__isHostError) {
                  return JSON.stringify({ __hostError: trimmed });
                }
                const name = err && typeof err === "object" && "name" in err && err.name && err.name !== "Error"
                  ? String(err.name) + ": "
                  : "";
                return JSON.stringify({ __sourceError: (name + trimmed).trim() || "未知脚本异常" });
              }
            })()
        "#;

        let val = ctx.eval(Source::from_bytes(invoke_script.as_bytes())).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("RuntimeLimit") || msg.contains("Maximum loop") {
                "SRC_TIMEOUT: 视频源脚本执行超时，已强制中止".to_string()
            } else {
                let first_line = msg.lines().next().unwrap_or(&msg).trim();
                format!("视频源执行失败：{first_line}")
            }
        })?;

        let result_json = val
            .as_string()
            .map(|s| s.to_std_string_escaped())
            .ok_or_else(|| "视频源返回类型无效".to_string())?;

        let parsed: Value = serde_json::from_str(&result_json)
            .map_err(|e| format!("视频源返回 JSON 无效：{e}"))?;
        if parsed.get("__authError").and_then(Value::as_u64) == Some(401) {
            return Err("401".to_string());
        }
        if let Some(http_err) = parsed.get("__httpError").and_then(Value::as_str) {
            return Err(http_err.to_string());
        }
        if let Some(host_err) = parsed.get("__hostError").and_then(Value::as_str) {
            return Err(host_err.to_string());
        }
        if let Some(source_err) = parsed.get("__sourceError").and_then(Value::as_str) {
            return Err(format!("视频源执行失败：{source_err}"));
        }
        if parsed.get("__unsupported").and_then(Value::as_bool) == Some(true) {
            return Err(format!(
                "当前视频源未实现该方法：{}",
                parsed.get("method").and_then(Value::as_str).unwrap_or("unknown")
            ));
        }
        Ok(parsed)
    })
    .await
    .map_err(|e| format!("视频源沙箱线程异常：{e}"))?
}

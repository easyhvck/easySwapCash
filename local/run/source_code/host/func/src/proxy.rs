use crate::db::HostDb;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{HeaderName, HeaderValue};
use axum::http::{header, Method, Request, Response, StatusCode};
use axum::response::IntoResponse;
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use reqwest::redirect::Policy;
use reqwest::Client;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::sync::RwLock;

const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_REMOTE_RESP_BYTES: usize = 8 * 1024 * 1024;

const SECURITY_HEADERS: [(HeaderName, HeaderValue); 6] = [
    (
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    ),
    (
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    ),
    (
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    ),
    (
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin-allow-popups"),
    ),
    (
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), geolocation=(), microphone=()"),
    ),
    (
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static("object-src 'none'; base-uri 'none'; frame-ancestors *"),
    ),
];

#[derive(Clone)]
pub struct ProxyState {
    pub sandbox_sock: PathBuf,
    pub db: HostDb,
    pub allowed_hosts: Arc<Vec<String>>,
    pub remote_mode: bool,
    pub local_port: u16,
    pub remote_target: Arc<RwLock<Option<String>>>,
    pub remote_client: Client,
}

pub fn build_remote_http_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(180))
        .build()
        .unwrap_or_else(|_| Client::new())
}

pub fn should_proxy_to_remote(path: &str, remote_mode: bool) -> bool {
    if remote_mode {
        return false;
    }
    path.starts_with("/api/") && path != "/api/deploy" && !path.starts_with("/api/deploy/")
}

pub fn is_allowed_origin(origin: &str, allowed_hosts: &[String]) -> bool {
    let Ok(parsed) = url::Url::parse(origin.trim()) else {
        return false;
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
        return true;
    }
    let host_lc = host.to_ascii_lowercase();
    let host_port = parsed
        .port()
        .map(|p| format!("{host_lc}:{p}"))
        .unwrap_or_else(|| host_lc.clone());
    allowed_hosts
        .iter()
        .any(|h| h == &host_lc || h == &host_port)
}

fn is_allowed_loopback_origin(origin: &str) -> bool {
    let Ok(parsed) = url::Url::parse(origin.trim()) else {
        return false;
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

fn apply_security_and_cors_headers(resp: &mut Response<Body>, request_origin: Option<&HeaderValue>) {
    let headers = resp.headers_mut();
    for (name, value) in &SECURITY_HEADERS {
        headers.insert(name.clone(), value.clone());
    }
    match request_origin.and_then(|v| v.to_str().ok()) {
        Some(origin_str) if is_allowed_loopback_origin(origin_str) => {
            if let Ok(val) = HeaderValue::from_str(origin_str.trim()) {
                headers.insert(HeaderName::from_static("access-control-allow-origin"), val);
                headers.insert(header::VARY, HeaderValue::from_static("Origin"));
            }
        }
        Some(_) => {
            headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        }
        None => {
            headers.insert(
                HeaderName::from_static("access-control-allow-origin"),
                HeaderValue::from_static("*"),
            );
        }
    }
    headers.insert(
        HeaderName::from_static("access-control-allow-methods"),
        HeaderValue::from_static("GET, POST, PUT, DELETE, OPTIONS"),
    );
    headers.insert(
        HeaderName::from_static("access-control-allow-headers"),
        HeaderValue::from_static("Content-Type, Authorization"),
    );
}

fn json_error_response(
    status: StatusCode,
    msg: &str,
    request_origin: Option<&HeaderValue>,
) -> Response<Body> {
    let body = serde_json::json!({ "success": false, "error": msg }).to_string();
    let mut resp = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|_| status.into_response());
    apply_security_and_cors_headers(&mut resp, request_origin);
    resp
}

fn is_link_local_or_metadata_host(host: &str) -> bool {
    let trimmed = host.trim_matches(['[', ']']);
    let Ok(ip) = trimmed.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(v4) => v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast(),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_unspecified() || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

pub fn validate_remote_base_url(base: &str, local_port: u16) -> Result<String, String> {
    let trimmed = base.trim().trim_end_matches('/');
    let parsed = url::Url::parse(trimmed).map_err(|_| format!("发布服务器地址格式无效: {trimmed}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("发布服务器仅支持 http/https: {trimmed}"));
    }
    let Some(host) = parsed.host_str() else {
        return Err(format!("发布服务器地址缺少主机名: {trimmed}"));
    };
    if is_link_local_or_metadata_host(host) {
        return Err(format!("拒绝连接非法链路本地/元数据地址: {host}"));
    }
    let target_port = parsed.port_or_known_default().unwrap_or(80);
    if matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") && target_port == local_port {
        return Err("发布服务器地址不能指向本地管理端自身端口，请检查「线上发布」主机配置".into());
    }
    Ok(trimmed.to_string())
}

async fn forward_to_remote(
    state: &ProxyState,
    method: Method,
    path_and_query: &str,
    req_headers: &axum::http::HeaderMap,
    body: axum::body::Bytes,
    origin: Option<&HeaderValue>,
) -> Response<Body> {
    let host_ok = req_headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|h| !h.is_empty() && state.allowed_hosts.iter().any(|allowed| allowed == &h));
    if !host_ok {
        return json_error_response(StatusCode::FORBIDDEN, "Forbidden Host", origin);
    }

    if method == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_security_and_cors_headers(&mut resp, origin);
        return resp;
    }

    let raw_target = {
        let guard = state.remote_target.read().await;
        guard.clone()
    };
    let Some(target) = raw_target else {
        return json_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "尚未配置发布服务器，请先前往「线上发布」填写发布机并点击「一键编译并发布」",
            origin,
        );
    };

    let base = match validate_remote_base_url(&target, state.local_port) {
        Ok(b) => b,
        Err(msg) => return json_error_response(StatusCode::BAD_GATEWAY, &msg, origin),
    };
    let full_url = format!("{base}{path_and_query}");

    let req_method = match reqwest::Method::from_bytes(method.as_str().as_bytes()) {
        Ok(m) => m,
        Err(_) => return json_error_response(StatusCode::METHOD_NOT_ALLOWED, "不支持的请求方法", origin),
    };
    let mut builder = state.remote_client.request(req_method, &full_url);
    for name in [header::CONTENT_TYPE, header::ACCEPT, header::AUTHORIZATION] {
        if let Some(val) = req_headers.get(&name).and_then(|v| v.to_str().ok()) {
            builder = builder.header(name.as_str(), val);
        }
    }
    if !body.is_empty() {
        builder = builder.body(body);
    }

    let mut upstream = match builder.send().await {
        Ok(r) => r,
        Err(e) => {
            let msg = if e.is_connect() {
                format!("无法连接发布服务器 ({base})，请前往「线上发布」确认服务已启动")
            } else if e.is_timeout() {
                format!("请求发布服务器超时 ({base})")
            } else {
                format!("请求发布服务器失败 ({base})")
            };
            eprintln!("✗ [local-host] 转发至发布服务器 {full_url} 失败: {e}");
            return json_error_response(StatusCode::BAD_GATEWAY, &msg, origin);
        }
    };

    let status_u16 = upstream.status().as_u16();
    if (300..400).contains(&status_u16) {
        return json_error_response(
            StatusCode::BAD_GATEWAY,
            &format!("已拦截发布服务器非预期重定向响应 (HTTP {status_u16})"),
            origin,
        );
    }
    if let Some(len) = upstream.content_length() {
        if usize::try_from(len).unwrap_or(usize::MAX) > MAX_REMOTE_RESP_BYTES {
            return json_error_response(
                StatusCode::BAD_GATEWAY,
                "发布服务器响应体积超过 8 MiB 安全上限",
                origin,
            );
        }
    }

    let content_type = upstream.headers().get(header::CONTENT_TYPE).cloned();
    let cache_control = upstream.headers().get(header::CACHE_CONTROL).cloned();

    let mut buf = Vec::new();
    loop {
        match upstream.chunk().await {
            Ok(Some(chunk)) => {
                if buf.len().saturating_add(chunk.len()) > MAX_REMOTE_RESP_BYTES {
                    return json_error_response(
                        StatusCode::BAD_GATEWAY,
                        "发布服务器响应体积超过 8 MiB 安全上限",
                        origin,
                    );
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => {
                eprintln!("✗ [local-host] 读取发布服务器响应失败 ({full_url}): {e}");
                return json_error_response(
                    StatusCode::BAD_GATEWAY,
                    "读取发布服务器响应失败",
                    origin,
                );
            }
        }
    }

    let status = StatusCode::from_u16(status_u16).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut resp_builder = Response::builder().status(status);
    if let Some(ct) = content_type {
        resp_builder = resp_builder.header(header::CONTENT_TYPE, ct);
    }
    if let Some(cc) = cache_control {
        resp_builder = resp_builder.header(header::CACHE_CONTROL, cc);
    }
    let mut resp = resp_builder
        .body(Body::from(buf))
        .unwrap_or_else(|_| status.into_response());
    apply_security_and_cors_headers(&mut resp, origin);
    resp
}

pub async fn forward_to_sandbox(
    State(state): State<ProxyState>,
    req: Request<Body>,
) -> Response<Body> {
    let origin = req.headers().get(header::ORIGIN).cloned();
    let is_api = req.uri().path().starts_with("/api/");

    // 对所有 /api/* 请求与状态变更请求校验 Origin：
    // 允许本机任意端口（支持同机工作台/iframe 联调），拒绝任意外部网页跨源读写或读取助记词
    if (is_api || matches!(*req.method(), Method::POST | Method::PUT | Method::DELETE | Method::PATCH))
        && *req.method() != Method::OPTIONS
    {
        if let Some(origin_val) = origin.as_ref() {
            let Ok(origin_str) = origin_val.to_str() else {
                state
                    .db
                    .record_audit("ORIGIN_BLOCKED", "invalid non-utf8 origin header")
                    .await;
                return json_error_response(
                    StatusCode::FORBIDDEN,
                    "非法的 Origin 请求头",
                    origin.as_ref(),
                );
            };
            if !is_allowed_origin(origin_str, &state.allowed_hosts) {
                state
                    .db
                    .record_audit("ORIGIN_BLOCKED", &format!("origin={origin_str}"))
                    .await;
                return json_error_response(
                    StatusCode::FORBIDDEN,
                    "禁止未授权 Origin 访问敏感接口",
                    origin.as_ref(),
                );
            }
        }
    }

    let (mut parts, body) = req.into_parts();
    let collected = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return json_error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "请求体超过大小限制",
                origin.as_ref(),
            );
        }
    };

    // 本地管理模式：除 /api/deploy/* 留在本地外，其余全部 /api/* 业务接口统一转发至发布服务器
    if should_proxy_to_remote(parts.uri.path(), state.remote_mode) {
        let pq = parts
            .uri
            .path_and_query()
            .map_or_else(|| parts.uri.path().to_string(), |v| v.as_str().to_string());
        return forward_to_remote(
            &state,
            parts.method,
            &pq,
            &parts.headers,
            collected,
            origin.as_ref(),
        )
        .await;
    }

    let stream = match UnixStream::connect(&state.sandbox_sock).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("✗ [local-host] 无法连接 sandbox.sock: {e}");
            return json_error_response(
                StatusCode::BAD_GATEWAY,
                "沙箱服务尚未就绪",
                origin.as_ref(),
            );
        }
    };

    let io = TokioIo::new(stream);
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(io).await {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("✗ [local-host] sandbox HTTP/1 握手失败: {e}");
            return json_error_response(
                StatusCode::BAD_GATEWAY,
                "沙箱通信通道异常",
                origin.as_ref(),
            );
        }
    };
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            eprintln!("✗ [local-host] sandbox UDS 连接中断: {e}");
        }
    });

    parts.version = hyper::Version::HTTP_11;
    let out_req = Request::from_parts(parts, http_body_util::Full::new(collected));
    match sender.send_request(out_req).await {
        Ok(resp) => {
            let (resp_parts, resp_body) = resp.into_parts();
            let bytes = match resp_body.collect().await {
                Ok(c) => c.to_bytes(),
                Err(_) => {
                    return json_error_response(
                        StatusCode::BAD_GATEWAY,
                        "读取沙箱响应失败",
                        origin.as_ref(),
                    );
                }
            };
            Response::from_parts(resp_parts, Body::from(bytes))
        }
        Err(e) => {
            eprintln!("✗ [local-host] 转发至沙箱失败: {e}");
            json_error_response(StatusCode::BAD_GATEWAY, "转发至沙箱失败", origin.as_ref())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_allowed_origin, should_proxy_to_remote, validate_remote_base_url};

    #[test]
    fn allows_loopback_and_whitelisted_origins_and_blocks_external_origins() {
        let allowed = vec!["192.168.1.10:3000".to_string(), "192.168.1.10".to_string()];
        assert!(is_allowed_origin("http://127.0.0.1:9016", &allowed));
        assert!(is_allowed_origin("http://localhost:3000", &allowed));
        assert!(is_allowed_origin("https://[::1]:8443", &allowed));
        assert!(is_allowed_origin("http://192.168.1.10:3000", &allowed));
        assert!(!is_allowed_origin("https://evil.example.com", &allowed));
        assert!(!is_allowed_origin("http://127.0.0.1.evil.com", &allowed));
        assert!(!is_allowed_origin("javascript:alert(1)", &allowed));
    }

    #[test]
    fn routes_only_non_deploy_apis_to_remote_in_local_mode() {
        assert!(should_proxy_to_remote("/api/node/status", false));
        assert!(should_proxy_to_remote("/api/projects", false));
        assert!(should_proxy_to_remote("/api/vault/status", false));
        assert!(!should_proxy_to_remote("/api/deploy/status", false));
        assert!(!should_proxy_to_remote("/api/deploy/deploy", false));
        assert!(!should_proxy_to_remote("/api/deploy", false));
        assert!(!should_proxy_to_remote("/health", false));
        assert!(!should_proxy_to_remote("/", false));
        // 远端模式绝不二次转发
        assert!(!should_proxy_to_remote("/api/node/status", true));
        assert!(!should_proxy_to_remote("/api/projects", true));
    }

    #[test]
    fn validates_remote_target_and_blocks_self_loop_and_metadata() {
        assert_eq!(
            validate_remote_base_url("http://192.168.1.10:3000/", 9016).as_deref(),
            Ok("http://192.168.1.10:3000")
        );
        assert!(validate_remote_base_url("http://127.0.0.1:9016", 9016).is_err());
        assert!(validate_remote_base_url("http://localhost:9016", 9016).is_err());
        assert!(validate_remote_base_url("http://169.254.169.254:80", 9016).is_err());
        assert!(validate_remote_base_url("http://0.0.0.0:3000", 9016).is_err());
        assert!(validate_remote_base_url("ftp://192.168.1.10:21", 9016).is_err());
    }
}

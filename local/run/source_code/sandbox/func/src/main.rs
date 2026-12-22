use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::header::{HeaderName, HeaderValue};
use axum::http::{header, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use easyswapcash_local_shared::{
    AddEgressDomainReq, ApiEnvelope, CreateCleanWalletsReq, CreateProjectReq, HostRpcReq,
    HostRpcResp, SaveDeployHostsReq, SetUiPrefReq, SetUsdtAddressReq, SplitTransferReq,
    StartSwapReq, SwitchNodeReq, TradeWalletReq, UpdateWalletReq, VaultChangePasswordReq,
    VaultPasswordReq, XmrSendReq,
};
use serde::Deserialize;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tower_http::services::{ServeDir, ServeFile};

const MAX_RPC_RESP_BYTES: usize = 4 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(180);
const FAVICON_SVG: &str = include_str!("../../font/assets/favicon.svg");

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
struct AppState {
    host_sock: PathBuf,
    allowed_hosts: Arc<Vec<String>>,
}

fn is_allowed_loopback_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("http://") {
        r
    } else if let Some(r) = lower.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    if let Some(after) = host_port.strip_prefix("[::1]") {
        return after.is_empty()
            || (after.starts_with(':') && after[1..].bytes().all(|b| b.is_ascii_digit()));
    }
    let (host, port_opt) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    let host_ok = host == "127.0.0.1" || host == "localhost";
    let port_ok = port_opt.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    host_ok && port_ok
}

fn apply_security_and_cors_headers(resp: &mut Response, request_origin: Option<&HeaderValue>) {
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
            // 非本机 Origin 不反射到 Access-Control-Allow-Origin，防止外部站点跨源读取敏感 API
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

async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let origin = req.headers().get(header::ORIGIN).cloned();
    let mut resp = if req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    apply_security_and_cors_headers(&mut resp, origin.as_ref());
    resp
}

async fn host_guard_middleware(
    State(st): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let host_ok = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|h| !h.is_empty() && st.allowed_hosts.iter().any(|allowed| allowed == &h));
    if !host_ok {
        let mut resp = (
            StatusCode::FORBIDDEN,
            Json(ApiEnvelope::<()>::err("Forbidden Host")),
        )
            .into_response();
        for (name, value) in &SECURITY_HEADERS {
            resp.headers_mut().insert(name.clone(), value.clone());
        }
        return resp;
    }
    next.run(req).await
}

struct AppError(StatusCode, String);

impl AppError {
    fn from_upstream(code: u16, fallback: StatusCode, detail: String) -> Self {
        let status = StatusCode::from_u16(code).unwrap_or(fallback);
        Self(status, detail)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let public_msg = if self.0.is_server_error() {
            eprintln!(
                "✗ [local-sandbox] {} internal error: {}",
                self.0.as_u16(),
                self.1
            );
            "服务内部错误，请稍后重试".to_string()
        } else {
            self.1
        };
        (self.0, Json(ApiEnvelope::<()>::err(public_msg))).into_response()
    }
}

async fn rpc_call(sock: &Path, req: &HostRpcReq) -> Result<HostRpcResp, AppError> {
    let stream = UnixStream::connect(sock)
        .await
        .map_err(|_| AppError(StatusCode::BAD_GATEWAY, "宿主机代理不可用".into()))?;
    let (read_half, mut write_half) = stream.into_split();
    let mut line = serde_json::to_string(req)
        .map_err(|_| AppError(StatusCode::INTERNAL_SERVER_ERROR, "请求编码失败".into()))?;
    line.push('\n');
    write_half
        .write_all(line.as_bytes())
        .await
        .map_err(|_| AppError(StatusCode::BAD_GATEWAY, "发送请求失败".into()))?;
    let mut reader = BufReader::new(read_half.take((MAX_RPC_RESP_BYTES + 1) as u64));
    let mut resp_line = String::new();
    tokio::time::timeout(RPC_TIMEOUT, reader.read_line(&mut resp_line))
        .await
        .map_err(|_| AppError(StatusCode::GATEWAY_TIMEOUT, "宿主机响应超时".into()))?
        .map_err(|_| AppError(StatusCode::BAD_GATEWAY, "读取宿主机响应失败".into()))?;
    if resp_line.is_empty() {
        return Err(AppError(StatusCode::BAD_GATEWAY, "宿主机返回空响应".into()));
    }
    if resp_line.len() > MAX_RPC_RESP_BYTES {
        return Err(AppError(StatusCode::BAD_GATEWAY, "宿主机响应超过大小上限".into()));
    }
    serde_json::from_str(&resp_line)
        .map_err(|_| AppError(StatusCode::BAD_GATEWAY, "宿主机响应解析失败".into()))
}

async fn forward_rpc(st: &AppState, req: HostRpcReq) -> Result<Response, AppError> {
    match rpc_call(&st.host_sock, &req).await? {
        HostRpcResp::Json { data } => Ok(Json(data).into_response()),
        HostRpcResp::Err { code, error } => {
            if code >= 500 {
                Err(AppError::from_upstream(
                    code,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    error,
                ))
            } else {
                let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST);
                Ok((status, Json(ApiEnvelope::<()>::err(error))).into_response())
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct ListProjectsQuery {
    kind: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SwapPriceQuery {
    from: String,
    to: String,
    amount: f64,
}

#[derive(Debug, Deserialize)]
struct LogQuery {
    project_id: Option<String>,
    level: Option<String>,
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RescanReq {
    restore_height: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct LimitQuery {
    limit: Option<i64>,
}

async fn health() -> impl IntoResponse {
    Json(json!({ "ok": true, "service": "easyswapcash-sandbox" }))
}

async fn favicon() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/svg+xml")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400"),
            ),
        ],
        FAVICON_SVG,
    )
}

async fn list_projects(
    State(st): State<AppState>,
    Query(q): Query<ListProjectsQuery>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::ListProjects { kind: q.kind }).await
}

async fn create_project(
    State(st): State<AppState>,
    Json(req): Json<CreateProjectReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::CreateProject { req }).await
}

async fn get_project(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::GetProject { id }).await
}

async fn update_project(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<CreateProjectReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::UpdateProject { id, req }).await
}

async fn destroy_project(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::DestroyProject { id }).await
}

async fn update_wallet(
    State(st): State<AppState>,
    AxumPath((project_id, wallet_id)): AxumPath<(String, String)>,
    Json(req): Json<UpdateWalletReq>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::UpdateWallet {
            project_id,
            wallet_id,
            req,
        },
    )
    .await
}

async fn create_dirty_wallet(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::CreateDirtyWallet { project_id }).await
}

async fn create_clean_wallets(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
    Json(req): Json<CreateCleanWalletsReq>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::CreateCleanWallets {
            project_id,
            count: req.count,
        },
    )
    .await
}

async fn create_trade_wallet(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
    Json(req): Json<TradeWalletReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::CreateTradeWallet { project_id, req }).await
}

async fn get_usdt_balance(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::GetUsdtBalance { project_id }).await
}

async fn get_xmr_balance(
    State(st): State<AppState>,
    AxumPath((project_id, wallet_id)): AxumPath<(String, String)>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::GetXmrBalance {
            project_id,
            wallet_id,
        },
    )
    .await
}

async fn split_transfer(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
    Json(req): Json<SplitTransferReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::SplitTransfer { project_id, req }).await
}

async fn xmr_estimate(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
    Json(req): Json<XmrSendReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::XmrEstimate { project_id, req }).await
}

async fn xmr_send(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
    Json(req): Json<XmrSendReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::XmrSend { project_id, req }).await
}

async fn refresh_tx_status(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::RefreshTxStatus { project_id }).await
}

async fn export_mnemonic(
    State(st): State<AppState>,
    AxumPath((project_id, wallet_id)): AxumPath<(String, String)>,
) -> Result<Response, AppError> {
    let mut resp = forward_rpc(
        &st,
        HostRpcReq::ExportMnemonic {
            project_id,
            wallet_id,
        },
    )
    .await?;
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, private"),
    );
    Ok(resp)
}

async fn set_usdt_address(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
    Json(req): Json<SetUsdtAddressReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::SetUsdtAddress { project_id, req }).await
}

async fn project_history_all(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::ProjectHistoryAll { project_id }).await
}

async fn get_ui_pref(
    State(st): State<AppState>,
    AxumPath(key): AxumPath<String>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::GetUiPref { key }).await
}

async fn set_ui_pref(
    State(st): State<AppState>,
    AxumPath(key): AxumPath<String>,
    Json(req): Json<SetUiPrefReq>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::SetUiPref {
            key,
            value: req.value,
        },
    )
    .await
}

async fn wallet_incoming(
    State(st): State<AppState>,
    AxumPath((project_id, wallet_id)): AxumPath<(String, String)>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::WalletIncoming {
            project_id,
            wallet_id,
        },
    )
    .await
}

async fn wallet_history(
    State(st): State<AppState>,
    AxumPath((project_id, wallet_id)): AxumPath<(String, String)>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::WalletHistory {
            project_id,
            wallet_id,
        },
    )
    .await
}

async fn wallet_rescan(
    State(st): State<AppState>,
    AxumPath((project_id, wallet_id)): AxumPath<(String, String)>,
    body: Option<Json<RescanReq>>,
) -> Result<Response, AppError> {
    let restore_height = body.and_then(|Json(b)| b.restore_height);
    forward_rpc(
        &st,
        HostRpcReq::WalletRescan {
            project_id,
            wallet_id,
            restore_height,
        },
    )
    .await
}

async fn cashout_quote(
    State(st): State<AppState>,
    AxumPath((project_id, wallet_id)): AxumPath<(String, String)>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::CashoutQuote {
            project_id,
            wallet_id,
        },
    )
    .await
}

async fn get_project_tasks(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::GetProjectTasks { project_id }).await
}

async fn list_tasks(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::ListTasks).await
}

async fn cancel_task(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::CancelTask { id }).await
}

async fn wallet_rpc_status(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::WalletRpcStatus).await
}

async fn wallet_rpc_restart(
    State(st): State<AppState>,
    AxumPath(index): AxumPath<usize>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::WalletRpcRestart { index }).await
}

async fn vault_status(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::VaultStatus).await
}

async fn vault_setup(
    State(st): State<AppState>,
    Json(req): Json<VaultPasswordReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::VaultSetup { password: req.password }).await
}

async fn vault_unlock(
    State(st): State<AppState>,
    Json(req): Json<VaultPasswordReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::VaultUnlock { password: req.password }).await
}

async fn vault_lock(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::VaultLock).await
}

async fn vault_change_password(
    State(st): State<AppState>,
    Json(req): Json<VaultChangePasswordReq>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::VaultChangePassword {
            old_password: req.old_password,
            new_password: req.new_password,
        },
    )
    .await
}

async fn get_swap_config(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::GetSwapConfig).await
}

async fn get_swap_price(
    State(st): State<AppState>,
    Query(q): Query<SwapPriceQuery>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::GetSwapPrice {
            from: q.from,
            to: q.to,
            amount: q.amount,
        },
    )
    .await
}

async fn start_swap(
    State(st): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
    body: Option<Json<StartSwapReq>>,
) -> Result<Response, AppError> {
    let req = body.map(|Json(b)| b).unwrap_or(StartSwapReq {
        amount: None,
        from_ccy: None,
        to_ccy: None,
    });
    forward_rpc(&st, HostRpcReq::StartSwap { project_id, req }).await
}

async fn swap_status(
    State(st): State<AppState>,
    AxumPath((project_id, order_id, token)): AxumPath<(String, String, String)>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::SwapStatus {
            project_id,
            order_id,
            token,
        },
    )
    .await
}

async fn node_status(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::NodeStatus).await
}

async fn node_sync_info(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::NodeSyncInfo).await
}

async fn node_info(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::NodeInfo).await
}

async fn node_pool_list(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::NodePoolList).await
}

async fn node_pool_switch(
    State(st): State<AppState>,
    Json(req): Json<SwitchNodeReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::NodePoolSwitch { index: req.index }).await
}

async fn node_pool_probe(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::NodePoolProbe).await
}

async fn server_ip(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::ServerIp).await
}

async fn get_logs(
    State(st): State<AppState>,
    Query(q): Query<LogQuery>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::GetLogs {
            project_id: q.project_id,
            level: q.level,
            q: q.q,
            limit: q.limit,
            offset: q.offset,
        },
    )
    .await
}

async fn list_egress_domains(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::ListEgressDomains).await
}

async fn add_egress_domain(
    State(st): State<AppState>,
    Json(req): Json<AddEgressDomainReq>,
) -> Result<Response, AppError> {
    forward_rpc(
        &st,
        HostRpcReq::AddEgressDomain {
            domain: req.domain,
            note: req.note,
        },
    )
    .await
}

async fn delete_egress_domain(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<i64>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::DeleteEgressDomain { id }).await
}

async fn list_audit_events(
    State(st): State<AppState>,
    Query(q): Query<LimitQuery>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::ListAuditEvents { limit: q.limit }).await
}

async fn deploy_status(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::DeployStatus).await
}

async fn deploy_save_hosts(
    State(st): State<AppState>,
    Json(req): Json<SaveDeployHostsReq>,
) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::DeploySaveHosts { req: Box::new(req) }).await
}

async fn deploy_env_check(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::DeployEnvCheck).await
}

async fn deploy_init_host(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::DeployInitHost).await
}

async fn deploy_init_status(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::DeployInitStatus).await
}

async fn deploy_all(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::DeployAll).await
}

async fn deploy_cancel(State(st): State<AppState>) -> Result<Response, AppError> {
    forward_rpc(&st, HostRpcReq::DeployCancel).await
}

async fn api_not_found() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, Json(ApiEnvelope::<()>::err("API not found")))
}

fn build_router(state: AppState, web_dir: Option<&Path>) -> Router {
    let api_router = Router::new()
        .route("/projects", get(list_projects).post(create_project))
        .route(
            "/projects/{id}",
            get(get_project).put(update_project).delete(destroy_project),
        )
        .route("/projects/{id}/wallets/{wid}", put(update_wallet))
        .route("/projects/{id}/dirty-wallet", post(create_dirty_wallet))
        .route("/projects/{id}/clean-wallets", post(create_clean_wallets))
        .route("/projects/{id}/trade-wallet", post(create_trade_wallet))
        .route("/projects/{id}/usdt-address", put(set_usdt_address))
        .route("/projects/{id}/usdt-balance", get(get_usdt_balance))
        .route("/projects/{id}/xmr-balance/{wid}", get(get_xmr_balance))
        .route("/projects/{id}/split-transfer", post(split_transfer))
        .route("/projects/{id}/xmr-estimate", post(xmr_estimate))
        .route("/projects/{id}/xmr-send", post(xmr_send))
        .route("/projects/{id}/tx-status", post(refresh_tx_status))
        .route("/projects/{id}/tasks", get(get_project_tasks))
        .route("/projects/{id}/history", get(project_history_all))
        .route(
            "/projects/{id}/wallets/{wid}/mnemonic",
            post(export_mnemonic).get(export_mnemonic),
        )
        .route("/projects/{id}/wallets/{wid}/incoming", get(wallet_incoming))
        .route("/projects/{id}/wallets/{wid}/history", get(wallet_history))
        .route("/projects/{id}/wallets/{wid}/rescan", post(wallet_rescan))
        .route("/projects/{id}/wallets/{wid}/cashout-quote", get(cashout_quote))
        .route("/projects/{id}/start-swap", post(start_swap))
        .route("/projects/{id}/swap-status/{oid}/{tok}", get(swap_status))
        .route("/ui-prefs/{key}", get(get_ui_pref).put(set_ui_pref))
        .route("/tasks", get(list_tasks))
        .route("/tasks/{id}", delete(cancel_task))
        .route("/tasks/{id}/cancel", post(cancel_task))
        .route("/wallet-rpc/status", get(wallet_rpc_status))
        .route("/wallet-rpc/{index}/restart", post(wallet_rpc_restart))
        .route("/vault/status", get(vault_status))
        .route("/vault/setup", post(vault_setup))
        .route("/vault/unlock", post(vault_unlock))
        .route("/vault/lock", post(vault_lock))
        .route("/vault/change-password", post(vault_change_password))
        .route("/config/swap", get(get_swap_config))
        .route("/swap/price", get(get_swap_price))
        .route("/node/status", get(node_status))
        .route("/node/sync-info", get(node_sync_info))
        .route("/node/info", get(node_info))
        .route("/node/pool", get(node_pool_list))
        .route("/node/pool/switch", post(node_pool_switch))
        .route("/node/pool/probe", post(node_pool_probe))
        .route("/node/server-ip", get(server_ip))
        .route("/logs", get(get_logs))
        .route("/egress/domains", get(list_egress_domains).post(add_egress_domain))
        .route("/egress/domains/{id}", delete(delete_egress_domain))
        .route("/audit/events", get(list_audit_events))
        .route("/deploy/status", get(deploy_status))
        .route("/deploy/hosts", post(deploy_save_hosts))
        .route("/deploy/env", get(deploy_env_check))
        .route("/deploy/init", post(deploy_init_host))
        .route("/deploy/init-status", get(deploy_init_status))
        .route("/deploy/deploy", post(deploy_all))
        .route("/deploy/cancel", post(deploy_cancel))
        .fallback(api_not_found);

    let mut router = Router::new()
        .route("/health", get(health))
        .route("/favicon.ico", get(favicon))
        .route("/favicon.svg", get(favicon))
        .nest("/api", api_router);

    if let Some(dir) = web_dir {
        let index_file = dir.join("index.html");
        let serve = ServeDir::new(dir).not_found_service(ServeFile::new(index_file));
        router = router.fallback_service(serve);
    }

    router
        .with_state(state.clone())
        .layer(middleware::from_fn(security_headers_middleware))
        .layer(middleware::from_fn_with_state(state, host_guard_middleware))
}

struct SandboxCliArgs {
    app_sock: PathBuf,
    host_sock: PathBuf,
    web_dir: Option<PathBuf>,
    allowed_listen: String,
    extra_allowed_hosts: Vec<String>,
}

fn parse_args() -> SandboxCliArgs {
    let mut args = std::env::args().skip(1);
    let mut app_sock = PathBuf::from("../run/var/app.sock");
    let mut host_sock = PathBuf::from("../run/var/host.sock");
    let mut web_dir: Option<PathBuf> = None;
    let mut allowed_listen = "127.0.0.1:9016".to_string();
    let mut extra_allowed_hosts = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--app-sock" => {
                if let Some(v) = args.next() {
                    app_sock = PathBuf::from(v);
                }
            }
            "--host-sock" => {
                if let Some(v) = args.next() {
                    host_sock = PathBuf::from(v);
                }
            }
            "--web-dir" => {
                if let Some(v) = args.next() {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        web_dir = Some(PathBuf::from(trimmed));
                    }
                }
            }
            "--allowed-listen" => {
                if let Some(v) = args.next() {
                    allowed_listen = v;
                }
            }
            "--allowed-hosts" => {
                if let Some(v) = args.next() {
                    for part in v.split(',') {
                        let h = part.trim().to_ascii_lowercase();
                        if !h.is_empty() && !extra_allowed_hosts.contains(&h) {
                            extra_allowed_hosts.push(h);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    SandboxCliArgs {
        app_sock,
        host_sock,
        web_dir,
        allowed_listen,
        extra_allowed_hosts,
    }
}

async fn remove_stale_socket(path: &Path) {
    if let Err(e) = tokio::fs::remove_file(path).await {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!("✗ [local-sandbox] 清理旧 socket {} 失败: {e}", path.display());
        }
    }
}

#[tokio::main]
async fn main() {
    let cli = parse_args();
    let port = cli.allowed_listen.rsplit(':').next().unwrap_or("9016");
    let mut hosts = vec![
        cli.allowed_listen.to_ascii_lowercase(),
        format!("localhost:{port}"),
        format!("127.0.0.1:{port}"),
        format!("[::1]:{port}"),
    ];
    for extra in cli.extra_allowed_hosts {
        if !hosts.contains(&extra) {
            hosts.push(extra);
        }
    }
    let allowed_hosts = Arc::new(hosts);

    let state = AppState {
        host_sock: cli.host_sock,
        allowed_hosts,
    };

    remove_stale_socket(&cli.app_sock).await;
    let listener = match UnixListener::bind(&cli.app_sock) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("✗ [local-sandbox] 绑定 {} 失败: {e}", cli.app_sock.display());
            std::process::exit(1);
        }
    };
    let mut perms = match tokio::fs::metadata(&cli.app_sock).await {
        Ok(meta) => meta.permissions(),
        Err(e) => {
            eprintln!("✗ [local-sandbox] 读取 socket 元数据失败: {e}");
            std::process::exit(1);
        }
    };
    perms.set_mode(0o600);
    if let Err(e) = tokio::fs::set_permissions(&cli.app_sock, perms).await {
        eprintln!("✗ [local-sandbox] 设置 socket 权限失败: {e}");
        std::process::exit(1);
    }

    let effective_web = match &cli.web_dir {
        Some(dir) if tokio::fs::try_exists(dir.join("index.html")).await.unwrap_or(false) => {
            Some(dir.as_path())
        }
        _ => None,
    };
    let app = build_router(state, effective_web);
    println!("✓ [local-sandbox] 已监听 UDS: {}", cli.app_sock.display());
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("✗ [local-sandbox] 服务退出异常: {e}");
    }
    remove_stale_socket(&cli.app_sock).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn test_app() -> Router {
        let state = AppState {
            host_sock: PathBuf::from("/tmp/nonexistent-easyswapcash-host.sock"),
            allowed_hosts: Arc::new(vec![
                "127.0.0.1:9016".to_string(),
                "localhost:9016".to_string(),
            ]),
        };
        build_router(state, None)
    }

    #[tokio::test]
    async fn injects_security_headers_and_allows_iframe_embedding() {
        let app = test_app();
        let req = axum::http::Request::builder()
            .uri("/health")
            .header("host", "127.0.0.1:9016")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        for (k, v) in &SECURITY_HEADERS {
            assert_eq!(resp.headers().get(k), Some(v), "missing header {k}");
        }
        assert!(resp.headers().get(header::X_FRAME_OPTIONS).is_none());
        assert_eq!(
            resp.headers().get("access-control-allow-origin"),
            Some(&HeaderValue::from_static("*"))
        );
    }

    #[tokio::test]
    async fn handles_cors_preflight_with_dynamic_origin() {
        let app = test_app();
        let req = axum::http::Request::builder()
            .method(Method::OPTIONS)
            .uri("/api/projects")
            .header("host", "127.0.0.1:9016")
            .header("origin", "http://127.0.0.1:9001")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            resp.headers().get("access-control-allow-origin"),
            Some(&HeaderValue::from_static("http://127.0.0.1:9001"))
        );
        assert_eq!(
            resp.headers().get(header::VARY),
            Some(&HeaderValue::from_static("Origin"))
        );
        assert!(resp.headers().get("access-control-allow-methods").is_some());
    }

    #[tokio::test]
    async fn blocks_forbidden_host_header_with_403() {
        let app = test_app();
        let req = axum::http::Request::builder()
            .uri("/health")
            .header("host", "evil.attacker.example")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        for (k, v) in &SECURITY_HEADERS {
            assert_eq!(resp.headers().get(k), Some(v));
        }

        // 缺失 Host 头也必须 fail-closed
        let app2 = test_app();
        let req2 = axum::http::Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();
        let resp2 = app2.oneshot(req2).await.unwrap();
        assert_eq!(resp2.status(), StatusCode::FORBIDDEN);

        // 非本机 Origin 不反射到 ACAO
        let app3 = test_app();
        let req3 = axum::http::Request::builder()
            .uri("/health")
            .header("host", "127.0.0.1:9016")
            .header("origin", "https://evil.example")
            .body(Body::empty())
            .unwrap();
        let resp3 = app3.oneshot(req3).await.unwrap();
        assert_eq!(resp3.status(), StatusCode::OK);
        assert!(resp3.headers().get("access-control-allow-origin").is_none());
    }

    #[tokio::test]
    async fn desensitizes_5xx_internal_errors() {
        let resp = AppError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "SQLITE_ERROR /Volumes/example_disk/secret.db".into(),
        )
        .into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("服务内部错误"));
        assert!(!text.contains("/Volumes/"));
        assert!(!text.contains("SQLITE_ERROR"));
    }

    #[tokio::test]
    async fn serves_svg_favicon_on_ico_and_svg_routes() {
        for uri in ["/favicon.ico", "/favicon.svg"] {
            let app = test_app();
            let req = axum::http::Request::builder()
                .uri(uri)
                .header("host", "127.0.0.1:9016")
                .body(Body::empty())
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "failed on {uri}");
            assert_eq!(
                resp.headers().get(header::CONTENT_TYPE),
                Some(&HeaderValue::from_static("image/svg+xml")),
                "wrong content-type on {uri}"
            );
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8_lossy(&bytes);
            assert!(text.contains("<svg"), "body missing <svg on {uri}");
        }
    }
}

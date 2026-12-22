use easyswapcash_local_shared::ApiEnvelope;
use gloo_net::http::Request;
use gloo_timers::future::TimeoutFuture;
use serde::de::DeserializeOwned;
use serde::Serialize;

#[derive(Serialize)]
struct EmptyBody {}

pub fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.as_bytes() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(char::from(*b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn build_txt_data_uri(content: &str) -> String {
    format!(
        "data:text/plain;charset=utf-8,{}",
        encode_query_component(content)
    )
}

pub fn copy_to_clipboard(text: &str) -> bool {
    let Some(win) = web_sys::window() else {
        return false;
    };
    let clipboard = win.navigator().clipboard();
    drop(clipboard.write_text(text));
    true
}

/// 复制高敏感内容（助记词 / tx_key）并在 `clear_after_secs` 秒后自动清空剪贴板
pub fn copy_secret_with_auto_clear(text: &str, clear_after_secs: u32) -> bool {
    if !copy_to_clipboard(text) {
        return false;
    }
    let ms = clear_after_secs.saturating_mul(1000);
    dioxus::prelude::spawn(async move {
        TimeoutFuture::new(ms).await;
        if !copy_to_clipboard("") {
            // 标签页失焦或剪贴板权限受限时跳过自动清空
        }
    });
    true
}

pub fn get_location_hash() -> String {
    web_sys::window()
        .and_then(|w| w.location().hash().ok())
        .unwrap_or_default()
}

pub fn set_location_hash(hash: &str) {
    if let Some(win) = web_sys::window() {
        let target = if hash.starts_with('#') {
            hash.to_string()
        } else {
            format!("#{hash}")
        };
        if win.location().hash().ok().as_deref() != Some(target.as_str())
            && win.location().set_hash(&target).is_err()
        {
            // 忽略浏览器历史栈限制
        }
    }
}

pub fn short_id(s: &str, head: usize, tail: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= head + tail + 3 {
        return s.to_string();
    }
    let left: String = chars.iter().take(head).collect();
    let right: String = chars.iter().skip(chars.len() - tail).collect();
    format!("{left}...{right}")
}

pub fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

fn parse_envelope<T: DeserializeOwned>(status: u16, raw: &str) -> Result<T, String> {
    let env: ApiEnvelope<T> = serde_json::from_str(raw)
        .map_err(|_| format!("接口返回异常格式（HTTP {status}）"))?;
    if !env.success {
        let msg = env.error.unwrap_or_else(|| format!("请求失败（HTTP {status}）"));
        if status == 423 {
            return Err(format!("保险库已锁定：{msg}"));
        }
        return Err(msg);
    }
    env.data.ok_or_else(|| "响应缺少 data 字段".to_string())
}

pub async fn api_get_data<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    let resp = Request::get(url)
        .send()
        .await
        .map_err(|e| format!("网络请求失败: {e}"))?;
    let status = resp.status();
    let raw = resp
        .text()
        .await
        .map_err(|e| format!("读取响应失败: {e}"))?;
    parse_envelope(status, &raw)
}

pub async fn api_post_data<B: Serialize, T: DeserializeOwned>(
    url: &str,
    body: &B,
) -> Result<T, String> {
    let req = Request::post(url)
        .header("Content-Type", "application/json")
        .json(body)
        .map_err(|e| format!("构造请求体失败: {e}"))?;
    let resp = req.send().await.map_err(|e| format!("网络请求失败: {e}"))?;
    let status = resp.status();
    let raw = resp
        .text()
        .await
        .map_err(|e| format!("读取响应失败: {e}"))?;
    parse_envelope(status, &raw)
}

pub async fn api_post_empty<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    api_post_data(url, &EmptyBody {}).await
}

pub async fn api_put_data<B: Serialize, T: DeserializeOwned>(
    url: &str,
    body: &B,
) -> Result<T, String> {
    let req = Request::put(url)
        .header("Content-Type", "application/json")
        .json(body)
        .map_err(|e| format!("构造请求体失败: {e}"))?;
    let resp = req.send().await.map_err(|e| format!("网络请求失败: {e}"))?;
    let status = resp.status();
    let raw = resp
        .text()
        .await
        .map_err(|e| format!("读取响应失败: {e}"))?;
    parse_envelope(status, &raw)
}

pub async fn api_delete_data<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    let resp = Request::delete(url)
        .send()
        .await
        .map_err(|e| format!("网络请求失败: {e}"))?;
    let status = resp.status();
    let raw = resp
        .text()
        .await
        .map_err(|e| format!("读取响应失败: {e}"))?;
    parse_envelope(status, &raw)
}

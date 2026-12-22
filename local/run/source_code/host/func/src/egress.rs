//! 受控出站 HTTP 客户端：
//! - 域名白名单校验（内置交易/行情/IP检测域名 + 数据库显式启用的白名单域名）
//! - 完整 IPv4/IPv6 私网/回环/链路本地/CGNAT/ULA/NAT64/6to4/Teredo/IPv4-mapped 拦截
//! - 禁用系统代理（`.no_proxy()`）+ 强制 HTTPS（`.https_only(true)`）+ DNS Pinning
//! - 禁止自动跟随 3xx 重定向，强制超时与响应体大小上限（4 MiB）

use reqwest::redirect::Policy;
use reqwest::Client;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::net::lookup_host;
use url::Url;

const MAX_EGRESS_BODY_BYTES: usize = 4 * 1024 * 1024;

pub const BUILTIN_EGRESS_DOMAINS: &[(&str, &str)] = &[
    ("ff.io", "FixedFloat 实时兑换与报价 API"),
    ("api.trongrid.io", "TronGrid TRC20 USDT 余额查询"),
    ("api.coingecko.com", "CoinGecko 行情参考"),
    ("api.ipify.org", "公网出口 IP 检测"),
    ("node.moneroworld.com", "Monero 公共远端节点"),
    ("xmr-node.cakewallet.com", "CakeWallet Monero 远端节点"),
    ("nodes.hashvault.pro", "HashVault Monero 远端节点"),
];

pub fn normalize_domain(raw: &str) -> String {
    raw.trim().trim_end_matches('.').to_ascii_lowercase()
}

pub fn validate_whitelist_domain(raw: &str) -> Result<String, String> {
    let d = normalize_domain(raw);
    if d.is_empty() || d.len() > 253 {
        return Err("域名长度无效（须为 1-253 字符）".into());
    }
    if d.contains("://") || d.contains('/') || d.contains('@') || d.contains(':') || d.contains('*')
    {
        return Err("白名单域名仅允许标准主机名，禁止通配符、端口或路径".into());
    }
    if d == "localhost" || d.ends_with(".localhost") || d.parse::<IpAddr>().is_ok() {
        return Err("禁止将 localhost 或裸 IP 加入出站白名单".into());
    }
    let labels: Vec<&str> = d.split('.').collect();
    if labels.len() < 2 {
        return Err("白名单域名须包含有效顶级域名".into());
    }
    for label in labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(format!("域名标签格式非法: {label}"));
        }
    }
    Ok(d)
}

pub fn is_forbidden_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        // 0.0.0.0/8 ("this network")
        || o[0] == 0
        // CGNAT 100.64.0.0/10
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        // Benchmark 198.18.0.0/15
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        // Reserved 240.0.0.0/4
        || o[0] >= 240
}

pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4),
        IpAddr::V6(v6) => is_forbidden_v6(v6),
    }
}

fn is_forbidden_v6(v6: Ipv6Addr) -> bool {
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return true;
    }
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_forbidden_v4(mapped);
    }
    let segs = v6.segments();
    // IPv4-compatible deprecated ::/96 (excluding :: and ::1 already caught)
    if segs[0..6] == [0, 0, 0, 0, 0, 0] {
        let compat = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xff) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xff) as u8,
        );
        return is_forbidden_v4(compat);
    }
    // NAT64 well-known 64:ff9b::/96 & local-use 64:ff9b:1::/48
    if segs[0] == 0x0064 && segs[1] == 0xff9b {
        return true;
    }
    // ULA fc00::/7
    if (segs[0] & 0xfe00) == 0xfc00 {
        return true;
    }
    // Link-local fe80::/10
    if (segs[0] & 0xffc0) == 0xfe80 {
        return true;
    }
    // Deprecated site-local fec0::/10
    if (segs[0] & 0xffc0) == 0xfec0 {
        return true;
    }
    // 6to4 2002::/16 (embeds IPv4 in segs[1..=2])
    if segs[0] == 0x2002 {
        return true;
    }
    // Teredo 2001:0000::/32
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
    // Documentation 2001:db8::/32
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return true;
    }
    false
}

pub fn domain_allowed(host: &str, extra_domains: &[String]) -> bool {
    let h = normalize_domain(host);
    if h.is_empty() || h == "localhost" || h.ends_with(".localhost") {
        return false;
    }
    if BUILTIN_EGRESS_DOMAINS
        .iter()
        .any(|(d, _)| h == *d || h.ends_with(&format!(".{d}")))
    {
        return true;
    }
    extra_domains.iter().any(|raw| {
        let d = normalize_domain(raw);
        !d.is_empty() && (h == d || h.ends_with(&format!(".{d}")))
    })
}

pub fn validate_url_and_domain(raw_url: &str, extra_domains: &[String]) -> Result<(Url, String, u16), String> {
    let parsed = Url::parse(raw_url).map_err(|e| format!("URL 解析失败: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("受控出站代理仅允许 HTTPS 协议".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("受控出站 URL 禁止携带凭据".into());
    }
    let host_raw = parsed
        .host_str()
        .ok_or_else(|| "URL 缺少合法主机名".to_string())?;
    let host = normalize_domain(host_raw);
    if host.is_empty() || host == "localhost" || host.ends_with(".localhost") {
        return Err("禁止访问本机地址".into());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(format!("禁止访问私网/保留 IP: {ip}"));
        }
        return Err("受控出站禁止裸 IP 访问，请使用白名单域名".into());
    }
    if !domain_allowed(&host, extra_domains) {
        return Err(format!(
            "目标域名 {host} 不在受控出站白名单中，请先在「出站白名单」页面显式添加"
        ));
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    Ok((parsed, host, port))
}

#[derive(Clone, Default)]
pub struct EgressClient;

#[derive(Debug, Clone)]
pub struct EgressResponse {
    pub status: u16,
    pub body: String,
}

impl EgressResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

async fn read_bounded_body(mut resp: reqwest::Response) -> Result<String, String> {
    if let Some(len) = resp.content_length() {
        if usize::try_from(len).unwrap_or(usize::MAX) > MAX_EGRESS_BODY_BYTES {
            return Err("远端响应体积超过 4 MiB 安全上限".into());
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("读取远端响应流失败: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_EGRESS_BODY_BYTES {
            return Err("远端响应体积超过 4 MiB 安全上限".into());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

impl EgressClient {
    pub fn new() -> Self {
        Self
    }

    async fn resolve_pinned(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        let resolved: Vec<SocketAddr> = lookup_host((host, port))
            .await
            .map_err(|e| format!("DNS 解析 {host} 失败: {e}"))?
            .collect();
        if resolved.is_empty() {
            return Err(format!("DNS 未返回有效地址: {host}"));
        }
        for sa in &resolved {
            if is_forbidden_ip(sa.ip()) {
                return Err(format!(
                    "拦截 SSRF：域名 {host} 解析到私网/保留 IP {}",
                    sa.ip()
                ));
            }
        }
        Ok(resolved)
    }

    fn build_pinned_client(host: &str, addrs: &[SocketAddr]) -> Result<Client, String> {
        Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .resolve_to_addrs(host, addrs)
            .build()
            .map_err(|e| format!("构建受控出站客户端失败: {e}"))
    }

    pub async fn get(
        &self,
        raw_url: &str,
        extra_domains: &[String],
        headers: &[(&str, &str)],
    ) -> Result<EgressResponse, String> {
        let (parsed, host, port) = validate_url_and_domain(raw_url, extra_domains)?;
        let addrs = Self::resolve_pinned(&host, port).await?;
        let client = Self::build_pinned_client(&host, &addrs)?;

        let mut req = client.get(parsed);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("受控出站 GET 请求失败: {e}"))?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(format!("已拦截 3xx 重定向响应 (HTTP {status})"));
        }
        let body = read_bounded_body(resp).await?;
        Ok(EgressResponse { status, body })
    }

    pub async fn post_body(
        &self,
        raw_url: &str,
        extra_domains: &[String],
        headers: &[(&str, &str)],
        body: String,
    ) -> Result<EgressResponse, String> {
        let (parsed, host, port) = validate_url_and_domain(raw_url, extra_domains)?;
        let addrs = Self::resolve_pinned(&host, port).await?;
        let client = Self::build_pinned_client(&host, &addrs)?;

        let mut req = client.post(parsed).body(body);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("受控出站 POST 请求失败: {e}"))?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(format!("已拦截 3xx 重定向响应 (HTTP {status})"));
        }
        let resp_body = read_bounded_body(resp).await?;
        Ok(EgressResponse {
            status,
            body: resp_body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_private_and_special_ips() {
        for s in [
            "0.0.0.1",
            "127.0.0.1",
            "10.0.0.5",
            "172.16.1.2",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "fec0::1",
            "::ffff:127.0.0.1",
            "::127.0.0.1",
            "64:ff9b::127.0.0.1",
            "2002:7f00:0001::1",
            "2001:0000::1",
        ] {
            let ip: IpAddr = s.parse().unwrap();
            assert!(is_forbidden_ip(ip), "expected {s} to be forbidden");
        }
        let pub_ip: IpAddr = "1.1.1.1".parse().unwrap();
        assert!(!is_forbidden_ip(pub_ip));
    }

    #[test]
    fn enforces_domain_whitelist_and_https() {
        assert!(validate_url_and_domain("http://ff.io/api", &[]).is_err());
        assert!(validate_url_and_domain("https://127.0.0.1/api", &[]).is_err());
        assert!(validate_url_and_domain("https://evil.localhost./api", &[]).is_err());
        assert!(validate_url_and_domain("https://evil.example/api", &[]).is_err());
        assert!(validate_url_and_domain("https://ff.io/api/v2/price", &[]).is_ok());
        assert!(validate_url_and_domain("https://custom.node.org/json_rpc", &["custom.node.org".into()]).is_ok());
        assert!(validate_whitelist_domain("*.com").is_err());
        assert!(validate_whitelist_domain("localhost").is_err());
        assert!(validate_whitelist_domain("node.example.com").is_ok());
    }
}

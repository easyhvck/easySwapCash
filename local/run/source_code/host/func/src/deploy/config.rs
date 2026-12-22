use easyswapcash_local_shared::{
    BuildHostUpdate, BuildHostView, DeployHostUpdate, DeployHostView, SaveDeployHostsReq,
    PASSWORD_MASK,
};
use serde::{Deserialize, Serialize};
use std::fs::Permissions;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const DEFAULT_REMOTE_LISTEN: &str = "0.0.0.0:3000";
pub const DEFAULT_SERVICE_NAME: &str = "easyswapcash-remote";
pub const DEFAULT_BUILD_DIR: &str = "/opt/easySwapCash-build";
pub const DEFAULT_DEPLOY_DIR: &str = "/opt/easySwapCash";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostEntry {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub key_path: String,
    #[serde(default)]
    pub remote_dir: String,
    #[serde(default)]
    pub note: String,
}

fn default_ssh_port() -> u16 {
    22
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeployHostEntry {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub key_path: String,
    #[serde(default)]
    pub remote_dir: String,
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_service_name")]
    pub service_name: String,
    #[serde(default)]
    pub public_url: String,
    #[serde(default)]
    pub note: String,
}

fn default_listen() -> String {
    DEFAULT_REMOTE_LISTEN.to_string()
}

fn default_service_name() -> String {
    DEFAULT_SERVICE_NAME.to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeployConfig {
    #[serde(default)]
    pub build_host: HostEntry,
    #[serde(default)]
    pub deploy_host: DeployHostEntry,
}

#[derive(Debug, Deserialize)]
struct LegacyDeployFile {
    #[serde(default)]
    host: String,
    #[serde(default = "default_ssh_port")]
    port: u16,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

impl DeployHostEntry {
    pub fn as_ssh_host(&self) -> HostEntry {
        HostEntry {
            name: self.name.clone(),
            host: self.host.clone(),
            port: if self.port == 0 { 22 } else { self.port },
            username: self.username.clone(),
            password: self.password.clone(),
            key_path: self.key_path.clone(),
            remote_dir: self.remote_dir.clone(),
            note: self.note.clone(),
        }
    }

    pub fn effective_listen(&self) -> String {
        let trimmed = self.listen.trim();
        if trimmed.is_empty() {
            DEFAULT_REMOTE_LISTEN.to_string()
        } else {
            trimmed.to_string()
        }
    }

    pub fn effective_service_name(&self) -> String {
        let trimmed = self.service_name.trim();
        if trimmed.is_empty() {
            DEFAULT_SERVICE_NAME.to_string()
        } else {
            trimmed.to_string()
        }
    }

    pub fn effective_remote_dir(&self) -> String {
        let trimmed = self.remote_dir.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            DEFAULT_DEPLOY_DIR.to_string()
        } else {
            trimmed.to_string()
        }
    }

    pub fn effective_api_base_url(&self) -> Option<String> {
        let pub_url = self.public_url.trim().trim_end_matches('/');
        if !pub_url.is_empty() {
            if let Ok(parsed) = url::Url::parse(pub_url) {
                if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some() {
                    return Some(parsed.origin().ascii_serialization());
                }
            }
        }
        let host = self.host.trim();
        if host.is_empty() || !is_safe_host(host) {
            return None;
        }
        let listen = self.effective_listen();
        let port = listen
            .rsplit(':')
            .next()
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| *p > 0)
            .unwrap_or(3000);
        if host.contains(':') && !host.starts_with('[') {
            Some(format!("http://[{host}]:{port}"))
        } else {
            Some(format!("http://{host}:{port}"))
        }
    }
}

impl DeployConfig {
    pub async fn load(secrets_dir: &Path) -> Result<Self, String> {
        let cfg_path = secrets_dir.join("deploy_config.json");
        if tokio::fs::try_exists(&cfg_path).await.unwrap_or(false) {
            let raw = tokio::fs::read_to_string(&cfg_path)
                .await
                .map_err(|e| format!("读取 deploy_config.json 失败: {e}"))?;
            let cfg: Self = serde_json::from_str(&raw)
                .map_err(|e| format!("解析 deploy_config.json 失败: {e}"))?;
            return Ok(cfg);
        }

        // 若首次启动且存在历史 deploy.json 或 sftp.json，自动承接凭据初始化（绝不删除原文件）
        for legacy_name in ["deploy.json", "sftp.json"] {
            let legacy_path = secrets_dir.join(legacy_name);
            if tokio::fs::try_exists(&legacy_path).await.unwrap_or(false) {
                if let Ok(raw) = tokio::fs::read_to_string(&legacy_path).await {
                    if let Ok(legacy) = serde_json::from_str::<LegacyDeployFile>(&raw) {
                        if !legacy.host.trim().is_empty() && !legacy.username.trim().is_empty() {
                            let host = legacy.host.trim().to_string();
                            let port = if legacy.port == 0 { 22 } else { legacy.port };
                            let user = legacy.username.trim().to_string();
                            let cfg = Self {
                                build_host: HostEntry {
                                    name: "Linux 编译机".into(),
                                    host: host.clone(),
                                    port,
                                    username: user.clone(),
                                    password: legacy.password.clone(),
                                    key_path: String::new(),
                                    remote_dir: DEFAULT_BUILD_DIR.into(),
                                    note: format!("自动从 {legacy_name} 继承"),
                                },
                                deploy_host: DeployHostEntry {
                                    name: "Linux 发布机".into(),
                                    host,
                                    port,
                                    username: user,
                                    password: legacy.password,
                                    key_path: String::new(),
                                    remote_dir: DEFAULT_DEPLOY_DIR.into(),
                                    listen: DEFAULT_REMOTE_LISTEN.into(),
                                    service_name: DEFAULT_SERVICE_NAME.into(),
                                    public_url: String::new(),
                                    note: format!("自动从 {legacy_name} 继承"),
                                },
                            };
                            if let Err(e) = cfg.save(secrets_dir).await {
                                eprintln!(
                                    "✗ [local-host] 自动落盘 deploy_config.json 失败: {e}"
                                );
                            }
                            return Ok(cfg);
                        }
                    }
                }
            }
        }

        Ok(Self {
            build_host: HostEntry {
                name: "Linux 编译机".into(),
                port: 22,
                username: "root".into(),
                remote_dir: DEFAULT_BUILD_DIR.into(),
                ..HostEntry::default()
            },
            deploy_host: DeployHostEntry {
                name: "Linux 发布机".into(),
                port: 22,
                username: "root".into(),
                remote_dir: DEFAULT_DEPLOY_DIR.into(),
                listen: DEFAULT_REMOTE_LISTEN.into(),
                service_name: DEFAULT_SERVICE_NAME.into(),
                ..DeployHostEntry::default()
            },
        })
    }

    pub async fn save(&self, secrets_dir: &Path) -> Result<(), String> {
        let cfg_path = secrets_dir.join("deploy_config.json");
        let tmp_path = secrets_dir.join(".deploy_config.json.tmp");
        let content = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化 deploy_config.json 失败: {e}"))?;
        tokio::fs::write(&tmp_path, content)
            .await
            .map_err(|e| format!("写入临时 deploy_config.json 失败: {e}"))?;
        tokio::fs::set_permissions(&tmp_path, Permissions::from_mode(0o600))
            .await
            .map_err(|e| format!("设置 deploy_config.json 权限失败: {e}"))?;
        tokio::fs::rename(&tmp_path, &cfg_path)
            .await
            .map_err(|e| format!("原子替换 deploy_config.json 失败: {e}"))?;
        Ok(())
    }

    pub fn build_host_view(&self) -> BuildHostView {
        BuildHostView {
            name: self.build_host.name.clone(),
            host: self.build_host.host.clone(),
            port: if self.build_host.port == 0 {
                22
            } else {
                self.build_host.port
            },
            username: self.build_host.username.clone(),
            has_password: !self.build_host.password.is_empty(),
            remote_dir: if self.build_host.remote_dir.trim().is_empty() {
                DEFAULT_BUILD_DIR.into()
            } else {
                self.build_host.remote_dir.clone()
            },
            note: self.build_host.note.clone(),
        }
    }

    pub fn deploy_host_view(&self) -> DeployHostView {
        DeployHostView {
            name: self.deploy_host.name.clone(),
            host: self.deploy_host.host.clone(),
            port: if self.deploy_host.port == 0 {
                22
            } else {
                self.deploy_host.port
            },
            username: self.deploy_host.username.clone(),
            has_password: !self.deploy_host.password.is_empty(),
            remote_dir: self.deploy_host.effective_remote_dir(),
            listen: self.deploy_host.effective_listen(),
            service_name: self.deploy_host.effective_service_name(),
            public_url: self.deploy_host.public_url.clone(),
            note: self.deploy_host.note.clone(),
        }
    }

    pub fn apply_update(&mut self, req: &SaveDeployHostsReq) -> Result<(), String> {
        validate_build_update(&req.build_host)?;
        validate_deploy_update(&req.deploy_host)?;

        self.build_host.name = req.build_host.name.trim().to_string();
        self.build_host.host = req.build_host.host.trim().to_string();
        self.build_host.port = if req.build_host.port == 0 {
            22
        } else {
            req.build_host.port
        };
        self.build_host.username = req.build_host.username.trim().to_string();
        if !req.build_host.password.is_empty() && req.build_host.password != PASSWORD_MASK {
            self.build_host.password = req.build_host.password.clone();
        }
        self.build_host.remote_dir = if req.build_host.remote_dir.trim().is_empty() {
            DEFAULT_BUILD_DIR.into()
        } else {
            req.build_host.remote_dir.trim().trim_end_matches('/').into()
        };
        self.build_host.note = req.build_host.note.trim().to_string();

        self.deploy_host.name = req.deploy_host.name.trim().to_string();
        self.deploy_host.host = req.deploy_host.host.trim().to_string();
        self.deploy_host.port = if req.deploy_host.port == 0 {
            22
        } else {
            req.deploy_host.port
        };
        self.deploy_host.username = req.deploy_host.username.trim().to_string();
        if !req.deploy_host.password.is_empty() && req.deploy_host.password != PASSWORD_MASK {
            self.deploy_host.password = req.deploy_host.password.clone();
        }
        self.deploy_host.remote_dir = if req.deploy_host.remote_dir.trim().is_empty() {
            DEFAULT_DEPLOY_DIR.into()
        } else {
            req.deploy_host
                .remote_dir
                .trim()
                .trim_end_matches('/')
                .into()
        };
        self.deploy_host.listen = if req.deploy_host.listen.trim().is_empty() {
            DEFAULT_REMOTE_LISTEN.into()
        } else {
            req.deploy_host.listen.trim().to_string()
        };
        self.deploy_host.service_name = if req.deploy_host.service_name.trim().is_empty() {
            DEFAULT_SERVICE_NAME.into()
        } else {
            req.deploy_host.service_name.trim().to_string()
        };
        self.deploy_host.public_url = req.deploy_host.public_url.trim().to_string();
        self.deploy_host.note = req.deploy_host.note.trim().to_string();
        Ok(())
    }
}

pub fn is_safe_host(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.len() > 253 {
        return false;
    }
    if trimmed.parse::<IpAddr>().is_ok() {
        return true;
    }
    trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && !trimmed.starts_with('-')
}

pub fn is_safe_username(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn is_safe_remote_path(s: &str) -> bool {
    let trimmed = s.trim().trim_end_matches('/');
    !trimmed.is_empty()
        && trimmed.starts_with('/')
        && trimmed != "/"
        && !trimmed.contains("..")
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
}

pub fn is_safe_service_name(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 63
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn is_safe_remote_listen(s: &str) -> bool {
    let trimmed = s.trim();
    let Some((host, port_str)) = trimmed.rsplit_once(':') else {
        return false;
    };
    let Ok(port) = port_str.parse::<u16>() else {
        return false;
    };
    if port == 0 {
        return false;
    }
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    clean_host == "localhost" || clean_host.parse::<IpAddr>().is_ok()
}

fn validate_build_update(u: &BuildHostUpdate) -> Result<(), String> {
    let host = u.host.trim();
    if !host.is_empty() && !is_safe_host(host) {
        return Err(format!("编译机地址不合法: {host}"));
    }
    let user = u.username.trim();
    if !user.is_empty() && !is_safe_username(user) {
        return Err(format!("编译机 SSH 用户名不合法: {user}"));
    }
    let rdir = u.remote_dir.trim();
    if !rdir.is_empty() && !is_safe_remote_path(rdir) {
        return Err(format!("编译机工作目录不合法: {rdir}"));
    }
    Ok(())
}

fn validate_deploy_update(u: &DeployHostUpdate) -> Result<(), String> {
    let host = u.host.trim();
    if !host.is_empty() && !is_safe_host(host) {
        return Err(format!("发布机地址不合法: {host}"));
    }
    let user = u.username.trim();
    if !user.is_empty() && !is_safe_username(user) {
        return Err(format!("发布机 SSH 用户名不合法: {user}"));
    }
    let rdir = u.remote_dir.trim();
    if !rdir.is_empty() && !is_safe_remote_path(rdir) {
        return Err(format!("发布目录不合法: {rdir}"));
    }
    let listen = u.listen.trim();
    if !listen.is_empty() && !is_safe_remote_listen(listen) {
        return Err(format!("监听地址不合法: {listen}（示例：0.0.0.0:3000）"));
    }
    let svc = u.service_name.trim();
    if !svc.is_empty() && !is_safe_service_name(svc) {
        return Err(format!("systemd 服务名不合法: {svc}"));
    }
    let pub_url = u.public_url.trim();
    if !pub_url.is_empty() {
        let parsed =
            url::Url::parse(pub_url).map_err(|_| format!("访问地址格式无效: {pub_url}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!("访问地址仅支持 http/https: {pub_url}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validators_reject_injection_and_accept_lan_listen() {
        assert!(is_safe_remote_listen("0.0.0.0:3000"));
        assert!(is_safe_remote_listen("127.0.0.1:9016"));
        assert!(is_safe_remote_listen("192.168.1.10:3000"));
        assert!(!is_safe_remote_listen("0.0.0.0:0"));
        assert!(!is_safe_remote_listen("bad;rm -rf /"));
        assert!(is_safe_remote_path("/opt/easySwapCash"));
        assert!(!is_safe_remote_path("/"));
        assert!(!is_safe_remote_path("/opt/../etc"));
        assert!(is_safe_service_name("easyswapcash-remote"));
        assert!(!is_safe_service_name("svc;reboot"));
        assert!(is_safe_host("192.168.1.11"));
        assert!(!is_safe_host("-oProxyCommand=bad"));
    }

    #[test]
    fn computes_effective_api_base_url_from_deploy_host() {
        let mut entry = DeployHostEntry {
            host: "192.168.1.10".into(),
            listen: "0.0.0.0:3000".into(),
            ..DeployHostEntry::default()
        };
        assert_eq!(
            entry.effective_api_base_url().as_deref(),
            Some("http://192.168.1.10:3000")
        );

        entry.public_url = "https://node.example.com:8443/sub/".into();
        assert_eq!(
            entry.effective_api_base_url().as_deref(),
            Some("https://node.example.com:8443")
        );

        let empty = DeployHostEntry::default();
        assert_eq!(empty.effective_api_base_url(), None);
    }
}

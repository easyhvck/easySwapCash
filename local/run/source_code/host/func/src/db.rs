use crate::egress::{validate_whitelist_domain, BUILTIN_EGRESS_DOMAINS};
use chrono::{SecondsFormat, Utc};
use easyswapcash_local_shared::{
    AuditEventItem, BackgroundTask, EgressDomainItem, ErrorLog, Project, Transaction, Wallet,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use turso::{params, Builder, Connection, Database, Row};
use uuid::Uuid;

pub enum EgressOpError {
    BadInput(String),
    Db(String),
}

pub fn now_iso_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Debug, Clone)]
pub struct NewWalletRow<'a> {
    pub id: &'a str,
    pub project_id: &'a str,
    pub wallet_type: &'a str,
    pub label: &'a str,
    pub address: &'a str,
    pub private_key: &'a str,
    pub balance: f64,
    pub restore_height: i64,
    pub synced_height: i64,
    pub note: &'a str,
}

#[derive(Debug, Clone)]
pub struct NewTransactionRow<'a> {
    pub project_id: &'a str,
    pub tx_type: &'a str,
    pub from_wallet_id: &'a str,
    pub to_address: &'a str,
    pub amount: f64,
    pub currency: &'a str,
    pub tx_hash: &'a str,
    pub status: &'a str,
    pub detail: &'a str,
}

#[derive(Debug, Clone)]
pub struct NewTaskRow<'a> {
    pub project_id: &'a str,
    pub task_type: &'a str,
    pub status: &'a str,
    pub progress: u32,
    pub total: u32,
    pub message: &'a str,
    pub result: &'a str,
}

#[derive(Debug, Clone)]
pub struct VaultMetaRow {
    pub salt: Vec<u8>,
    pub kdf_m: u32,
    pub kdf_t: u32,
    pub kdf_p: u32,
    pub wrapped_dek: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct WalletSecretRow {
    pub wallet: Wallet,
    pub private_key: String,
}

fn req_str(row: &Row, idx: usize) -> String {
    row.get::<String>(idx).unwrap_or_default()
}

fn opt_str(row: &Row, idx: usize) -> Option<String> {
    row.get::<Option<String>>(idx).ok().flatten()
}

fn req_i64(row: &Row, idx: usize) -> i64 {
    row.get::<i64>(idx).unwrap_or(0)
}

fn req_f64(row: &Row, idx: usize) -> f64 {
    row.get::<f64>(idx).unwrap_or(0.0)
}

#[derive(Clone)]
pub struct HostDb {
    _db: Database,
    conn: Connection,
    tx_guard: Arc<tokio::sync::Mutex<()>>,
}

impl HostDb {
    pub async fn open(db_path: &Path) -> Result<Self, String> {
        let path_str = db_path.to_string_lossy().to_string();
        let db = Builder::new_local(&path_str)
            .build()
            .await
            .map_err(|e| format!("打开 Turso 数据库失败: {e}"))?;
        let conn = db
            .connect()
            .map_err(|e| format!("连接 Turso 数据库失败: {e}"))?;

        for pragma in [
            "PRAGMA journal_mode = WAL;",
            "PRAGMA synchronous = NORMAL;",
            "PRAGMA busy_timeout = 5000;",
            "PRAGMA foreign_keys = ON;",
        ] {
            let mut rows = conn
                .query(pragma, ())
                .await
                .map_err(|e| format!("初始化 {pragma} 失败: {e}"))?;
            if let Err(e) = rows.next().await {
                return Err(format!("读取 {pragma} 结果失败: {e}"));
            }
        }

        let instance = Self {
            _db: db,
            conn,
            tx_guard: Arc::new(tokio::sync::Mutex::new(())),
        };
        instance.migrate().await?;
        Ok(instance)
    }

    pub async fn lock_tx(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.tx_guard.lock().await
    }

    pub async fn begin_immediate(&self) -> Result<(), String> {
        self.conn
            .execute("BEGIN IMMEDIATE", ())
            .await
            .map(|_| ())
            .map_err(|e| format!("开启数据库事务失败: {e}"))
    }

    pub async fn commit_tx(&self) -> Result<(), String> {
        self.conn
            .execute("COMMIT", ())
            .await
            .map(|_| ())
            .map_err(|e| format!("提交数据库事务失败: {e}"))
    }

    pub async fn rollback_tx(&self) {
        if let Err(e) = self.conn.execute("ROLLBACK", ()).await {
            eprintln!("✗ [local-host] 回滚事务失败: {e}");
        }
    }

    pub async fn checkpoint_passive(&self) {
        match self.conn.query("PRAGMA wal_checkpoint(PASSIVE);", ()).await {
            Ok(mut rows) => {
                if let Err(e) = rows.next().await {
                    eprintln!("✗ [local-host] 读取 WAL checkpoint 结果失败: {e}");
                }
            }
            Err(e) => eprintln!("✗ [local-host] 执行 WAL checkpoint 失败: {e}"),
        }
    }

    #[cfg(test)]
    pub async fn integrity_check(&self) -> Result<String, String> {
        let mut rows = self
            .conn
            .query("PRAGMA integrity_check;", ())
            .await
            .map_err(|e| format!("执行 integrity_check 失败: {e}"))?;
        match rows
            .next()
            .await
            .map_err(|e| format!("读取 integrity_check 结果失败: {e}"))?
        {
            Some(row) => Ok(req_str(&row, 0)),
            None => Err("integrity_check 无返回".into()),
        }
    }

    async fn schema_version(&self) -> i64 {
        if let Ok(mut rows) = self
            .conn
            .query("SELECT COALESCE(MAX(version), 0) FROM schema_migrations", ())
            .await
        {
            if let Ok(Some(row)) = rows.next().await {
                return req_i64(&row, 0);
            }
        }
        0
    }

    async fn migrate(&self) -> Result<(), String> {
        self.conn
            .execute(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    applied_at TEXT NOT NULL
                )",
                (),
            )
            .await
            .map_err(|e| format!("创建 schema_migrations 失败: {e}"))?;

        let cur = self.schema_version().await;
        if cur < 1 {
            let ddls = [
                "CREATE TABLE IF NOT EXISTS projects (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    note TEXT NOT NULL DEFAULT '',
                    kind TEXT NOT NULL DEFAULT 'swap',
                    status TEXT NOT NULL DEFAULT 'created',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                )",
                "CREATE TABLE IF NOT EXISTS wallets (
                    id TEXT PRIMARY KEY,
                    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                    wallet_type TEXT NOT NULL,
                    label TEXT NOT NULL,
                    address TEXT NOT NULL,
                    private_key TEXT NOT NULL DEFAULT '',
                    balance REAL NOT NULL DEFAULT 0.0,
                    created_at TEXT NOT NULL,
                    restore_height INTEGER NOT NULL DEFAULT 0,
                    synced_height INTEGER NOT NULL DEFAULT 0,
                    unlocked_balance REAL NOT NULL DEFAULT 0.0,
                    synced_at TEXT NOT NULL DEFAULT '',
                    note TEXT NOT NULL DEFAULT ''
                )",
                "CREATE TABLE IF NOT EXISTS transactions (
                    id TEXT PRIMARY KEY,
                    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                    tx_type TEXT NOT NULL,
                    from_wallet_id TEXT NOT NULL DEFAULT '',
                    to_address TEXT NOT NULL DEFAULT '',
                    amount REAL NOT NULL DEFAULT 0.0,
                    currency TEXT NOT NULL DEFAULT '',
                    tx_hash TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT 'pending',
                    detail TEXT NOT NULL DEFAULT '{}',
                    created_at TEXT NOT NULL
                )",
                "CREATE TABLE IF NOT EXISTS background_tasks (
                    id TEXT PRIMARY KEY,
                    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                    task_type TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'running',
                    progress INTEGER NOT NULL DEFAULT 0,
                    total INTEGER NOT NULL DEFAULT 0,
                    message TEXT NOT NULL DEFAULT '',
                    result TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                )",
                "CREATE TABLE IF NOT EXISTS error_logs (
                    id TEXT PRIMARY KEY,
                    project_id TEXT,
                    level TEXT NOT NULL DEFAULT 'error',
                    source TEXT NOT NULL DEFAULT '',
                    message TEXT NOT NULL,
                    detail TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL
                )",
                "CREATE TABLE IF NOT EXISTS vault_meta (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    salt TEXT NOT NULL,
                    kdf_m INTEGER NOT NULL,
                    kdf_t INTEGER NOT NULL,
                    kdf_p INTEGER NOT NULL,
                    wrapped_dek TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                )",
                "CREATE TABLE IF NOT EXISTS egress_domains (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    domain TEXT NOT NULL UNIQUE,
                    note TEXT NOT NULL DEFAULT '',
                    enabled INTEGER NOT NULL DEFAULT 1,
                    created_at TEXT NOT NULL
                )",
                "CREATE TABLE IF NOT EXISTS audit_events (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    action TEXT NOT NULL,
                    detail TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL
                )",
                "CREATE INDEX IF NOT EXISTS idx_wallets_project ON wallets(project_id)",
                "CREATE INDEX IF NOT EXISTS idx_tx_project ON transactions(project_id)",
                "CREATE INDEX IF NOT EXISTS idx_tasks_project ON background_tasks(project_id)",
                "CREATE INDEX IF NOT EXISTS idx_logs_created ON error_logs(created_at)",
            ];
            for sql in ddls {
                self.conn
                    .execute(sql, ())
                    .await
                    .map_err(|e| format!("执行迁移 DDL 失败: {e}"))?;
            }
            let now = now_iso_utc();
            self.conn
                .execute(
                    "INSERT OR IGNORE INTO schema_migrations (version, name, applied_at) VALUES (1, 'v1_initial_four_zone_schema', ?1)",
                    params![now],
                )
                .await
                .map_err(|e| format!("写入迁移版本失败: {e}"))?;
        }
        if cur < 2 {
            self.conn
                .execute(
                    "CREATE TABLE IF NOT EXISTS ui_prefs (
                        key TEXT PRIMARY KEY,
                        value TEXT NOT NULL DEFAULT '',
                        updated_at TEXT NOT NULL
                    )",
                    (),
                )
                .await
                .map_err(|e| format!("创建 ui_prefs 表失败: {e}"))?;
            let now = now_iso_utc();
            self.conn
                .execute(
                    "INSERT OR IGNORE INTO schema_migrations (version, name, applied_at) VALUES (2, 'v2_ui_prefs_table', ?1)",
                    params![now],
                )
                .await
                .map_err(|e| format!("写入迁移版本 2 失败: {e}"))?;
        }
        Ok(())
    }

    pub async fn record_audit(&self, action: &str, detail: &str) {
        let now = now_iso_utc();
        if let Err(e) = self
            .conn
            .execute(
                "INSERT INTO audit_events (action, detail, created_at) VALUES (?1, ?2, ?3)",
                params![action.to_string(), detail.to_string(), now],
            )
            .await
        {
            eprintln!("✗ [local-host] 写入审计日志失败 ({action}): {e}");
        }
    }

    pub async fn list_audit_events(&self, limit: i64) -> Result<Vec<AuditEventItem>, String> {
        let cap = limit.clamp(1, 200);
        let mut rows = self
            .conn
            .query(
                "SELECT id, action, detail, created_at FROM audit_events ORDER BY id DESC LIMIT ?1",
                params![cap],
            )
            .await
            .map_err(|e| format!("查询审计日志失败: {e}"))?;
        let mut out = Vec::new();
        while let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取审计日志行失败: {e}"))?
        {
            out.push(AuditEventItem {
                id: req_i64(&r, 0),
                action: req_str(&r, 1),
                detail: req_str(&r, 2),
                created_at: req_str(&r, 3),
            });
        }
        Ok(out)
    }

    pub async fn insert_log(
        &self,
        project_id: Option<&str>,
        level: &str,
        source: &str,
        message: &str,
        detail: &str,
    ) {
        let id = Uuid::new_v4().to_string();
        let now = now_iso_utc();
        let pid = project_id.map(str::to_string);
        if let Err(e) = self
            .conn
            .execute(
                "INSERT INTO error_logs (id, project_id, level, source, message, detail, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    id,
                    pid,
                    level.to_string(),
                    source.to_string(),
                    message.to_string(),
                    detail.to_string(),
                    now
                ],
            )
            .await
        {
            eprintln!("✗ [local-host] 写入错误日志失败 ({source}): {e}");
        }
    }

    pub async fn list_logs(
        &self,
        project_id: Option<&str>,
        level: Option<&str>,
        q: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ErrorLog>, String> {
        let cap = limit.clamp(1, 500);
        let off = offset.max(0);
        let pid_filter = project_id.unwrap_or("").trim().to_string();
        let lvl_filter = level.unwrap_or("").trim().to_string();
        let kw_pattern = match q.map(str::trim).filter(|s| !s.is_empty()) {
            Some(kw) => format!("%{}%", kw.to_ascii_lowercase()),
            None => String::new(),
        };
        let mut rows = self
            .conn
            .query(
                "SELECT id, project_id, level, source, message, detail, created_at
                 FROM error_logs
                 WHERE (?1 = '' OR project_id = ?1)
                   AND (?2 = '' OR level = ?2)
                   AND (?3 = '' OR lower(message) LIKE ?3 OR lower(source) LIKE ?3 OR lower(detail) LIKE ?3)
                 ORDER BY created_at DESC
                 LIMIT ?4 OFFSET ?5",
                params![pid_filter, lvl_filter, kw_pattern, cap, off],
            )
            .await
            .map_err(|e| format!("查询日志失败: {e}"))?;
        let mut out = Vec::new();
        while let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取日志行失败: {e}"))?
        {
            out.push(ErrorLog {
                id: req_str(&r, 0),
                project_id: opt_str(&r, 1),
                level: req_str(&r, 2),
                source: req_str(&r, 3),
                message: req_str(&r, 4),
                detail: req_str(&r, 5),
                created_at: req_str(&r, 6),
            });
        }
        Ok(out)
    }

    pub async fn create_project(
        &self,
        name: &str,
        note: &str,
        kind: &str,
    ) -> Result<Project, String> {
        let id = Uuid::new_v4().to_string();
        let now = now_iso_utc();
        let k = if kind == "trade" { "trade" } else { "swap" };
        self.conn
            .execute(
                "INSERT INTO projects (id, name, note, kind, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'created', ?5, ?5)",
                params![id.clone(), name.to_string(), note.to_string(), k.to_string(), now.clone()],
            )
            .await
            .map_err(|e| format!("创建项目失败: {e}"))?;
        self.insert_log(Some(&id), "info", "project", "项目创建成功", "").await;
        Ok(Project {
            id,
            name: name.to_string(),
            note: note.to_string(),
            kind: k.to_string(),
            status: "created".to_string(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn list_projects(&self, kind: Option<&str>) -> Result<Vec<Project>, String> {
        let mut rows = match kind.filter(|s| !s.is_empty()) {
            Some(k) => self
                .conn
                .query(
                    "SELECT id, name, note, kind, status, created_at, updated_at FROM projects WHERE kind = ?1 ORDER BY created_at DESC",
                    params![k.to_string()],
                )
                .await
                .map_err(|e| format!("查询项目失败: {e}"))?,
            None => self
                .conn
                .query(
                    "SELECT id, name, note, kind, status, created_at, updated_at FROM projects ORDER BY created_at DESC",
                    (),
                )
                .await
                .map_err(|e| format!("查询项目失败: {e}"))?,
        };
        let mut out = Vec::new();
        while let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取项目行失败: {e}"))?
        {
            out.push(Project {
                id: req_str(&r, 0),
                name: req_str(&r, 1),
                note: req_str(&r, 2),
                kind: req_str(&r, 3),
                status: req_str(&r, 4),
                created_at: req_str(&r, 5),
                updated_at: req_str(&r, 6),
            });
        }
        Ok(out)
    }

    pub async fn get_project(&self, id: &str) -> Result<Option<Project>, String> {
        let mut rows = self
            .conn
            .query(
                "SELECT id, name, note, kind, status, created_at, updated_at FROM projects WHERE id = ?1",
                params![id.to_string()],
            )
            .await
            .map_err(|e| format!("查询项目详情失败: {e}"))?;
        if let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取项目详情行失败: {e}"))?
        {
            return Ok(Some(Project {
                id: req_str(&r, 0),
                name: req_str(&r, 1),
                note: req_str(&r, 2),
                kind: req_str(&r, 3),
                status: req_str(&r, 4),
                created_at: req_str(&r, 5),
                updated_at: req_str(&r, 6),
            }));
        }
        Ok(None)
    }

    pub async fn update_project(&self, id: &str, name: &str, note: &str) -> Result<bool, String> {
        let now = now_iso_utc();
        let n = self
            .conn
            .execute(
                "UPDATE projects SET name = ?1, note = ?2, updated_at = ?3 WHERE id = ?4",
                params![name.to_string(), note.to_string(), now, id.to_string()],
            )
            .await
            .map_err(|e| format!("更新项目失败: {e}"))?;
        Ok(n > 0)
    }

    pub async fn update_project_status(&self, id: &str, status: &str) -> Result<(), String> {
        let now = now_iso_utc();
        self.conn
            .execute(
                "UPDATE projects SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![status.to_string(), now, id.to_string()],
            )
            .await
            .map(|_| ())
            .map_err(|e| format!("更新项目状态失败: {e}"))
    }

    pub async fn delete_project(&self, id: &str) -> Result<bool, String> {
        let n = self
            .conn
            .execute(
                "DELETE FROM projects WHERE id = ?1",
                params![id.to_string()],
            )
            .await
            .map_err(|e| format!("删除项目失败: {e}"))?;
        Ok(n > 0)
    }

    pub async fn insert_wallet(&self, row: NewWalletRow<'_>) -> Result<Wallet, String> {
        let now = now_iso_utc();
        self.conn
            .execute(
                "INSERT INTO wallets (id, project_id, wallet_type, label, address, private_key, balance, created_at, restore_height, synced_height, unlocked_balance, synced_at, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?7, ?8, ?11)",
                params![
                    row.id.to_string(),
                    row.project_id.to_string(),
                    row.wallet_type.to_string(),
                    row.label.to_string(),
                    row.address.to_string(),
                    row.private_key.to_string(),
                    row.balance,
                    now.clone(),
                    row.restore_height,
                    row.synced_height,
                    row.note.to_string()
                ],
            )
            .await
            .map_err(|e| format!("创建钱包记录失败: {e}"))?;
        Ok(Wallet {
            id: row.id.to_string(),
            project_id: row.project_id.to_string(),
            wallet_type: row.wallet_type.to_string(),
            label: row.label.to_string(),
            address: row.address.to_string(),
            balance: row.balance,
            created_at: now.clone(),
            restore_height: row.restore_height,
            synced_height: row.synced_height,
            unlocked_balance: row.balance,
            synced_at: now,
            note: row.note.to_string(),
        })
    }

    pub async fn list_wallets(&self, project_id: &str) -> Result<Vec<Wallet>, String> {
        let mut rows = self
            .conn
            .query(
                "SELECT id, project_id, wallet_type, label, address, balance, created_at, restore_height, synced_height, unlocked_balance, synced_at, note FROM wallets WHERE project_id = ?1 ORDER BY created_at ASC",
                params![project_id.to_string()],
            )
            .await
            .map_err(|e| format!("查询钱包列表失败: {e}"))?;
        let mut out = Vec::new();
        while let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取钱包行失败: {e}"))?
        {
            out.push(Wallet {
                id: req_str(&r, 0),
                project_id: req_str(&r, 1),
                wallet_type: req_str(&r, 2),
                label: req_str(&r, 3),
                address: req_str(&r, 4),
                balance: req_f64(&r, 5),
                created_at: req_str(&r, 6),
                restore_height: req_i64(&r, 7),
                synced_height: req_i64(&r, 8),
                unlocked_balance: req_f64(&r, 9),
                synced_at: req_str(&r, 10),
                note: req_str(&r, 11),
            });
        }
        Ok(out)
    }

    pub async fn get_wallet_with_secret(
        &self,
        project_id: &str,
        wallet_id: &str,
    ) -> Result<Option<WalletSecretRow>, String> {
        let mut rows = self
            .conn
            .query(
                "SELECT id, project_id, wallet_type, label, address, private_key, balance, created_at, restore_height, synced_height, unlocked_balance, synced_at, note FROM wallets WHERE id = ?1 AND project_id = ?2",
                params![wallet_id.to_string(), project_id.to_string()],
            )
            .await
            .map_err(|e| format!("查询钱包失败: {e}"))?;
        if let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取钱包详情行失败: {e}"))?
        {
            return Ok(Some(WalletSecretRow {
                wallet: Wallet {
                    id: req_str(&r, 0),
                    project_id: req_str(&r, 1),
                    wallet_type: req_str(&r, 2),
                    label: req_str(&r, 3),
                    address: req_str(&r, 4),
                    balance: req_f64(&r, 6),
                    created_at: req_str(&r, 7),
                    restore_height: req_i64(&r, 8),
                    synced_height: req_i64(&r, 9),
                    unlocked_balance: req_f64(&r, 10),
                    synced_at: req_str(&r, 11),
                    note: req_str(&r, 12),
                },
                private_key: req_str(&r, 5),
            }));
        }
        Ok(None)
    }

    pub async fn update_wallet_meta(
        &self,
        project_id: &str,
        wallet_id: &str,
        label: &str,
        note: &str,
    ) -> Result<bool, String> {
        let n = self
            .conn
            .execute(
                "UPDATE wallets SET label = ?1, note = ?2 WHERE id = ?3 AND project_id = ?4",
                params![
                    label.to_string(),
                    note.to_string(),
                    wallet_id.to_string(),
                    project_id.to_string()
                ],
            )
            .await
            .map_err(|e| format!("更新钱包备注失败: {e}"))?;
        Ok(n > 0)
    }

    pub async fn update_wallet_balance(
        &self,
        wallet_id: &str,
        balance: f64,
        unlocked_balance: f64,
        synced_height: i64,
    ) -> Result<(), String> {
        let now = now_iso_utc();
        self.conn
            .execute(
                "UPDATE wallets SET balance = ?1, unlocked_balance = ?2, synced_height = ?3, synced_at = ?4 WHERE id = ?5",
                params![balance, unlocked_balance, synced_height, now, wallet_id.to_string()],
            )
            .await
            .map(|_| ())
            .map_err(|e| format!("更新钱包余额失败: {e}"))
    }

    pub async fn list_unencrypted_wallets(&self) -> Result<Vec<(String, String)>, String> {
        let mut rows = self
            .conn
            .query(
                "SELECT id, private_key FROM wallets WHERE private_key != '' AND private_key NOT LIKE 'enc1:%'",
                (),
            )
            .await
            .map_err(|e| format!("查询未加密钱包失败: {e}"))?;
        let mut out = Vec::new();
        while let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取未加密钱包行失败: {e}"))?
        {
            out.push((req_str(&r, 0), req_str(&r, 1)));
        }
        Ok(out)
    }

    pub async fn update_wallet_secret(&self, wallet_id: &str, enc: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE wallets SET private_key = ?1 WHERE id = ?2",
                params![enc.to_string(), wallet_id.to_string()],
            )
            .await
            .map(|_| ())
            .map_err(|e| format!("更新钱包密文失败: {e}"))
    }

    pub async fn insert_transaction(&self, row: NewTransactionRow<'_>) -> Result<Transaction, String> {
        let id = Uuid::new_v4().to_string();
        let now = now_iso_utc();
        self.conn
            .execute(
                "INSERT INTO transactions (id, project_id, tx_type, from_wallet_id, to_address, amount, currency, tx_hash, status, detail, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    id.clone(),
                    row.project_id.to_string(),
                    row.tx_type.to_string(),
                    row.from_wallet_id.to_string(),
                    row.to_address.to_string(),
                    row.amount,
                    row.currency.to_string(),
                    row.tx_hash.to_string(),
                    row.status.to_string(),
                    row.detail.to_string(),
                    now.clone()
                ],
            )
            .await
            .map_err(|e| format!("写入交易记录失败: {e}"))?;
        Ok(Transaction {
            id,
            project_id: row.project_id.to_string(),
            tx_type: row.tx_type.to_string(),
            from_wallet_id: row.from_wallet_id.to_string(),
            to_address: row.to_address.to_string(),
            amount: row.amount,
            currency: row.currency.to_string(),
            tx_hash: row.tx_hash.to_string(),
            status: row.status.to_string(),
            detail: row.detail.to_string(),
            created_at: now,
        })
    }

    pub async fn list_transactions(&self, project_id: &str) -> Result<Vec<Transaction>, String> {
        let mut rows = self
            .conn
            .query(
                "SELECT id, project_id, tx_type, from_wallet_id, to_address, amount, currency, tx_hash, status, detail, created_at FROM transactions WHERE project_id = ?1 ORDER BY created_at DESC",
                params![project_id.to_string()],
            )
            .await
            .map_err(|e| format!("查询交易记录失败: {e}"))?;
        let mut out = Vec::new();
        while let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取交易记录行失败: {e}"))?
        {
            out.push(Transaction {
                id: req_str(&r, 0),
                project_id: req_str(&r, 1),
                tx_type: req_str(&r, 2),
                from_wallet_id: req_str(&r, 3),
                to_address: req_str(&r, 4),
                amount: req_f64(&r, 5),
                currency: req_str(&r, 6),
                tx_hash: req_str(&r, 7),
                status: req_str(&r, 8),
                detail: req_str(&r, 9),
                created_at: req_str(&r, 10),
            });
        }
        Ok(out)
    }

    pub async fn update_transaction_status(
        &self,
        tx_id: &str,
        status: &str,
        detail: &str,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE transactions SET status = ?1, detail = ?2 WHERE id = ?3",
                params![status.to_string(), detail.to_string(), tx_id.to_string()],
            )
            .await
            .map(|_| ())
            .map_err(|e| format!("更新交易状态失败: {e}"))
    }

    pub async fn list_wallet_file_labels(&self) -> std::collections::HashMap<String, String> {
        let mut map = std::collections::HashMap::new();
        if let Ok(mut rows) = self
            .conn
            .query("SELECT id, label, private_key FROM wallets WHERE wallet_type LIKE 'xmr_%'", ())
            .await
        {
            while let Ok(Some(r)) = rows.next().await {
                let wid = req_str(&r, 0);
                let label = req_str(&r, 1);
                let pk = req_str(&r, 2);
                map.insert(format!("xmr_{wid}"), label.clone());
                if !pk.starts_with(crate::vault::ENC_TAG) {
                    if let Some(fname) = pk.split(':').next().filter(|s| !s.is_empty()) {
                        map.insert(fname.to_string(), label);
                    }
                }
            }
        }
        map
    }

    pub async fn create_task(&self, row: NewTaskRow<'_>) -> Result<BackgroundTask, String> {
        let id = Uuid::new_v4().to_string();
        let now = now_iso_utc();
        self.conn
            .execute(
                "INSERT INTO background_tasks (id, project_id, task_type, status, progress, total, message, result, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![
                    id.clone(),
                    row.project_id.to_string(),
                    row.task_type.to_string(),
                    row.status.to_string(),
                    i64::from(row.progress),
                    i64::from(row.total),
                    row.message.to_string(),
                    row.result.to_string(),
                    now.clone()
                ],
            )
            .await
            .map_err(|e| format!("记录任务失败: {e}"))?;
        Ok(BackgroundTask {
            id,
            project_id: row.project_id.to_string(),
            task_type: row.task_type.to_string(),
            status: row.status.to_string(),
            progress: row.progress,
            total: row.total,
            message: row.message.to_string(),
            result: row.result.to_string(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn list_tasks(&self, project_id: Option<&str>) -> Result<Vec<BackgroundTask>, String> {
        let mut rows = match project_id {
            Some(pid) => self
                .conn
                .query(
                    "SELECT id, project_id, task_type, status, progress, total, message, result, created_at, updated_at FROM background_tasks WHERE project_id = ?1 ORDER BY created_at DESC LIMIT 100",
                    params![pid.to_string()],
                )
                .await
                .map_err(|e| format!("查询项目任务失败: {e}"))?,
            None => self
                .conn
                .query(
                    "SELECT id, project_id, task_type, status, progress, total, message, result, created_at, updated_at FROM background_tasks ORDER BY created_at DESC LIMIT 100",
                    (),
                )
                .await
                .map_err(|e| format!("查询全局任务失败: {e}"))?,
        };
        let mut out = Vec::new();
        while let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取任务行失败: {e}"))?
        {
            out.push(BackgroundTask {
                id: req_str(&r, 0),
                project_id: req_str(&r, 1),
                task_type: req_str(&r, 2),
                status: req_str(&r, 3),
                progress: u32::try_from(req_i64(&r, 4)).unwrap_or(0),
                total: u32::try_from(req_i64(&r, 5)).unwrap_or(0),
                message: req_str(&r, 6),
                result: req_str(&r, 7),
                created_at: req_str(&r, 8),
                updated_at: req_str(&r, 9),
            });
        }
        Ok(out)
    }

    pub async fn cancel_task(&self, id: &str) -> Result<bool, String> {
        let now = now_iso_utc();
        let n = self
            .conn
            .execute(
                "UPDATE background_tasks SET status = 'cancelled', message = '已取消', updated_at = ?1 WHERE id = ?2 AND status IN ('pending', 'running')",
                params![now, id.to_string()],
            )
            .await
            .map_err(|e| format!("取消任务失败: {e}"))?;
        Ok(n > 0)
    }

    pub async fn load_vault_meta(&self) -> Result<Option<VaultMetaRow>, String> {
        let mut rows = self
            .conn
            .query(
                "SELECT salt, kdf_m, kdf_t, kdf_p, wrapped_dek FROM vault_meta WHERE id = 1",
                (),
            )
            .await
            .map_err(|e| format!("查询保险库元数据失败: {e}"))?;
        if let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取保险库元数据行失败: {e}"))?
        {
            let salt = match r.get::<Vec<u8>>(0) {
                Ok(b) => b,
                Err(_) => {
                    let salt_hex = req_str(&r, 0);
                    hex::decode(&salt_hex).map_err(|_| "保险库盐解码失败".to_string())?
                }
            };
            let wrapped_dek = match r.get::<Vec<u8>>(4) {
                Ok(b) => b,
                Err(_) => {
                    let wrapped_hex = req_str(&r, 4);
                    hex::decode(&wrapped_hex).map_err(|_| "保险库 DEK 解码失败".to_string())?
                }
            };
            return Ok(Some(VaultMetaRow {
                salt,
                kdf_m: u32::try_from(req_i64(&r, 1)).unwrap_or(65536),
                kdf_t: u32::try_from(req_i64(&r, 2)).unwrap_or(3),
                kdf_p: u32::try_from(req_i64(&r, 3)).unwrap_or(1),
                wrapped_dek,
            }));
        }
        Ok(None)
    }

    pub async fn insert_vault_meta_strict(
        &self,
        salt: &[u8],
        m: u32,
        t: u32,
        p: u32,
        wrapped: &[u8],
    ) -> Result<(), String> {
        let now = now_iso_utc();
        self.conn
            .execute(
                "INSERT INTO vault_meta (id, salt, kdf_m, kdf_t, kdf_p, wrapped_dek, created_at, updated_at)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![
                    hex::encode(salt),
                    i64::from(m),
                    i64::from(t),
                    i64::from(p),
                    hex::encode(wrapped),
                    now
                ],
            )
            .await
            .map_err(|e| format!("初始化保险库元数据失败: {e}"))?;
        Ok(())
    }

    pub async fn save_vault_meta(
        &self,
        salt: &[u8],
        m: u32,
        t: u32,
        p: u32,
        wrapped: &[u8],
    ) -> Result<(), String> {
        let now = now_iso_utc();
        self.conn
            .execute(
                "UPDATE vault_meta
                 SET salt = ?1, kdf_m = ?2, kdf_t = ?3, kdf_p = ?4, wrapped_dek = ?5, updated_at = ?6
                 WHERE id = 1",
                params![
                    hex::encode(salt),
                    i64::from(m),
                    i64::from(t),
                    i64::from(p),
                    hex::encode(wrapped),
                    now
                ],
            )
            .await
            .map_err(|e| format!("更新保险库元数据失败: {e}"))?;
        Ok(())
    }

    pub async fn list_egress_domains(&self) -> Result<Vec<EgressDomainItem>, String> {
        let mut out: Vec<EgressDomainItem> = BUILTIN_EGRESS_DOMAINS
            .iter()
            .enumerate()
            .map(|(idx, (d, note))| EgressDomainItem {
                id: -(i64::try_from(idx).unwrap_or(0) + 1),
                domain: (*d).to_string(),
                note: (*note).to_string(),
                enabled: true,
                builtin: true,
                created_at: "2026-01-01T00:00:00Z".to_string(),
            })
            .collect();

        let mut rows = self
            .conn
            .query(
                "SELECT id, domain, note, enabled, created_at FROM egress_domains ORDER BY id DESC",
                (),
            )
            .await
            .map_err(|e| format!("查询出站白名单失败: {e}"))?;
        while let Some(r) = rows
            .next()
            .await
            .map_err(|e| format!("读取出站白名单行失败: {e}"))?
        {
            out.push(EgressDomainItem {
                id: req_i64(&r, 0),
                domain: req_str(&r, 1),
                note: req_str(&r, 2),
                enabled: req_i64(&r, 3) != 0,
                builtin: false,
                created_at: req_str(&r, 4),
            });
        }
        Ok(out)
    }

    pub async fn extra_enabled_domains(&self) -> Vec<String> {
        let mut out = Vec::new();
        match self
            .conn
            .query("SELECT domain FROM egress_domains WHERE enabled = 1", ())
            .await
        {
            Ok(mut rows) => loop {
                match rows.next().await {
                    Ok(Some(r)) => {
                        let d = req_str(&r, 0);
                        if !d.is_empty() {
                            out.push(d);
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        eprintln!("✗ [local-host] 读取额外白名单行失败: {e}");
                        break;
                    }
                }
            },
            Err(e) => eprintln!("✗ [local-host] 查询额外白名单失败: {e}"),
        }
        out
    }

    pub async fn add_egress_domain(
        &self,
        domain: &str,
        note: &str,
    ) -> Result<EgressDomainItem, EgressOpError> {
        let cleaned = validate_whitelist_domain(domain).map_err(EgressOpError::BadInput)?;
        let now = now_iso_utc();
        if let Err(e) = self
            .conn
            .execute(
                "INSERT INTO egress_domains (domain, note, enabled, created_at) VALUES (?1, ?2, 1, ?3)",
                params![cleaned.clone(), note.trim().to_string(), now.clone()],
            )
            .await
        {
            let msg = e.to_string();
            if msg.contains("UNIQUE") || msg.contains("unique") {
                return Err(EgressOpError::BadInput(format!("域名 {cleaned} 已在白名单中")));
            }
            return Err(EgressOpError::Db(format!("添加出站白名单失败: {msg}")));
        }
        self.record_audit("EGRESS_ADD", &cleaned).await;
        let mut rows = self
            .conn
            .query(
                "SELECT id FROM egress_domains WHERE domain = ?1",
                params![cleaned.clone()],
            )
            .await
            .map_err(|e| EgressOpError::Db(format!("查询新增域名失败: {e}")))?;
        let id = match rows
            .next()
            .await
            .map_err(|e| EgressOpError::Db(format!("读取新增域名 ID 失败: {e}")))?
        {
            Some(r) => req_i64(&r, 0),
            None => 0,
        };
        Ok(EgressDomainItem {
            id,
            domain: cleaned,
            note: note.trim().to_string(),
            enabled: true,
            builtin: false,
            created_at: now,
        })
    }

    pub async fn delete_egress_domain(&self, id: i64) -> Result<bool, EgressOpError> {
        if id <= 0 {
            return Err(EgressOpError::BadInput("内置白名单域名不可删除".to_string()));
        }
        let n = self
            .conn
            .execute("DELETE FROM egress_domains WHERE id = ?1", params![id])
            .await
            .map_err(|e| EgressOpError::Db(format!("删除出站白名单失败: {e}")))?;
        if n > 0 {
            self.record_audit("EGRESS_DEL", &format!("id={id}")).await;
        }
        Ok(n > 0)
    }

    pub async fn get_ui_pref(&self, key: &str) -> Result<String, String> {
        let mut rows = self
            .conn
            .query("SELECT value FROM ui_prefs WHERE key = ?1", params![key.to_string()])
            .await
            .map_err(|e| format!("查询界面偏好失败: {e}"))?;
        match rows
            .next()
            .await
            .map_err(|e| format!("读取界面偏好失败: {e}"))?
        {
            Some(r) => Ok(req_str(&r, 0)),
            None => Ok(String::new()),
        }
    }

    pub async fn set_ui_pref(&self, key: &str, value: &str) -> Result<(), String> {
        let now = now_iso_utc();
        self.conn
            .execute(
                "INSERT INTO ui_prefs (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key.to_string(), value.to_string(), now],
            )
            .await
            .map_err(|e| format!("保存界面偏好失败: {e}"))?;
        Ok(())
    }

    pub async fn update_wallet_restore_height(
        &self,
        project_id: &str,
        wallet_id: &str,
        restore_height: i64,
    ) -> Result<bool, String> {
        let n = self
            .conn
            .execute(
                "UPDATE wallets SET restore_height = ?1 WHERE id = ?2 AND project_id = ?3",
                params![restore_height, wallet_id.to_string(), project_id.to_string()],
            )
            .await
            .map_err(|e| format!("更新恢复高度失败: {e}"))?;
        Ok(n > 0)
    }

    pub async fn upsert_usdt_wallet(
        &self,
        project_id: &str,
        address: &str,
        label: &str,
    ) -> Result<Wallet, String> {
        let existing = self.list_wallets(project_id).await?;
        if let Some(w) = existing.into_iter().find(|w| w.wallet_type == "usdt_trc20") {
            self.conn
                .execute(
                    "UPDATE wallets SET address = ?1, label = ?2 WHERE id = ?3 AND project_id = ?4",
                    params![
                        address.to_string(),
                        label.to_string(),
                        w.id.clone(),
                        project_id.to_string()
                    ],
                )
                .await
                .map_err(|e| format!("更新 USDT 地址失败: {e}"))?;
            let mut updated = w;
            updated.address = address.to_string();
            updated.label = label.to_string();
            return Ok(updated);
        }
        let wid = Uuid::new_v4().to_string();
        self.insert_wallet(NewWalletRow {
            id: &wid,
            project_id,
            wallet_type: "usdt_trc20",
            label,
            address,
            private_key: "",
            balance: 0.0,
            restore_height: 0,
            synced_height: 0,
            note: "TRC20 USDT 监控地址",
        })
        .await
    }

    pub async fn project_name_map(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        if let Ok(list) = self.list_projects(None).await {
            for p in list {
                map.insert(p.id, p.name);
            }
        }
        map
    }

    pub async fn tx_exists_by_hash(&self, project_id: &str, tx_hash: &str) -> bool {
        if let Ok(mut rows) = self
            .conn
            .query(
                "SELECT 1 FROM transactions WHERE project_id = ?1 AND tx_hash = ?2 LIMIT 1",
                params![project_id.to_string(), tx_hash.to_string()],
            )
            .await
        {
            return matches!(rows.next().await, Ok(Some(_)));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn turso_migration_is_idempotent_and_cascades_project_delete() {
        let tmp_path = std::env::temp_dir().join(format!(
            "easyswapcash_test_{}.db",
            Uuid::new_v4()
        ));
        let db1 = HostDb::open(&tmp_path).await.unwrap();
        assert_eq!(db1.integrity_check().await.unwrap(), "ok");
        // Re-open to verify idempotent schema_migrations
        let db2 = HostDb::open(&tmp_path).await.unwrap();
        let proj = db2.create_project("Test Flow", "note", "swap").await.unwrap();
        assert!(proj.created_at.ends_with('Z'));
        let w = db2
            .insert_wallet(NewWalletRow {
                id: "w-1",
                project_id: &proj.id,
                wallet_type: "xmr_dirty",
                label: "源 XMR",
                address: "44testaddress",
                private_key: "seed",
                balance: 1.5,
                restore_height: 100,
                synced_height: 100,
                note: "",
            })
            .await
            .unwrap();
        assert_eq!(w.id, "w-1");
        assert_eq!(db2.list_wallets(&proj.id).await.unwrap().len(), 1);
        assert!(db2.delete_project(&proj.id).await.unwrap());
        assert!(db2.list_wallets(&proj.id).await.unwrap().is_empty());
        db2.checkpoint_passive().await;
        for suffix in ["", "-wal", "-shm"] {
            let p = std::path::PathBuf::from(format!("{}{}", tmp_path.display(), suffix));
            if p.exists() {
                std::fs::remove_file(p).unwrap();
            }
        }
    }
}

use super::{err_resp, ok_envelope, warn_if_err, AppRuntime};
use crate::db::{now_iso_utc, NewTransactionRow};
use crate::monerod::MonerodRpc;
use easyswapcash_local_shared::{
    HostRpcResp, NodePoolSnapshot, NodeSyncInfoData, ServerIpData, StartSwapReq,
    SwapOrderCurrency, SwapOrderData, SwapPriceData, SwapQuoteLeg,
};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::time::Instant;

type HmacSha256 = Hmac<Sha256>;

fn fmt_6(v: f64) -> String {
    format!("{:.6}", (v * 1_000_000.0).round() / 1_000_000.0)
}

fn json_to_string_num(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => "0".to_string(),
    }
}

fn parse_order_currency(v: Option<&Value>) -> Option<SwapOrderCurrency> {
    let obj = v?;
    Some(SwapOrderCurrency {
        code: obj.get("code").and_then(Value::as_str).unwrap_or("").to_string(),
        amount: json_to_string_num(obj.get("amount")),
        address: obj.get("address").and_then(Value::as_str).unwrap_or("").to_string(),
        tag: obj.get("tag").and_then(Value::as_str).unwrap_or("").to_string(),
    })
}

fn parse_order_data(val: &Value) -> SwapOrderData {
    let d = val.get("data").unwrap_or(val);
    SwapOrderData {
        id: d.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
        token: d.get("token").and_then(Value::as_str).unwrap_or("").to_string(),
        status: d.get("status").and_then(Value::as_str).unwrap_or("").to_string(),
        order_type: d.get("type").and_then(Value::as_str).unwrap_or("").to_string(),
        from: parse_order_currency(d.get("from")),
        to: parse_order_currency(d.get("to")),
    }
}

impl AppRuntime {
    pub(super) async fn get_swap_price(&self, from: &str, to: &str, amount: f64) -> HostRpcResp {
        if !amount.is_finite() || amount <= 0.0 {
            return err_resp(400, "金额必须为大于 0 的有限数值");
        }
        if let Some((ref key, ref secret)) = self.ff_creds {
            let body = json!({
                "type": "float",
                "fromCcy": from,
                "toCcy": to,
                "direction": "from",
                "amount": amount
            })
            .to_string();
            let sign = hmac_sha256_hex(secret, &body);
            let extra = self.db.extra_enabled_domains().await;
            let headers = [
                ("Content-Type", "application/json"),
                ("X-API-KEY", key.as_str()),
                ("X-API-SIGN", sign.as_str()),
            ];
            if let Ok(resp) = self
                .egress
                .post_body("https://ff.io/api/v2/price", &extra, &headers, body)
                .await
            {
                if resp.is_success() {
                    if let Ok(val) = serde_json::from_str::<Value>(&resp.body) {
                        if val.get("code").and_then(Value::as_i64) == Some(0) {
                            if let Some(d) = val.get("data") {
                                return ok_envelope(SwapPriceData {
                                    mode: "live".to_string(),
                                    from: Some(SwapQuoteLeg {
                                        code: from.to_string(),
                                        amount: json_to_string_num(d.pointer("/from/amount")),
                                        rate: json_to_string_num(d.pointer("/from/rate")),
                                        min: json_to_string_num(d.pointer("/from/min")),
                                        max: json_to_string_num(d.pointer("/from/max")),
                                    }),
                                    to: Some(SwapQuoteLeg {
                                        code: to.to_string(),
                                        amount: json_to_string_num(d.pointer("/to/amount")),
                                        rate: json_to_string_num(d.pointer("/to/rate")),
                                        min: json_to_string_num(d.pointer("/to/min")),
                                        max: json_to_string_num(d.pointer("/to/max")),
                                    }),
                                    note: "FixedFloat 实时报价".to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
        let est_rate = if from.to_ascii_uppercase().contains("USDT")
            && to.eq_ignore_ascii_case("XMR")
        {
            1.0 / 215.0
        } else if from.eq_ignore_ascii_case("XMR") && to.to_ascii_uppercase().contains("USDT") {
            212.0
        } else {
            1.0
        };
        let to_amount = amount * est_rate;
        ok_envelope(SwapPriceData {
            mode: "reference".to_string(),
            from: Some(SwapQuoteLeg {
                code: from.to_string(),
                amount: fmt_6(amount),
                rate: fmt_6(est_rate),
                min: String::new(),
                max: String::new(),
            }),
            to: Some(SwapQuoteLeg {
                code: to.to_string(),
                amount: fmt_6(to_amount),
                rate: fmt_6(1.0 / est_rate),
                min: String::new(),
                max: String::new(),
            }),
            note: "当前未配置 FixedFloat API Key 或远端不可达，以上为本地估算参考值".to_string(),
        })
    }

    pub(super) async fn start_swap(&self, project_id: &str, req: StartSwapReq) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let amount = req.amount.unwrap_or(0.0);
        if !amount.is_finite() || amount < 10.0 {
            return err_resp(400, "兑换金额须为不少于 10 的有限数值");
        }
        let from_ccy = req.from_ccy.as_deref().unwrap_or("USDTTRC20");
        let to_ccy = req.to_ccy.as_deref().unwrap_or("XMR");
        let Some((ref key, ref secret)) = self.ff_creds else {
            return err_resp(
                400,
                "FixedFloat API 未配置，请使用下方兑换服务商外链完成兑换或在外置 config.json 中配置 fixedfloat 凭据",
            );
        };
        let wallets = match self.db.list_wallets(project_id).await {
            Ok(ws) => ws,
            Err(e) => return err_resp(500, e),
        };
        let Some(dirty) = wallets.into_iter().find(|w| w.wallet_type == "xmr_dirty") else {
            return err_resp(400, "请先生成源 XMR 钱包作为兑换收款地址");
        };
        let body = json!({
            "type": "float",
            "fromCcy": from_ccy,
            "toCcy": to_ccy,
            "direction": "from",
            "amount": amount,
            "toAddress": dirty.address
        })
        .to_string();
        let sign = hmac_sha256_hex(secret, &body);
        let extra = self.db.extra_enabled_domains().await;
        let headers = [
            ("Content-Type", "application/json"),
            ("X-API-KEY", key.as_str()),
            ("X-API-SIGN", sign.as_str()),
        ];
        match self
            .egress
            .post_body("https://ff.io/api/v2/create", &extra, &headers, body)
            .await
        {
            Ok(resp) if resp.is_success() => {
                let parsed: Value = serde_json::from_str(&resp.body).unwrap_or(json!({}));
                let code = parsed.get("code").and_then(Value::as_i64).unwrap_or(-1);
                if code != 0 {
                    let msg = parsed
                        .get("msg")
                        .and_then(Value::as_str)
                        .unwrap_or("FixedFloat 拒绝下单");
                    return err_resp(400, format!("FixedFloat 下单失败: {msg}"));
                }
                let order = parse_order_data(&parsed);
                warn_if_err(
                    "记录兑换交易",
                    self.db
                        .insert_transaction(NewTransactionRow {
                            project_id,
                            tx_type: "usdt_to_xmr",
                            from_wallet_id: "",
                            to_address: &dirty.address,
                            amount,
                            currency: "USDT",
                            tx_hash: &order.id,
                            status: "pending",
                            detail: &resp.body,
                        })
                        .await,
                );
                ok_envelope(order)
            }
            Ok(resp) => err_resp(422, format!("FixedFloat API 返回 HTTP {}", resp.status)),
            Err(e) => err_resp(422, e),
        }
    }

    pub(super) async fn swap_status(
        &self,
        project_id: &str,
        order_id: &str,
        token: &str,
    ) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let Some((ref key, ref secret)) = self.ff_creds else {
            return err_resp(400, "FixedFloat API 未配置");
        };
        let body = json!({ "id": order_id, "token": token }).to_string();
        let sign = hmac_sha256_hex(secret, &body);
        let extra = self.db.extra_enabled_domains().await;
        let headers = [
            ("Content-Type", "application/json"),
            ("X-API-KEY", key.as_str()),
            ("X-API-SIGN", sign.as_str()),
        ];
        match self
            .egress
            .post_body("https://ff.io/api/v2/order", &extra, &headers, body)
            .await
        {
            Ok(resp) if resp.is_success() => {
                let parsed: Value = serde_json::from_str(&resp.body).unwrap_or(json!({}));
                ok_envelope(parse_order_data(&parsed))
            }
            Ok(resp) => err_resp(422, format!("FixedFloat 查询失败 HTTP {}", resp.status)),
            Err(e) => err_resp(422, e),
        }
    }

    pub(super) async fn node_status(&self) -> HostRpcResp {
        let (node_name, node_url) = self.active_node_pair().await;
        let extra = self.db.extra_enabled_domains().await;
        let status = self
            .monerod
            .build_sync_status(&node_name, &node_url, &extra)
            .await;
        ok_envelope(status)
    }

    pub(super) async fn node_sync_info(&self) -> HostRpcResp {
        let (_, node_url) = self.active_node_pair().await;
        let extra = self.db.extra_enabled_domains().await;
        match self.monerod.sync_info(&node_url, &extra).await {
            Ok(info) => ok_envelope(info),
            Err(err) => ok_envelope(NodeSyncInfoData {
                online: false,
                height: 0,
                target_height: 0,
                peers: Vec::new(),
                spans: Vec::new(),
                status: err,
            }),
        }
    }

    pub(super) async fn node_info(&self) -> HostRpcResp {
        let (node_name, node_url) = self.active_node_pair().await;
        let extra = self.db.extra_enabled_domains().await;
        match self.monerod.get_info(&node_url, &extra).await {
            Ok(info) => ok_envelope(MonerodRpc::raw_info_to_json(&info)),
            Err(err) => ok_envelope(json!({
                "online": false,
                "active_node": node_name,
                "url": node_url,
                "error": err
            })),
        }
    }

    pub(super) async fn node_pool_list(&self) -> HostRpcResp {
        let pool = self.nodes.read().await.clone();
        let active_index = *self.active_node_idx.read().await;
        ok_envelope(NodePoolSnapshot {
            active_index,
            nodes: pool,
        })
    }

    pub(super) async fn probe_nodes_internal(&self) -> NodePoolSnapshot {
        let extra = self.db.extra_enabled_domains().await;
        let snapshot = self.nodes.read().await.clone();
        let mut handles = Vec::with_capacity(snapshot.len());
        for node in snapshot {
            let monerod = self.monerod.clone();
            let extra_c = extra.clone();
            handles.push(tokio::spawn(async move {
                let mut item = node;
                let start = Instant::now();
                match monerod.get_info(&item.url, &extra_c).await {
                    Ok(info) => {
                        let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(0);
                        item.online = true;
                        item.synced = info.synchronized || info.height > 0;
                        item.latency_ms = ms;
                        item.height = info.height;
                        item.target_height = if info.target_height > info.height {
                            info.target_height
                        } else {
                            info.height
                        };
                        item.version = if info.version.is_empty() {
                            None
                        } else {
                            Some(info.version)
                        };
                        item.nettype = if !info.nettype.is_empty() {
                            info.nettype
                        } else if info.mainnet {
                            "mainnet".to_string()
                        } else if info.testnet {
                            "testnet".to_string()
                        } else if info.stagenet {
                            "stagenet".to_string()
                        } else {
                            "unknown".to_string()
                        };
                        item.last_checked = now_iso_utc();
                        item.error = None;
                    }
                    Err(e) => {
                        item.online = false;
                        item.synced = false;
                        item.latency_ms = 0;
                        item.last_checked = now_iso_utc();
                        item.error = Some(e);
                    }
                }
                item
            }));
        }

        let mut updated = Vec::with_capacity(handles.len());
        let mut best_idx: Option<usize> = None;
        let mut best_ms = u64::MAX;

        for (i, h) in handles.into_iter().enumerate() {
            if let Ok(node) = h.await {
                if node.online && node.latency_ms < best_ms {
                    best_ms = node.latency_ms;
                    best_idx = Some(i);
                }
                updated.push(node);
            }
        }

        {
            let mut pool_w = self.nodes.write().await;
            *pool_w = updated.clone();
        }
        if let Some(bi) = best_idx {
            let mut idx_w = self.active_node_idx.write().await;
            *idx_w = bi;
            drop(idx_w);
            if let Some(n) = updated.get(bi) {
                self.wallet_pool.apply_daemon_to_workers(n.url.clone()).await;
            }
        }
        let active_index = *self.active_node_idx.read().await;
        NodePoolSnapshot {
            active_index,
            nodes: updated,
        }
    }

    pub(super) async fn node_pool_probe(&self) -> HostRpcResp {
        let snap = self.probe_nodes_internal().await;
        self.db
            .record_audit("NODE_PROBE", &format!("active_index={}", snap.active_index))
            .await;
        ok_envelope(snap)
    }

    pub(super) async fn node_pool_switch(&self, index: usize) -> HostRpcResp {
        let pool = self.nodes.read().await;
        if index >= pool.len() {
            return err_resp(400, "节点索引越界");
        }
        let name = pool[index].name.clone();
        let url = pool[index].url.clone();
        drop(pool);
        {
            let mut idx_w = self.active_node_idx.write().await;
            *idx_w = index;
        }
        self.wallet_pool.apply_daemon_to_workers(url).await;
        self.db
            .record_audit("NODE_SWITCH", &format!("index={index} name={name}"))
            .await;
        self.node_pool_list().await
    }

    pub(super) async fn server_ip(&self) -> HostRpcResp {
        let extra = self.db.extra_enabled_domains().await;
        match self
            .egress
            .get("https://api.ipify.org?format=json", &extra, &[])
            .await
        {
            Ok(resp) if resp.is_success() => {
                let ip = serde_json::from_str::<Value>(&resp.body)
                    .ok()
                    .and_then(|v| v.get("ip").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| "未知".to_string());
                ok_envelope(ServerIpData { ip })
            }
            Ok(resp) => ok_envelope(ServerIpData {
                ip: format!("探测受限 (HTTP {})", resp.status),
            }),
            Err(e) => ok_envelope(ServerIpData {
                ip: format!("离线或受控拦截 ({e})"),
            }),
        }
    }
}

fn hmac_sha256_hex(secret: &str, body: &str) -> String {
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return String::new();
    };
    mac.update(body.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::hmac_sha256_hex;

    #[test]
    fn hmac_sha256_matches_rfc_4231_vector() {
        let sig = hmac_sha256_hex("Jefe", "what do ya want for nothing?");
        assert_eq!(
            sig,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}

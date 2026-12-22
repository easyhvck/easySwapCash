use crate::api::{api_get_data, api_post_data, api_post_empty};
use crate::state::AppState;
use dioxus::prelude::*;
use easyswapcash_local_shared::{
    BuildHostUpdate, DeployActionData, DeployHostUpdate, DeployStatusResp, DeployTaskStatus,
    HostEnvStatusResp, InitTaskStatusResp, SaveDeployHostsReq, PASSWORD_MASK,
};
use gloo_timers::future::TimeoutFuture;

#[component]
pub fn DeployView(state: AppState) -> Element {
    let mut deploy_status = use_signal(|| Option::<DeployStatusResp>::None);
    let mut env_status = use_signal(|| Option::<HostEnvStatusResp>::None);
    let mut init_status = use_signal(|| Option::<InitTaskStatusResp>::None);
    let mut env_loading = use_signal(|| false);
    let mut saving_hosts = use_signal(|| false);
    let mut action_busy = use_signal(|| false);
    let mut form_inited = use_signal(|| false);

    // 编译机表单
    let mut bh_name = use_signal(|| "Linux 编译机".to_string());
    let mut bh_host = use_signal(String::new);
    let mut bh_port = use_signal(|| "22".to_string());
    let mut bh_user = use_signal(|| "root".to_string());
    let mut bh_pass = use_signal(String::new);
    let mut bh_dir = use_signal(|| "/opt/easySwapCash-build".to_string());
    let mut bh_note = use_signal(String::new);

    // 发布机表单（无域名、无 Nginx）
    let mut dh_name = use_signal(|| "Linux 发布机".to_string());
    let mut dh_host = use_signal(String::new);
    let mut dh_port = use_signal(|| "22".to_string());
    let mut dh_user = use_signal(|| "root".to_string());
    let mut dh_pass = use_signal(String::new);
    let mut dh_dir = use_signal(|| "/opt/easySwapCash".to_string());
    let mut dh_listen = use_signal(|| "0.0.0.0:3000".to_string());
    let mut dh_svc = use_signal(|| "easyswapcash-remote".to_string());
    let mut dh_note = use_signal(String::new);

    let fetch_all = move || {
        spawn(async move {
            match api_get_data::<DeployStatusResp>("/api/deploy/status").await {
                Ok(st) => {
                    if !(form_inited)() {
                        bh_name.set(st.build_host.name.clone());
                        bh_host.set(st.build_host.host.clone());
                        bh_port.set(st.build_host.port.to_string());
                        bh_user.set(st.build_host.username.clone());
                        bh_pass.set(if st.build_host.has_password {
                            PASSWORD_MASK.to_string()
                        } else {
                            String::new()
                        });
                        bh_dir.set(st.build_host.remote_dir.clone());
                        bh_note.set(st.build_host.note.clone());

                        dh_name.set(st.deploy_host.name.clone());
                        dh_host.set(st.deploy_host.host.clone());
                        dh_port.set(st.deploy_host.port.to_string());
                        dh_user.set(st.deploy_host.username.clone());
                        dh_pass.set(if st.deploy_host.has_password {
                            PASSWORD_MASK.to_string()
                        } else {
                            String::new()
                        });
                        dh_dir.set(st.deploy_host.remote_dir.clone());
                        dh_listen.set(st.deploy_host.listen.clone());
                        dh_svc.set(st.deploy_host.service_name.clone());
                        dh_note.set(st.deploy_host.note.clone());
                        form_inited.set(true);
                    }
                    deploy_status.set(Some(st));
                }
                Err(e) => {
                    state.set_notice("error", e);
                }
            }
            if let Ok(ist) = api_get_data::<InitTaskStatusResp>("/api/deploy/init-status").await {
                init_status.set(Some(ist));
            }
        });
    };

    // 首次加载与任务运行期间自动轮询
    use_effect(move || {
        fetch_all();
        spawn(async move {
            loop {
                let was_busy = (deploy_status)().is_some_and(|s| s.status.is_busy());
                let busy = was_busy
                    || (init_status)().is_some_and(|i| i.status == "running");
                TimeoutFuture::new(if busy { 1500 } else { 8000 }).await;
                if let Ok(st) = api_get_data::<DeployStatusResp>("/api/deploy/status").await {
                    let just_published =
                        was_busy && matches!(st.status, DeployTaskStatus::PublishOk);
                    deploy_status.set(Some(st));
                    if just_published {
                        state.refresh_all().await;
                    }
                }
                if let Ok(ist) = api_get_data::<InitTaskStatusResp>("/api/deploy/init-status").await
                {
                    init_status.set(Some(ist));
                }
            }
        });
    });

    let cur_status = (deploy_status)();
    let enabled = cur_status.as_ref().is_none_or(|s| s.enabled);
    let task_status = cur_status
        .as_ref()
        .map_or(DeployTaskStatus::Idle, |s| s.status.clone());
    let is_busy = task_status.is_busy();
    let init_running = (init_status)().is_some_and(|i| i.status == "running");

    let status_badge_cls = match task_status {
        DeployTaskStatus::Done | DeployTaskStatus::PublishOk => "badge ok",
        DeployTaskStatus::Error | DeployTaskStatus::PublishError => "badge danger",
        DeployTaskStatus::Syncing
        | DeployTaskStatus::Building
        | DeployTaskStatus::Downloading
        | DeployTaskStatus::Publishing => "badge warn",
        DeployTaskStatus::Idle => "badge",
    };

    let mut run_action = move |endpoint: &'static str| {
        if (action_busy)() {
            return;
        }
        action_busy.set(true);
        spawn(async move {
            match api_post_empty::<DeployActionData>(endpoint).await {
                Ok(res) => {
                    state.set_notice("info", res.message);
                    if let Ok(st) = api_get_data::<DeployStatusResp>("/api/deploy/status").await {
                        deploy_status.set(Some(st));
                    }
                    if let Ok(ist) =
                        api_get_data::<InitTaskStatusResp>("/api/deploy/init-status").await
                    {
                        init_status.set(Some(ist));
                    }
                }
                Err(e) => {
                    state.set_notice("error", e);
                }
            }
            action_busy.set(false);
        });
    };

    let run_env_check = move |_| {
        if (env_loading)() {
            return;
        }
        env_loading.set(true);
        spawn(async move {
            match api_get_data::<HostEnvStatusResp>("/api/deploy/env").await {
                Ok(res) => {
                    if let Some(err) = &res.error {
                        state.set_notice("error", err.clone());
                    }
                    env_status.set(Some(res));
                }
                Err(e) => {
                    state.set_notice("error", e);
                }
            }
            env_loading.set(false);
        });
    };

    let save_hosts = move |_| {
        if (saving_hosts)() {
            return;
        }
        let req = SaveDeployHostsReq {
            build_host: BuildHostUpdate {
                name: (bh_name)(),
                host: (bh_host)(),
                port: (bh_port)().trim().parse::<u16>().unwrap_or(22),
                username: (bh_user)(),
                password: (bh_pass)(),
                remote_dir: (bh_dir)(),
                note: (bh_note)(),
            },
            deploy_host: DeployHostUpdate {
                name: (dh_name)(),
                host: (dh_host)(),
                port: (dh_port)().trim().parse::<u16>().unwrap_or(22),
                username: (dh_user)(),
                password: (dh_pass)(),
                remote_dir: (dh_dir)(),
                listen: (dh_listen)(),
                service_name: (dh_svc)(),
                public_url: String::new(),
                note: (dh_note)(),
            },
        };
        saving_hosts.set(true);
        spawn(async move {
            match api_post_data::<SaveDeployHostsReq, DeployActionData>("/api/deploy/hosts", &req)
                .await
            {
                Ok(res) => {
                    state.set_notice("info", res.message);
                    if let Ok(st) = api_get_data::<DeployStatusResp>("/api/deploy/status").await {
                        if st.build_host.has_password {
                            bh_pass.set(PASSWORD_MASK.to_string());
                        }
                        if st.deploy_host.has_password {
                            dh_pass.set(PASSWORD_MASK.to_string());
                        }
                        deploy_status.set(Some(st));
                    }
                    state.refresh_all().await;
                }
                Err(e) => {
                    state.set_notice("error", e);
                }
            }
            saving_hosts.set(false);
        });
    };

    rsx! {
        if !enabled {
            div { class: "card",
                h3 { {state.tr("当前为远端后台模式", "Running in Remote Headless Mode")} }
                p { class: "muted mt-sm",
                    {state.tr("线上发布功能仅在本地四区控制台中启用，不支持远端嵌套发布。", "Online deployment is only enabled in the local four-zone console.")}
                }
            }
        } else {
            // 卡片 1：任务控制与制品状态
            section { class: "card",
                div { class: "card-header",
                    div {
                        h3 { {state.tr("Linux 四区无 Web 后台 · 一键编译并发布", "Linux Four-Zone Headless · Build & Publish")} }
                        p { class: "muted",
                            {state.tr("本地 Web 仅做管理与发布控制，无需域名与 Nginx：编译机编译二进制 → SHA-256 校验 → 发布机 bwrap 强沙箱 + systemd 原子切换；发布服务器直连本机 monerod 与钱包 RPC，本地页面通过管理代理实时控制发布服务器。", "Local Web acts purely as the management console (no domain or Nginx): build Linux binaries -> SHA-256 verify -> atomic deploy with bwrap + systemd; the deploy server connects to its own monerod & wallet-rpc.")}
                        }
                    }
                    span { class: "{status_badge_cls}", "{task_status.label()}" }
                }

                div { class: "actions-cell mt-sm",
                    button {
                        class: "btn primary",
                        r#type: "button",
                        disabled: is_busy || (action_busy)(),
                        onclick: move |_| run_action("/api/deploy/deploy"),
                        {state.tr("一键编译并发布", "Build & Publish")}
                    }
                    if is_busy {
                        button {
                            class: "btn danger",
                            r#type: "button",
                            onclick: move |_| run_action("/api/deploy/cancel"),
                            {state.tr("取消任务", "Cancel")}
                        }
                    }
                }

                if let Some(st) = &cur_status {
                    div { class: "deploy-meta mt-sm",
                        if let Some(art) = &st.artifact {
                            span { class: "badge ok",
                                "制品: {art}"
                                if let Some(sz) = &st.artifact_size {
                                    " ({sz})"
                                }
                            }
                        } else {
                            span { class: "badge", {state.tr("尚无本地 Linux 编译制品", "No Linux artifact yet")} }
                        }
                        if let Some(ts) = &st.artifact_built_at {
                            span { class: "muted", "编译时间: {ts}" }
                        }
                        if let Some(url) = &st.run_url {
                            span { class: "badge ok", "健康入口: {url}/health" }
                        }
                    }
                    if !st.log.is_empty() {
                        pre { class: "deploy-log mt-sm", "{st.log}" }
                    }
                }
            }

            // 卡片 2：发布机环境检测与初始化
            section { class: "card mt-md",
                div { class: "card-header",
                    div {
                        h3 { {state.tr("发布机运行环境检测与初始化", "Deploy Host Environment & Init")} }
                        p { class: "muted",
                            {state.tr("检测 bubblewrap 强沙箱、systemd、本机 monerod 节点与磁盘内存；初始化绝不覆盖已有数据库或 monerod 区块链。", "Checks bwrap sandbox, systemd, local monerod, memory & disk; init never overwrites existing DB or blockchain.")}
                        }
                    }
                    div { class: "actions-cell",
                        button {
                            class: "btn",
                            r#type: "button",
                            disabled: (env_loading)(),
                            onclick: run_env_check,
                            if (env_loading)() {
                                {state.tr("检测中...", "Checking...")}
                            } else {
                                {state.tr("检测发布机环境", "Check Host Env")}
                            }
                        }
                        button {
                            class: "btn",
                            r#type: "button",
                            disabled: init_running || (action_busy)(),
                            onclick: move |_| run_action("/api/deploy/init"),
                            if init_running {
                                {state.tr("初始化中...", "Initializing...")}
                            } else {
                                {state.tr("执行环境初始化", "Run init_env.sh")}
                            }
                        }
                    }
                }

                if let Some(env) = (env_status)() {
                    if let Some(err) = &env.error {
                        p { class: "notice error mt-sm", "{err}" }
                    } else if !env.checks.is_empty() {
                        div { class: "env-list mt-sm",
                            for item in env.checks.iter() {
                                div { class: "env-item",
                                    span {
                                        class: if item.ok { "badge ok" } else { "badge warn" },
                                        if item.ok { "✓ {item.name}" } else { "! {item.name}" }
                                    }
                                    span { class: "muted", "{item.info}" }
                                }
                            }
                        }
                    }
                }

                if let Some(ist) = (init_status)() {
                    if !ist.log.is_empty() {
                        pre { class: "deploy-log mt-sm", "{ist.log}" }
                    }
                }
            }

            // 卡片 3：主机配置（编译机 + 发布机，不需域名）
            section { class: "card mt-md",
                div { class: "card-header",
                    div {
                        h3 { {state.tr("主机配置（本地外置 deploy_config.json · 0600）", "Host Configuration (External deploy_config.json · 0600)")} }
                        p { class: "muted",
                            {state.tr("凭据仅保存在本地外置加密卷；密码留空或保持 ******** 表示不修改已保存密码。", "Credentials stay in the local external volume; leave password blank or ******** to keep unchanged.")}
                        }
                    }
                    button {
                        class: "btn primary",
                        r#type: "button",
                        disabled: (saving_hosts)(),
                        onclick: save_hosts,
                        if (saving_hosts)() {
                            {state.tr("保存中...", "Saving...")}
                        } else {
                            {state.tr("保存主机配置", "Save Hosts")}
                        }
                    }
                }

                div { class: "deploy-grid mt-sm",
                    div { class: "deploy-panel",
                        h4 { {state.tr("1. Linux 编译服务器", "1. Linux Build Server")} }
                        div { class: "form-grid mt-sm",
                            label {
                                span { "名称" }
                                input {
                                    r#type: "text",
                                    value: "{bh_name}",
                                    oninput: move |e| bh_name.set(e.value()),
                                }
                            }
                            label {
                                span { "主机 IP / 地址" }
                                input {
                                    r#type: "text",
                                    placeholder: "192.168.1.11",
                                    value: "{bh_host}",
                                    oninput: move |e| bh_host.set(e.value()),
                                }
                            }
                            label {
                                span { "SSH 端口" }
                                input {
                                    r#type: "number",
                                    value: "{bh_port}",
                                    oninput: move |e| bh_port.set(e.value()),
                                }
                            }
                            label {
                                span { "SSH 用户名" }
                                input {
                                    r#type: "text",
                                    value: "{bh_user}",
                                    oninput: move |e| bh_user.set(e.value()),
                                }
                            }
                            label {
                                span { "SSH 密码" }
                                input {
                                    r#type: "password",
                                    autocomplete: "off",
                                    value: "{bh_pass}",
                                    oninput: move |e| bh_pass.set(e.value()),
                                }
                            }
                            label {
                                span { "远端构建目录" }
                                input {
                                    r#type: "text",
                                    value: "{bh_dir}",
                                    oninput: move |e| bh_dir.set(e.value()),
                                }
                            }
                            label {
                                span { "备注" }
                                input {
                                    r#type: "text",
                                    value: "{bh_note}",
                                    oninput: move |e| bh_note.set(e.value()),
                                }
                            }
                        }
                    }

                    div { class: "deploy-panel",
                        h4 { {state.tr("2. Linux 发布服务器（无域名直连）", "2. Linux Deploy Server (Direct IP, No Domain)")} }
                        div { class: "form-grid mt-sm",
                            label {
                                span { "名称" }
                                input {
                                    r#type: "text",
                                    value: "{dh_name}",
                                    oninput: move |e| dh_name.set(e.value()),
                                }
                            }
                            label {
                                span { "主机 IP / 地址" }
                                input {
                                    r#type: "text",
                                    placeholder: "192.168.1.10",
                                    value: "{dh_host}",
                                    oninput: move |e| dh_host.set(e.value()),
                                }
                            }
                            label {
                                span { "SSH 端口" }
                                input {
                                    r#type: "number",
                                    value: "{dh_port}",
                                    oninput: move |e| dh_port.set(e.value()),
                                }
                            }
                            label {
                                span { "SSH 用户名" }
                                input {
                                    r#type: "text",
                                    value: "{dh_user}",
                                    oninput: move |e| dh_user.set(e.value()),
                                }
                            }
                            label {
                                span { "SSH 密码" }
                                input {
                                    r#type: "password",
                                    autocomplete: "off",
                                    value: "{dh_pass}",
                                    oninput: move |e| dh_pass.set(e.value()),
                                }
                            }
                            label {
                                span { "远端发布目录" }
                                input {
                                    r#type: "text",
                                    value: "{dh_dir}",
                                    oninput: move |e| dh_dir.set(e.value()),
                                }
                            }
                            label {
                                span { "监听地址 (IP:Port)" }
                                input {
                                    r#type: "text",
                                    placeholder: "0.0.0.0:3000",
                                    value: "{dh_listen}",
                                    oninput: move |e| dh_listen.set(e.value()),
                                }
                            }
                            label {
                                span { "systemd 服务名" }
                                input {
                                    r#type: "text",
                                    placeholder: "easyswapcash-remote",
                                    value: "{dh_svc}",
                                    oninput: move |e| dh_svc.set(e.value()),
                                }
                            }
                            label {
                                span { "备注" }
                                input {
                                    r#type: "text",
                                    value: "{dh_note}",
                                    oninput: move |e| dh_note.set(e.value()),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

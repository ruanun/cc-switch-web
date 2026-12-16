use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use cc_switch_core::WEB_COMPAT_TAURI_COMMANDS;
use cc_switch_server::api::{PUBLIC_METHODS, RPC_BUSINESS_METHODS, WS_PROTOCOL_METHODS};

fn sorted_set<'a>(items: &'a [&'a str]) -> BTreeSet<&'a str> {
    items.iter().copied().collect()
}

fn dispatch_match_methods() -> BTreeSet<String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dispatch_path = manifest_dir.join("src/api/dispatch.rs");
    let source = fs::read_to_string(&dispatch_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", dispatch_path.display()));

    let mut methods = BTreeSet::new();
    let bytes = source.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }

        let start = i + 1;
        let mut end = start;
        while end < bytes.len() && bytes[end] != b'"' {
            end += 1;
        }
        if end >= bytes.len() {
            break;
        }

        let mut cursor = end + 1;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }

        if cursor + 1 < bytes.len() && bytes[cursor] == b'=' && bytes[cursor + 1] == b'>' {
            methods.insert(source[start..end].to_string());
        }

        i = end + 1;
    }

    methods
}

/// 前端会 invoke、但未在 Web dispatch 注册的命令白名单。
/// 每一条都必须有「Web 运行时不可达」的前端守卫（isWebMode/isDesktopRuntime/hasTauriIpc 门控、
/// 组件在 Web 不渲染、或入口只能从桌面专属 UI 触达），并注明守卫位置。
/// 反向断言（stale_allowlist）：白名单里的命令不得出现在 RPC_BUSINESS_METHODS。
/// 注意：白名单条目必须仍出现在前端源码里，移除前端调用后要同步删条目。
const FRONTEND_DESKTOP_ONLY_METHODS: &[&str] = &[
    // ── 更新器：AboutSection/UpdateContext 的入口 !isWebMode() 隐藏 ──
    "check_app_update_available",
    "install_update_and_restart",
    "download_app_update", // UpdateContext startAutoDownload 仅 autoUpdateEnabled（Web 恒 false）时触发；AboutSection 按钮 Web 隐藏
    "get_auto_update_status", // UpdateContext refreshAutoUpdate isWebMode() 早退
    "open_portable_update_download", // AboutSection 检查更新按钮 !isWebMode()（约 :263）
    // ── 深链接窗口：DeepLinkImportDialog 轮询 effect isWebMode() 早退（:133），request 只能由它设置 ──
    "ack_pending_deeplink",
    "fetch_deeplink_icon",
    "peek_pending_deeplink",
    // ── 托盘导航 / 托盘面板窗口：useTrayNavigation isWebMode() 早退；托盘面板是桌面专属 Tauri 窗口 ──
    "take_tray_navigation",
    "tray_app_page_seen",
    "tray_panel_action",
    "tray_panel_hide",
    "tray_panel_layout",
    "tray_panel_placement",
    "tray_panel_state",
    // ── 插件页：App.tsx case "plugins" 与侧栏入口均 Web 整页隐藏，组件不挂载 ──
    "add_plugin_marketplace",
    "install_plugin",
    "list_installed_plugins",
    "list_plugin_catalog",
    "list_plugin_marketplaces",
    "refresh_plugin_marketplaces",
    "remove_plugin_marketplace",
    "set_plugin_enabled",
    "uninstall_plugin",
    "update_plugin",
    // ── 代理模式行：Web 恒为直连（SwitchModePanel modes=["direct"]，route/stack UI !webOnlyDirect 隐藏；
    //    get_app_mode / get_proxy_stack / get_proxy_client_host 查询 enabled: !isWebMode()）──
    "get_app_mode",
    "get_proxy_stack",
    "get_proxy_client_host", // lib/query/proxy.ts enabled: !isWebMode()（侧栏/路由设置共用）
    "set_proxy_client_host", // RoutingSection 客户端地址区块 !isWebMode()（:340）
    "set_proxy_route", // 仅 stack 视图「记住默认」（stackSetDefault）触达
    "set_proxy_stack_member", // stack 视图 / StackSettingsSheet，仅桌面可见
    "adopt_codex_stack_catalog", // stack 视图 routeOwnsCatalog 通知按钮
    "restart_codex_app_server_daemon", // CodexStaleClientsNotice，stack 数据 Web 不加载
    "acknowledge_codex_stale_clients", // 同上
    "codex_forces_multi_agent_v2", // StackSubagentFields effect，仅 StackSettingsSheet / 进入聚合确认框挂载
    // ── 启动接管 / zcode live：App.tsx isWebMode() 早退或分支跳过 ──
    "add_provider_to_live_config", // App.tsx:501 isWebMode() toast 早退
    "take_startup_attach_failures", // App.tsx:369 isWebMode() 早退
    "get_zcode_live_provider_ids", // useZcode enabled !isWebMode()；App.tsx:1319 zcode+Web 分支跳过
    "import_zcode_providers_from_live", // ProviderList onImport 在 zcode+Web 时传 undefined（:644）
    // ── Antigravity（agy）：授权中心整组隐藏（authSectionOrder WEB_UNAVAILABLE_AUTH_TARGETS）+
    //    查询/动作各自的 isWebMode 守卫 ──
    "agy_account_import_current",
    "agy_account_last_quota", // 仅 AgyOAuthSection 内的额度组件使用
    "agy_account_open_desktop",
    "agy_account_open_login_terminal",
    "agy_account_submit_paste",
    "agy_account_quota", // lib/query/subscription.ts useAgyAccountQuota enabled !isWebMode()
    "get_agy_admin_gateway_path", // SwitchModePanel:163 enabled: app==="agy" && !webOnlyDirect
    "get_agy_desktop_status", // useAppDisplayOrder / AppsPage enabled inTauri/isDesktopRuntime
    "get_agy_models", // GeminiFormFields agy+Web toast 早退
    // ── CodeBuddy：授权中心整组隐藏；官方卡「添加」按钮 Web 读取态禁用（statusLoading）──
    "codebuddy_account_import_current",
    "codebuddy_account_live", // CodebuddyLogin 仅在授权中心 CodeBuddy 卡内
    "codebuddy_account_open_login_terminal",
    "codebuddy_account_quota", // useCodebuddyAccountQuota enabled !isWebMode()
    "codebuddy_account_switch_provider", // useCodebuddyOfficialCards 查询 Web 禁用 → 卡按钮 disabled
    // ── DeepSeek Harness（dsh）：授权中心整组隐藏；ProviderList 状态查询 enabled !isWebMode() ──
    "dsh_account_login_cancel",
    "dsh_account_login_poll",
    "dsh_account_login_start",
    "dsh_account_sign_out",
    "dsh_account_status",
    // ── Kimi：授权中心整组隐藏；useKimiOAuthStatus enabled !isWebMode()（额度卡 Web return null）──
    "kimi_oauth_cancel",
    "kimi_oauth_models", // KimiProviderForm:282 isWebMode() toast 早退（读本机 CLI 登录态）
    "kimi_oauth_poll",
    "kimi_oauth_quota", // useKimiAccountQuota enabled !isWebMode()
    "kimi_oauth_remove",
    "kimi_oauth_start",
    "kimi_oauth_status",
    "kimi_oauth_use_account",
    // ── Qoder：授权中心整组隐藏；官方卡状态查询 Web 禁用 → 「添加」按钮 disabled ──
    "cancel_qoder_login",
    "delete_qoder_account",
    "get_qoder_auth_status",
    "import_current_qoder_account",
    "poll_qoder_login",
    "set_qoder_default_model", // useProviderActions qoder+Web toast 早退
    "start_qoder_login",
    "use_qoder_account",
    // ── WorkBuddy：授权中心整组隐藏；查询/表单/切号链路各自 isWebMode 守卫 ──
    "workbuddy_account_import_current",
    "workbuddy_account_prepare_new_login",
    "workbuddy_account_live_state", // useWorkBuddyOfficial 切号链路 isWebMode() toast 早退（:66）
    "workbuddy_account_open_app", // 「打开 WorkBuddy」toast action Web 不渲染（isWebMode() 条件展开）
    "workbuddy_account_quota", // workbuddyQuota enabled !isWebMode()
    "workbuddy_model_owners", // WorkBuddyProviderForm modelOwnersEnabled 含 !isWebMode()
    // ── 工具管理 / 桌面安装检测：isWebMode()/isDesktopRuntime() 门控的查询与动作 ──
    "get_official_claude_desktop_installation", // AppsPage:303 / useAppDisplayOrder enabled 门控
    "get_official_workbuddy_installation", // AppsPage:375 / useAppDisplayOrder workbuddyStatusEnabled
    "is_desktop_app_installed", // useAppDisplayOrder getDesktopAppStatus enabled inTauri
    "get_tool_installation_reports", // useToolManagement:1071 isWebMode() 早退
    "get_tool_installation_updates", // useToolManagement useQueries enabled isDesktopRuntime()
    "list_tool_installations", // useToolManagement:476/:549 isWebMode() 早退
    "get_preferred_tool_installation", // AppsPage preferredEnabled 含 isDesktopRuntime()
    "set_preferred_tool_installation", // 选择器仅在 preferredEnabled 时渲染
    "get_install_manager_availability", // InstallCommandsDialog effect isWebMode() 早退（:299）
    "prepare_tool_uninstall", // ToolUninstallConfirmDialog effect isWebMode() 早退（:60）
    // ── 文件/目录打开类：入口（按钮/菜单项/区块）Web 隐藏 ──
    "export_session_markdown", // SessionReaderHeader 菜单项与工具栏按钮 !isWebMode()（:298/:662）
    "reveal_session_path", // PathChip「在 Finder 中显示」!isWebMode()（:137）
    "open_prompt_folder", // usePromptPageCommon 菜单 isWebMode() ? [] : […]
    "open_skill_dir", // UnifiedSkillsPanel 目录菜单项 !isWebMode()（:2113）
    "open_cc_switch_skills_dir", // SkillsStorageSheet 打开按钮 !isWebMode()（:195）
    "reveal_app_log_file", // SettingsPage 日志区块 actions isWebMode() ? undefined（:682）
    "list_backup_locations", // useBackupManager enabled !isWebMode()；区块 Web 隐藏
    "delete_backup_location", // BackupStorageSection isWebMode() return null，唯一入口
    "reveal_backup_location", // 同上
    // ── Copilot VS Code：CopilotVscodeSettings Web return null（:24，save/targets 定义在其后）；
    //    status 查询 enabled 含 !isWebMode()（useCopilotVscodeSyncStatus:20）；sync 仅重试按钮
    //    可触发，而重试要求 status 查询返回 pending（Web 查询被禁用，无 pending）──
    "get_copilot_vscode_sync_status",
    "get_copilot_vscode_targets",
    "sync_copilot_vscode",
    // ── 图标库：读写本机图标库；useCustomIconsQuery enabled !isWebMode()（customIcons.ts），
    //    上传/重命名/删除入口 IconPicker webMode 早退/隐藏（:82 起）──
    "add_custom_icon",
    "delete_custom_icon",
    "get_custom_icons",
    "rename_custom_icon",
    // ── 技能仓库发现：useAddSkillRepo isWebMode() 返回 null（useSkills:503）──
    "discover_repo_skills",
    // ── 剪贴板：copyText 按 hasTauriIpc() 选路（clipboard.ts:19），Web 只走 navigator.clipboard ──
    "copy_text_to_clipboard",
    // ── Prompts 文件位置：usePromptFileLocationQuery enabled !isWebMode()（lib/query/prompts.ts:22）──
    "get_prompt_file_location",
];

fn collect_source_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|err| panic!("failed to read {}: {err}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|err| panic!("failed to read dir entry: {err}"));
        let path = entry.path();
        if path.is_dir() {
            collect_source_files(&path, out);
            continue;
        }
        let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        if matches!(ext, "ts" | "tsx") {
            out.push(path);
        }
    }
}

fn frontend_invoke_methods() -> BTreeSet<String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src_root = manifest_dir.join("../../src");
    let mut files = Vec::new();
    collect_source_files(&src_root, &mut files);

    let mut methods = BTreeSet::new();
    for path in files {
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        let bytes = source.as_bytes();
        let mut i = 0;

        while i + 6 <= bytes.len() {
            if &bytes[i..i + 6] != b"invoke" {
                i += 1;
                continue;
            }

            let mut cursor = i + 6;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }

            if cursor < bytes.len() && bytes[cursor] == b'<' {
                let mut depth = 1usize;
                cursor += 1;
                while cursor < bytes.len() && depth > 0 {
                    match bytes[cursor] {
                        b'<' => depth += 1,
                        b'>' => depth -= 1,
                        _ => {}
                    }
                    cursor += 1;
                }
            }

            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor >= bytes.len() || bytes[cursor] != b'(' {
                i += 1;
                continue;
            }
            cursor += 1;

            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor >= bytes.len() || !matches!(bytes[cursor], b'"' | b'\'') {
                i += 1;
                continue;
            }

            let quote = bytes[cursor];
            let start = cursor + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != quote {
                end += 1;
            }
            if end < bytes.len() {
                methods.insert(source[start..end].to_string());
            }
            i = end.saturating_add(1);
        }
    }

    methods
}

#[test]
fn tauri_and_rpc_business_methods_stay_in_sync() {
    let tauri_methods = sorted_set(WEB_COMPAT_TAURI_COMMANDS);
    let rpc_methods = sorted_set(RPC_BUSINESS_METHODS);

    let missing_in_rpc: Vec<_> = tauri_methods.difference(&rpc_methods).copied().collect();
    assert!(
        missing_in_rpc.is_empty(),
        "web-compatible Tauri commands missing in RPC dispatch: {:?}",
        missing_in_rpc
    );

    let unexpected_rpc: Vec<_> = rpc_methods.difference(&tauri_methods).copied().collect();
    assert!(
        unexpected_rpc.is_empty(),
        "RPC business methods missing in Tauri compatibility list: {:?}",
        unexpected_rpc
    );
}

#[test]
fn protocol_method_whitelists_only_reference_live_entries() {
    let rpc_methods = sorted_set(RPC_BUSINESS_METHODS);
    let tauri_methods = sorted_set(WEB_COMPAT_TAURI_COMMANDS);
    let invoke_public = sorted_set(PUBLIC_METHODS);
    let ws_protocol = sorted_set(WS_PROTOCOL_METHODS);

    for method in PUBLIC_METHODS {
        assert!(
            !rpc_methods.contains(method),
            "public auth method {method} should stay out of RPC business methods"
        );
        assert!(
            !tauri_methods.contains(method),
            "public auth method {method} should stay out of Tauri compatibility methods"
        );
        assert!(
            invoke_public.contains(method),
            "public auth method whitelist contains stale entry {method}"
        );
    }

    for method in WS_PROTOCOL_METHODS {
        assert!(
            !rpc_methods.contains(method),
            "WS protocol method {method} should stay out of RPC business methods"
        );
        assert!(
            !tauri_methods.contains(method),
            "WS protocol method {method} should stay out of Tauri compatibility methods"
        );
        assert!(
            ws_protocol.contains(method),
            "WS protocol whitelist contains stale entry {method}"
        );
    }
}

#[test]
fn rpc_business_methods_have_real_dispatch_arms() {
    let dispatch_methods = dispatch_match_methods();
    let missing_dispatch: Vec<_> = RPC_BUSINESS_METHODS
        .iter()
        .copied()
        .filter(|method| !dispatch_methods.contains(*method))
        .collect();

    assert!(
        missing_dispatch.is_empty(),
        "RPC business methods missing match arms in dispatch.rs: {:?}",
        missing_dispatch
    );
}

#[test]
fn frontend_invokes_are_backed_by_rpc_or_explicitly_desktop_only() {
    let frontend_methods = frontend_invoke_methods();
    let rpc_methods = sorted_set(RPC_BUSINESS_METHODS);
    let desktop_only = sorted_set(FRONTEND_DESKTOP_ONLY_METHODS);

    let missing: Vec<_> = frontend_methods
        .iter()
        .filter(|method| {
            !rpc_methods.contains(method.as_str()) && !desktop_only.contains(method.as_str())
        })
        .cloned()
        .collect();
    assert!(
        missing.is_empty(),
        "frontend invoke methods missing in RPC dispatch: {:?}",
        missing
    );

    let stale_allowlist: Vec<_> = FRONTEND_DESKTOP_ONLY_METHODS
        .iter()
        .copied()
        .filter(|method| rpc_methods.contains(method))
        .collect();
    assert!(
        stale_allowlist.is_empty(),
        "frontend desktop-only allowlist contains RPC-backed methods: {:?}",
        stale_allowlist
    );
}

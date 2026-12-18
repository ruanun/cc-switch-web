//! cc-switch-core
//!
//! 该 crate 提供与 UI 无关的核心业务封装，供 Web 服务器等复用。
//! 当前实现基于现有的 `cc_switch`（src-tauri）进行轻量封装，
//! 后续可以逐步将纯业务逻辑下沉到本 crate。

use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::{
    collections::HashMap,
    net::{SocketAddr, TcpStream},
    path::Path,
    time::Duration,
};

pub use cc_switch::HeadlessStatusCallback as S3AutoSyncStatusCallback;
pub use cc_switch::S3SyncSettings;
use cc_switch::{
    default_sql_export_file_name, export_database_sql, export_database_to_file, AppError,
    AppSettings, AppState, AppType, EndpointLatency, McpServer, OpenCodeModelRef,
    ProfilePayload, ProfileScope, ProfileService, Provider, ProviderService, SkillService,
    SpeedtestService,
};
/// 数据库句柄：Web 侧故障转移校验（require_failover_provider 等）直接读 DB。
pub use cc_switch::Database;
use chrono::Utc;
use indexmap::IndexMap;
use tokio::sync::RwLock;

/// 对外暴露的核心类型别名，便于直接使用
pub use cc_switch::{
    AppSettings as CoreAppSettings, AppType as CoreAppType, BackupEntry, ClaudeDesktopDefaultRoute,
    ClaudeDesktopStatus, CodexOAuthManager, CodexOAuthStatus, ConfigStatus, CopilotAuthManager,
    CopilotAuthStatus, CopilotModel, CopilotUsageResponse, CredentialStatus, DailyStats,
    DataSourceSummary, DeleteSessionOutcome, DeleteSessionRequest, DiscoverableSkill, FetchedModel,
    GitHubAccount, GitHubDeviceCodeResponse, HealthStatus, HermesMemoryLimits, HermesModelConfig,
    HermesWriteOutcome, ImportSkillSelection, InstallMethod, LogConfig, LogFilters,
    McpServer as CoreMcpServer, MemoryKind, ModelPricingInfo as CoreModelPricingInfo,
    ModelsDevSyncConfig, ModelsDevSyncState, ModelStats, OmoLocalFileData, OpenClawAgentsDefaults,
    OpenClawDefaultModel, OpenClawEnvConfig, OpenClawModelCatalogEntry, OpenClawToolsConfig,
    OptimizerConfig, PaginatedLogs, PiCurrentState, PiPromptFileKind, PiPromptFileSnapshot,
    PiPromptTemplate, PiSessionDiscovery, Provider as CoreProvider, ProviderLimitStatus,
    ProviderMeta, ProviderStats, RectifierConfig, RequestLogDetail, SessionSyncResult, SkillBackupEntry,
    SkillMigrationResult, SkillRepo, SkillStorageLocation, SkillUpdateInfo,
    SkillsMigrationPayload, SkillsShSearchResult, StreamCheckConfig, StreamCheckResult,
    StreamCheckService, SubscriptionQuota, UniversalProvider, UsageResult, UsageScript,
    UsageSummary, UsageSummaryByApp, WebDavSyncSettings, WslShellPreferenceInput,
    WEB_COMPAT_TAURI_COMMANDS,
};
pub use cc_switch::run_periodic_session_usage_sync;
/// 模式控制器（路由 / Stack / 直连）由桌面命令层使用；Web 服务器复用同一实现。
pub use cc_switch::mode;
/// 设备本地模式状态（`mode::state::stack` 读取 Stack 名单等），Web 服务器复用。
pub use cc_switch::live;
/// WorkBuddy 版本枚举：前端 `get_config_status` / `get_config_dir` 带 `workbuddyEdition`。
pub use cc_switch::WorkBuddyEdition;
/// Claude Code 官方订阅账号管理器（授权中心加号 / 登录流程），headless 由 CoreContext 持有。
pub use cc_switch::ClaudeAccountManager;

const AUTH_PROVIDER_GITHUB_COPILOT: &str = "github_copilot";
const AUTH_PROVIDER_CODEX_OAUTH: &str = "codex_oauth";
/// Claude Code 官方订阅账号：登录进程由 ClaudeAccountManager 管，Web 远程场景靠粘贴授权码完成
const AUTH_PROVIDER_CLAUDE_OFFICIAL: &str = "claude_official";

pub fn set_s3_auto_sync_status_callback(callback: S3AutoSyncStatusCallback) {
    cc_switch::set_s3_auto_sync_status_callback(callback);
}

// ========================
// Web 事件发布（进度类命令的降级通道）
// ========================
//
// 桌面端靠 `AppHandle.emit` / `tauri::ipc::Channel` 推中间进度；headless（Web runtime）
// 没有 tauri 句柄，由 Web 服务器在启动时注册一个发布器（见 crates/server state.rs），
// 进度回调统一经这里转发到服务器的 ws 事件通道（ServerEvent → `event` 通知）。

type WebEventPublisher = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

static WEB_EVENT_PUBLISHER: std::sync::OnceLock<WebEventPublisher> = std::sync::OnceLock::new();

/// 注册 Web 事件发布器（服务器启动时调用一次；重复注册以第一次为准）
pub fn set_web_event_publisher(publisher: WebEventPublisher) {
    let _ = WEB_EVENT_PUBLISHER.set(publisher);
}

/// 发布一个具名事件；未注册发布器（如单测环境）时静默丢弃
pub fn publish_web_event(name: &str, payload: serde_json::Value) {
    if let Some(publish) = WEB_EVENT_PUBLISHER.get() {
        publish(name, payload);
    }
}

/// 核心上下文
///
/// - 管理共享的数据库连接
/// - 管理 SkillService 等长生命周期服务
pub struct CoreContext {
    app_state: AppState,
    skill_service: Option<Arc<SkillService>>,
    copilot_auth_manager: Arc<RwLock<CopilotAuthManager>>,
    codex_oauth_manager: Arc<RwLock<CodexOAuthManager>>,
    claude_account_manager: Arc<ClaudeAccountManager>,
}

impl CoreContext {
    /// 初始化核心上下文
    ///
    /// - 打开/初始化 `~/.cc-switch/cc-switch.db`
    /// - 构造 `AppState`
    /// - 尝试初始化 `SkillService`（失败时只记录为 None，不阻塞其它功能）
    pub fn new() -> Result<Self, AppError> {
        let db = Arc::new(Database::init()?);
        let app_state = AppState::new(db);
        cc_switch::start_s3_auto_sync_worker(app_state.db.clone());
        let app_config_dir = cc_switch::get_app_config_dir();

        let skill_service = Some(Arc::new(SkillService::new()));

        Ok(Self {
            app_state,
            skill_service,
            copilot_auth_manager: Arc::new(RwLock::new(CopilotAuthManager::new(
                app_config_dir.clone(),
            ))),
            codex_oauth_manager: Arc::new(RwLock::new(CodexOAuthManager::new(
                app_config_dir.clone(),
            ))),
            claude_account_manager: Arc::new(ClaudeAccountManager::new(app_config_dir)),
        })
    }

    /// 获取应用状态（包含数据库）
    pub fn app_state(&self) -> &AppState {
        &self.app_state
    }

    pub fn from_app_state(app_state: AppState) -> Self {
        cc_switch::start_s3_auto_sync_worker(app_state.db.clone());
        let app_config_dir = cc_switch::get_app_config_dir();
        let skill_service = Some(Arc::new(SkillService::new()));
        Self {
            app_state,
            skill_service,
            copilot_auth_manager: Arc::new(RwLock::new(CopilotAuthManager::new(
                app_config_dir.clone(),
            ))),
            codex_oauth_manager: Arc::new(RwLock::new(CodexOAuthManager::new(
                app_config_dir.clone(),
            ))),
            claude_account_manager: Arc::new(ClaudeAccountManager::new(app_config_dir)),
        }
    }

    /// 获取 SkillService（如果初始化成功）
    pub fn skill_service(&self) -> Option<&Arc<SkillService>> {
        self.skill_service.as_ref()
    }

    /// Claude Code 官方订阅账号管理器（登录流程 / 账号表）
    pub fn claude_account_manager(&self) -> &Arc<ClaudeAccountManager> {
        &self.claude_account_manager
    }

    pub fn app_config_dir(&self) -> PathBuf {
        cc_switch::get_app_config_dir()
    }
}

fn ensure_auth_provider(auth_provider: &str) -> Result<&'static str, String> {
    match auth_provider {
        AUTH_PROVIDER_GITHUB_COPILOT => Ok(AUTH_PROVIDER_GITHUB_COPILOT),
        AUTH_PROVIDER_CODEX_OAUTH => Ok(AUTH_PROVIDER_CODEX_OAUTH),
        _ => Err(format!("Unsupported auth provider: {auth_provider}")),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ManagedAuthAccount {
    pub id: String,
    pub provider: String,
    pub login: String,
    pub avatar_url: Option<String>,
    pub authenticated_at: i64,
    pub is_default: bool,
    pub github_domain: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ManagedAuthStatus {
    pub provider: String,
    pub authenticated: bool,
    pub default_account_id: Option<String>,
    pub migration_error: Option<String>,
    /// 每个账号一行 JSON：字段集随 provider 不同（xAI/WorkBuddy/Claude 各有专属字段）
    pub accounts: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ManagedAuthDeviceCodeResponse {
    pub provider: String,
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
    /// 后端（CLI 进程）已经打开了登录页；前端不要再开一次（Claude 官方账号用）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_opened: Option<bool>,
}

fn map_account(
    provider: &str,
    account: GitHubAccount,
    default_account_id: Option<&str>,
) -> ManagedAuthAccount {
    ManagedAuthAccount {
        is_default: default_account_id == Some(account.id.as_str()),
        id: account.id,
        provider: provider.to_string(),
        login: account.login,
        avatar_url: account.avatar_url,
        authenticated_at: account.authenticated_at,
        github_domain: account.github_domain,
    }
}

fn map_device_code_response(
    provider: &str,
    response: GitHubDeviceCodeResponse,
) -> ManagedAuthDeviceCodeResponse {
    ManagedAuthDeviceCodeResponse {
        provider: provider.to_string(),
        device_code: response.device_code,
        user_code: response.user_code,
        verification_uri: response.verification_uri,
        expires_in: response.expires_in,
        interval: response.interval,
        browser_opened: None,
    }
}

fn import_database_with_post_sync<F>(
    db: Arc<Database>,
    import: F,
) -> Result<serde_json::Value, AppError>
where
    F: FnOnce(&Database) -> Result<String, AppError>,
{
    let db_for_sync = db.clone();
    let backup_id = import(&db)?;

    let warning = match ProviderService::sync_current_to_live(&AppState::new(db_for_sync.clone())) {
        Ok(()) => match cc_switch::reload_settings() {
            Ok(()) => None,
            Err(err) => Some(
                AppError::localized(
                    "sync.post_operation_sync_failed",
                    format!("后置同步状态失败: {err}"),
                    format!("Post-operation synchronization failed: {err}"),
                )
                .to_string(),
            ),
        },
        Err(err) => Some(
            AppError::localized(
                "sync.post_operation_sync_failed",
                format!("后置同步状态失败: {err}"),
                format!("Post-operation synchronization failed: {err}"),
            )
            .to_string(),
        ),
    };

    let mut payload = serde_json::json!({
        "success": true,
        "message": "SQL imported successfully",
        "backupId": backup_id,
    });

    if let Some(message) = warning {
        log::warn!("[Import] post-import sync warning: {message}");
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("warning".to_string(), serde_json::Value::String(message));
        }
    }

    Ok(payload)
}

// ========================
// Provider 相关 API
// ========================

/// 获取指定应用下的所有供应商
pub fn get_providers(ctx: &CoreContext, app: &str) -> Result<IndexMap<String, Provider>, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::list(ctx.app_state(), app_type).map_err(|e| e.to_string())
}

/// 获取指定应用的当前供应商 ID
pub fn get_current_provider(ctx: &CoreContext, app: &str) -> Result<String, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::current(ctx.app_state(), app_type).map_err(|e| e.to_string())
}

pub fn get_effective_current_provider(ctx: &CoreContext, app: &str) -> Result<String, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::get_effective_current_provider(&ctx.app_state().db, &app_type)
        .map_err(|e| e.to_string())
        .map(|provider| provider.unwrap_or_default())
}

pub fn get_proxy_flags(ctx: &CoreContext, app: &str) -> (bool, bool) {
    match AppType::from_str(app) {
        Ok(app_type) => ctx.app_state().db.get_proxy_flags_sync(&app_type),
        Err(_) => (false, false),
    }
}

/// 添加供应商
pub fn add_provider(ctx: &CoreContext, app: &str, provider: Provider) -> Result<bool, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::add(ctx.app_state(), app_type, provider, false).map_err(|e| e.to_string())
}

/// 更新供应商
pub fn update_provider(ctx: &CoreContext, app: &str, provider: Provider) -> Result<bool, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::update(ctx.app_state(), app_type, None, provider).map_err(|e| e.to_string())
}

/// 删除供应商
pub fn delete_provider(ctx: &CoreContext, app: &str, id: &str) -> Result<bool, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::delete(ctx.app_state(), app_type, id)
        .map(|_| true)
        .map_err(|e| e.to_string())
}

/// 切换供应商
pub fn switch_provider(ctx: &CoreContext, app: &str, id: &str) -> Result<bool, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::switch(ctx.app_state(), app_type, id)
        .map(|_| true)
        .map_err(|e| e.to_string())
}

/// 导入当前配置为默认供应商
pub fn import_default_config(ctx: &CoreContext, app: &str) -> Result<bool, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    // 手动导入编排与桌面命令层共用（GrokBuild 官方登录态补官方条目并激活）；
    // 启动自动导入不经过这里。
    ProviderService::import_default_config_manual(ctx.app_state(), app_type)
        .map_err(|e| e.to_string())
}

/// 更新多个供应商的排序
pub fn update_providers_sort_order(
    ctx: &CoreContext,
    app: &str,
    updates: &serde_json::Value,
) -> Result<bool, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    let updates = serde_json::from_value(updates.clone()).map_err(|e| e.to_string())?;
    ProviderService::update_sort_order(ctx.app_state(), app_type, updates)
        .map_err(|e| e.to_string())
}

/// 查询供应商用量
pub async fn query_provider_usage(
    ctx: &CoreContext,
    app: &str,
    provider_id: &str,
) -> Result<serde_json::Value, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    let result = ProviderService::query_usage(ctx.app_state(), app_type, provider_id)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(result).map_err(|e| e.to_string())
}

/// 测试用量脚本（使用当前编辑器中的脚本，不保存）
#[allow(clippy::too_many_arguments)]
pub async fn test_usage_script(
    ctx: &CoreContext,
    app: &str,
    provider_id: &str,
    script_code: &str,
    timeout: Option<u64>,
    api_key: Option<&str>,
    base_url: Option<&str>,
    access_token: Option<&str>,
    user_id: Option<&str>,
    template_type: Option<&str>,
) -> Result<serde_json::Value, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    let result = ProviderService::test_usage_script(
        ctx.app_state(),
        app_type,
        provider_id,
        script_code,
        timeout.unwrap_or(10),
        api_key,
        base_url,
        access_token,
        user_id,
        template_type,
    )
    .await
    .map_err(|e| e.to_string())?;
    serde_json::to_value(result).map_err(|e| e.to_string())
}

/// 读取当前生效的配置内容
pub fn read_live_provider_settings(app: &str) -> Result<serde_json::Value, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::read_live_settings(app_type).map_err(|e| e.to_string())
}

/// 获取供应商可用模型列表（前端 `fetch_models_for_config` 命令）
///
/// 前端会带上 v4 的四个扩展参数（camelCase 键，由 dispatch 解析）：
/// `customUserAgent`、`apiFormat`、`requestHeaders`、`includeNonChatModels`。
/// 门面拿不到 reqwest 的 `HeaderValue`（cc-switch-core 不依赖 reqwest），所以
/// 自定义 UA 塞进请求头映射传递：`build_model_fetch_headers` 里请求头 UA 的优先级
/// 本来就高于供应商自定义 UA（显式 UA > 请求头 UA > 默认兜底），语义等价；
/// 与桌面命令一致，非法 UA 静默忽略，不阻断取模型。
pub async fn fetch_models_for_config(
    base_url: &str,
    api_key: &str,
    is_full_url: bool,
    models_url: Option<&str>,
    custom_user_agent: Option<&str>,
    api_format: Option<&str>,
    request_headers: Option<&serde_json::Map<String, serde_json::Value>>,
    include_non_chat_models: bool,
) -> Result<Vec<FetchedModel>, String> {
    let mut headers: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    if let Some(map) = request_headers {
        for (name, value) in map {
            let Some(value) = value.as_str() else {
                return Err(format!("Invalid model-fetch header value for {name}: expected string"));
            };
            headers.insert(name.clone(), value.to_string());
        }
    }
    if let Some(ua) = custom_user_agent
        .map(str::trim)
        .filter(|ua| !ua.is_empty())
        .filter(|ua| {
            // HeaderValue 只收可见 ASCII（含空格与制表符）；与桌面 parse_custom_user_agent
            // 的 .ok().flatten() 一样，非法 UA 直接忽略。
            !ua.bytes().any(|byte| byte != b'\t' && (byte < 0x20 || byte > 0x7e))
        })
    {
        headers
            .entry("User-Agent".to_string())
            .or_insert_with(|| ua.to_string());
    }
    let headers = (!headers.is_empty()).then_some(headers);

    cc_switch::fetch_models(
        base_url,
        api_key,
        is_full_url,
        models_url,
        None,
        api_format,
        headers.as_ref(),
        include_non_chat_models,
    )
    .await
}

pub async fn get_subscription_quota(tool: &str) -> Result<SubscriptionQuota, String> {
    cc_switch::fetch_subscription_quota(tool).await
}

pub async fn get_codex_oauth_quota(account_id: Option<&str>) -> Result<SubscriptionQuota, String> {
    let manager = cc_switch::CodexOAuthManager::new(cc_switch::get_app_config_dir());
    let resolved = match account_id {
        Some(id) => Some(id.to_string()),
        None => manager.default_account_id().await,
    };
    let Some(id) = resolved else {
        return Ok(SubscriptionQuota {
            tool: "codex_oauth".to_string(),
            credential_status: CredentialStatus::NotFound,
            credential_message: None,
            success: false,
            tiers: vec![],
            extra_usage: None,
            reset_credits: None,
            credits_balance: None,
            plan_name: None,
            error: None,
            queried_at: None,
        });
    };

    let token = match manager.get_valid_token_for_account(&id).await {
        Ok(token) => token.to_owned(),
        Err(err) => {
            let message = format!("Codex OAuth token unavailable: {err}");
            return Ok(SubscriptionQuota {
                tool: "codex_oauth".to_string(),
                credential_status: CredentialStatus::Expired,
                credential_message: Some(message.clone()),
                success: false,
                tiers: vec![],
                extra_usage: None,
                reset_credits: None,
                credits_balance: None,
                plan_name: None,
                error: Some(message),
                queried_at: Some(Utc::now().timestamp_millis()),
            });
        }
    };

    cc_switch::query_codex_quota(
        &token,
        Some(&id),
        "codex_oauth",
        "Codex OAuth access token expired or rejected. Please re-login via cc-switch.",
    )
    .await
}

pub async fn get_codex_oauth_models(account_id: Option<&str>) -> Result<Vec<FetchedModel>, String> {
    let manager = cc_switch::CodexOAuthManager::new(cc_switch::get_app_config_dir());
    let resolved = match account_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => Some(id.to_string()),
        None => manager.default_account_id().await,
    };
    let Some(id) = resolved else {
        return Err("No ChatGPT account available".to_string());
    };

    let token = manager
        .get_valid_token_for_account(&id)
        .await
        .map_err(|e| format!("Codex OAuth token unavailable: {e}"))?;

    cc_switch::fetch_codex_oauth_models_with_token(&token, &id).await
}

pub async fn get_coding_plan_quota(
    base_url: &str,
    api_key: &str,
    access_key_id: Option<&str>,
    secret_access_key: Option<&str>,
    coding_plan_provider: Option<&str>,
    team_organization_id: Option<&str>,
    team_project_id: Option<&str>,
) -> Result<SubscriptionQuota, String> {
    cc_switch::fetch_coding_plan_quota(
        base_url,
        api_key,
        access_key_id,
        secret_access_key,
        coding_plan_provider,
        team_organization_id,
        team_project_id,
    )
    .await
}

pub async fn get_balance(base_url: &str, api_key: &str) -> Result<UsageResult, String> {
    cc_switch::fetch_balance(base_url, api_key).await
}

pub fn import_hermes_providers_from_live(ctx: &CoreContext) -> Result<usize, String> {
    cc_switch::import_hermes_providers_from_live(ctx.app_state()).map_err(|e| e.to_string())
}

pub async fn get_claude_desktop_status(ctx: &CoreContext) -> Result<ClaudeDesktopStatus, String> {
    let proxy_running = ctx.app_state().proxy_service.is_running().await;
    cc_switch::get_claude_desktop_status_raw(ctx.app_state().db.as_ref(), proxy_running)
        .map_err(|e| e.to_string())
}

pub fn get_claude_desktop_default_routes() -> Vec<ClaudeDesktopDefaultRoute> {
    cc_switch::get_claude_desktop_default_routes_raw()
}

pub fn import_claude_desktop_providers_from_claude(ctx: &CoreContext) -> Result<usize, String> {
    let claude_providers = ctx
        .app_state()
        .db
        .get_all_providers(&AppType::Claude)
        .map_err(|e| e.to_string())?;
    let existing_ids = ctx
        .app_state()
        .db
        .get_provider_ids(&AppType::ClaudeDesktop)
        .map_err(|e| e.to_string())?;

    let mut imported = 0usize;
    for provider in claude_providers.values() {
        if existing_ids.contains(&provider.id) {
            continue;
        }

        if matches!(
            provider
                .meta
                .as_ref()
                .and_then(|meta| meta.provider_type.as_deref()),
            Some("github_copilot") | Some("codex_oauth")
        ) {
            continue;
        }

        let mut desktop_provider = provider.clone();
        desktop_provider.in_failover_queue = false;
        let meta = desktop_provider.meta.get_or_insert_with(Default::default);

        if cc_switch::is_compatible_direct_provider(provider)
            && claude_provider_models_are_claude_safe(provider)
        {
            meta.claude_desktop_mode = Some(cc_switch::ClaudeDesktopMode::Direct);
        } else if let Some(routes) = suggested_claude_desktop_routes(provider) {
            meta.claude_desktop_mode = Some(cc_switch::ClaudeDesktopMode::Proxy);
            meta.claude_desktop_model_routes = routes;
        } else {
            continue;
        }

        ctx.app_state()
            .db
            .save_provider(&AppType::ClaudeDesktop, &desktop_provider)
            .map_err(|e| e.to_string())?;
        imported += 1;
    }

    Ok(imported)
}

pub fn get_hermes_live_provider_ids() -> Result<Vec<String>, String> {
    cc_switch::hermes_config::get_providers()
        .map(|providers| providers.keys().cloned().collect())
        .map_err(|e| e.to_string())
}

pub fn get_hermes_model_config() -> Result<Option<HermesModelConfig>, String> {
    cc_switch::hermes_config::get_model_config().map_err(|e| e.to_string())
}

pub fn get_hermes_memory(kind: MemoryKind) -> Result<String, String> {
    cc_switch::hermes_config::read_memory(kind).map_err(|e| e.to_string())
}

pub fn set_hermes_memory(kind: MemoryKind, content: &str) -> Result<(), String> {
    cc_switch::hermes_config::write_memory(kind, content).map_err(|e| e.to_string())
}

pub fn get_hermes_memory_limits() -> Result<HermesMemoryLimits, String> {
    cc_switch::hermes_config::read_memory_limits().map_err(|e| e.to_string())
}

pub fn set_hermes_memory_enabled(
    kind: MemoryKind,
    enabled: bool,
) -> Result<HermesWriteOutcome, String> {
    cc_switch::hermes_config::set_memory_enabled(kind, enabled).map_err(|e| e.to_string())
}

pub fn open_hermes_web_ui(path: Option<&str>) -> Result<String, String> {
    const HERMES_WEB_OFFLINE_ERROR: &str = "hermes_web_offline";

    let port = std::env::var("HERMES_WEB_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .unwrap_or(9119);
    let probe_addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&probe_addr, Duration::from_millis(1200))
        .map_err(|_| HERMES_WEB_OFFLINE_ERROR.to_string())?;

    let base = format!("http://127.0.0.1:{port}");
    let target = match path {
        Some(p) if p.starts_with('/') => format!("{base}{p}"),
        Some(p) if !p.is_empty() => format!("{base}/{p}"),
        _ => format!("{base}/"),
    };
    Ok(target)
}

pub fn launch_hermes_dashboard() -> Result<bool, String> {
    cc_switch::launch_terminal_command("hermes dashboard", "hermes_dashboard")?;
    Ok(true)
}

pub async fn auth_start_login(
    ctx: &CoreContext,
    auth_provider: &str,
    github_domain: Option<&str>,
    login_method: Option<&str>,
) -> Result<ManagedAuthDeviceCodeResponse, String> {
    // Claude 官方账号：在新账号目录里跑 `claude auth login`；远程浏览器回不到本机时，
    // 前端把授权后的地址 / 代码经 claude_account_submit_paste 交给正在等待的进程。
    if auth_provider == AUTH_PROVIDER_CLAUDE_OFFICIAL {
        // 与桌面一致：`copy_link` 表示前端要自己拿链接，不让 Claude Code 开浏览器
        let open_browser = login_method != Some("copy_link");
        let start = ctx
            .claude_account_manager()
            .start_login(open_browser)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(ManagedAuthDeviceCodeResponse {
            provider: AUTH_PROVIDER_CLAUDE_OFFICIAL.to_string(),
            device_code: start.flow_id,
            user_code: String::new(),
            verification_uri: start.auth_url,
            expires_in: start.expires_in,
            interval: 1,
            browser_opened: Some(start.browser_opened),
        });
    }
    let auth_provider = ensure_auth_provider(auth_provider)?;
    match auth_provider {
        AUTH_PROVIDER_GITHUB_COPILOT => {
            let auth_manager = ctx.copilot_auth_manager.read().await;
            let response = auth_manager
                .start_device_flow(github_domain)
                .await
                .map_err(|e| e.to_string())?;
            Ok(map_device_code_response(auth_provider, response))
        }
        AUTH_PROVIDER_CODEX_OAUTH => {
            let auth_manager = ctx.codex_oauth_manager.read().await;
            let response = auth_manager
                .start_device_flow(None)
                .await
                .map_err(|e| e.to_string())?;
            Ok(map_device_code_response(auth_provider, response))
        }
        _ => unreachable!(),
    }
}

pub async fn auth_poll_for_account(
    ctx: &CoreContext,
    auth_provider: &str,
    device_code: &str,
    github_domain: Option<&str>,
) -> Result<Option<serde_json::Value>, String> {
    // Claude 官方账号：轮询 `claude auth login` 进程；收录成功后与桌面一致地重写官方卡 live
    if auth_provider == AUTH_PROVIDER_CLAUDE_OFFICIAL {
        let manager = ctx.claude_account_manager();
        let account = manager.poll_login(device_code).await.map_err(|e| e.to_string())?;
        if account.is_some() {
            // 同一账号重新登录会换掉目录：正在用它的官方卡要把新目录写进 live
            cc_switch::refresh_claude_official_live_after_account_change(
                ctx.app_state(),
                manager,
            )
            .await?;
        }
        return Ok(account.map(claude_account_to_value));
    }
    let auth_provider = ensure_auth_provider(auth_provider)?;
    match auth_provider {
        AUTH_PROVIDER_GITHUB_COPILOT => {
            let auth_manager = ctx.copilot_auth_manager.write().await;
            match auth_manager
                .poll_for_token(device_code, github_domain)
                .await
            {
                Ok(account) => {
                    let default_account_id = auth_manager.get_status().await.default_account_id;
                    Ok(account.map(|account| {
                        serde_json::to_value(map_account(
                            auth_provider,
                            account,
                            default_account_id.as_deref(),
                        ))
                        .map_err(|e| e.to_string())
                    }).transpose()?)
                }
                Err(cc_switch::CopilotAuthError::AuthorizationPending) => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        }
        AUTH_PROVIDER_CODEX_OAUTH => {
            let auth_manager = ctx.codex_oauth_manager.write().await;
            let proxy_service = ctx.app_state().proxy_service.clone();
            match auth_manager
                .poll_for_token(device_code, || async {
                    proxy_service.lock_switch_for_app(AppType::Codex.as_str()).await
                })
                .await
            {
                Ok(account) => {
                    let default_account_id = auth_manager.get_status().await.default_account_id;
                    Ok(account.map(|account| {
                        serde_json::to_value(map_account(
                            auth_provider,
                            account,
                            default_account_id.as_deref(),
                        ))
                        .map_err(|e| e.to_string())
                    }).transpose()?)
                }
                Err(cc_switch::CodexOAuthError::AuthorizationPending) => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        }
        _ => unreachable!(),
    }
}

/// Claude 官方账号 → 授权中心账号 JSON（字段与桌面 `map_claude_account` 的序列化形状一致）
fn claude_account_to_value(account: cc_switch::ClaudeAccount) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": account.id,
        "provider": AUTH_PROVIDER_CLAUDE_OFFICIAL,
        "login": account.label(),
        "avatar_url": serde_json::Value::Null,
        "authenticated_at": account.authenticated_at,
        "is_default": false,
        "github_domain": "claude.ai",
        "reauth_required": false,
        "requires_reauth": account.requires_reauth,
    });
    let object = value.as_object_mut().expect("json! produces an object");
    if let Some(expires_at) = account.login_expires_at {
        object.insert("login_expires_at".into(), serde_json::json!(expires_at));
    }
    if let Some(plan) = account.plan {
        object.insert("plan".into(), serde_json::json!(plan));
    }
    if let Some(tier) = account.rate_limit_tier {
        object.insert("rate_limit_tier".into(), serde_json::json!(tier));
    }
    value
}

pub async fn auth_list_accounts(
    ctx: &CoreContext,
    auth_provider: &str,
) -> Result<Vec<serde_json::Value>, String> {
    // Claude 官方账号：账号表在 ClaudeAccountManager 里
    if auth_provider == AUTH_PROVIDER_CLAUDE_OFFICIAL {
        let accounts = ctx.claude_account_manager().list().await;
        return Ok(accounts.into_iter().map(claude_account_to_value).collect());
    }
    let auth_provider = ensure_auth_provider(auth_provider)?;
    let mapped: Vec<ManagedAuthAccount> = match auth_provider {
        AUTH_PROVIDER_GITHUB_COPILOT => {
            let auth_manager = ctx.copilot_auth_manager.read().await;
            let status = auth_manager.get_status().await;
            let default_account_id = status.default_account_id.clone();
            status
                .accounts
                .into_iter()
                .map(|account| map_account(auth_provider, account, default_account_id.as_deref()))
                .collect()
        }
        AUTH_PROVIDER_CODEX_OAUTH => {
            let auth_manager = ctx.codex_oauth_manager.read().await;
            let status = auth_manager.get_status().await;
            let default_account_id = status.default_account_id.clone();
            status
                .accounts
                .into_iter()
                .map(|account| map_account(auth_provider, account, default_account_id.as_deref()))
                .collect()
        }
        _ => unreachable!(),
    };
    Ok(mapped
        .into_iter()
        .map(|account| {
            serde_json::to_value(account).map_err(|e| e.to_string())
        })
        .collect::<Result<Vec<_>, String>>()?)
}

pub async fn auth_get_status(
    ctx: &CoreContext,
    auth_provider: &str,
) -> Result<ManagedAuthStatus, String> {
    // Claude 官方账号：账号表在 ClaudeAccountManager 里；「默认账号」概念是默认登录的槽位
    if auth_provider == AUTH_PROVIDER_CLAUDE_OFFICIAL {
        let accounts = ctx.claude_account_manager().list().await;
        return Ok(ManagedAuthStatus {
            provider: AUTH_PROVIDER_CLAUDE_OFFICIAL.to_string(),
            authenticated: !accounts.is_empty(),
            default_account_id: None,
            migration_error: None,
            accounts: accounts.into_iter().map(claude_account_to_value).collect(),
        });
    }
    let auth_provider = ensure_auth_provider(auth_provider)?;
    match auth_provider {
        AUTH_PROVIDER_GITHUB_COPILOT => {
            let auth_manager = ctx.copilot_auth_manager.read().await;
            let status = auth_manager.get_status().await;
            let default_account_id = status.default_account_id.clone();
            Ok(ManagedAuthStatus {
                provider: auth_provider.to_string(),
                authenticated: status.authenticated,
                default_account_id: default_account_id.clone(),
                migration_error: status.migration_error,
                accounts: status
                    .accounts
                    .into_iter()
                    .map(|account| {
                        serde_json::to_value(map_account(
                            auth_provider,
                            account,
                            default_account_id.as_deref(),
                        ))
                        .map_err(|e| e.to_string())
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            })
        }
        AUTH_PROVIDER_CODEX_OAUTH => {
            let auth_manager = ctx.codex_oauth_manager.read().await;
            let status = auth_manager.get_status().await;
            let default_account_id = status.default_account_id.clone();
            Ok(ManagedAuthStatus {
                provider: auth_provider.to_string(),
                authenticated: status.authenticated,
                default_account_id: default_account_id.clone(),
                migration_error: None,
                accounts: status
                    .accounts
                    .into_iter()
                    .map(|account| {
                        serde_json::to_value(map_account(
                            auth_provider,
                            account,
                            default_account_id.as_deref(),
                        ))
                        .map_err(|e| e.to_string())
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            })
        }
        _ => unreachable!(),
    }
}

/// `auth_cancel_login` headless 版：Web 侧只承载 codex_oauth 与 claude_official
/// 两种登录（agy/codebuddy 的终端登录是桌面专属）。与桌面一致：取消前竞态提交的
/// 账号已在 poll 内收录完成，这里只报告取消结果。
pub async fn auth_cancel_login(
    ctx: &CoreContext,
    auth_provider: &str,
    device_code: &str,
) -> Result<bool, String> {
    match auth_provider {
        AUTH_PROVIDER_CODEX_OAUTH => {
            let auth_manager = ctx.codex_oauth_manager.read().await;
            Ok(auth_manager.cancel_device_flow(device_code).await)
        }
        // 放弃登录：开始时为了让 CLI 进登录界面写的登出标记也删掉，原来的登录回来
        AUTH_PROVIDER_CLAUDE_OFFICIAL => {
            Ok(ctx.claude_account_manager().cancel_login(device_code).await)
        }
        other => Err(format!(
            "Login cancellation is only supported for Codex OAuth and Claude official (got: {other})"
        )),
    }
}

pub async fn auth_remove_account(
    ctx: &CoreContext,
    auth_provider: &str,
    account_id: &str,
) -> Result<(), String> {
    let auth_provider = ensure_auth_provider(auth_provider)?;
    match auth_provider {
        AUTH_PROVIDER_GITHUB_COPILOT => {
            let auth_manager = ctx.copilot_auth_manager.write().await;
            auth_manager
                .remove_account(account_id)
                .await
                .map_err(|e| e.to_string())
        }
        AUTH_PROVIDER_CODEX_OAUTH => {
            let auth_manager = ctx.codex_oauth_manager.write().await;
            auth_manager
                .remove_account(account_id)
                .await
                .map_err(|e| e.to_string())
        }
        _ => unreachable!(),
    }
}

pub async fn auth_set_default_account(
    ctx: &CoreContext,
    auth_provider: &str,
    account_id: &str,
) -> Result<(), String> {
    let auth_provider = ensure_auth_provider(auth_provider)?;
    match auth_provider {
        AUTH_PROVIDER_GITHUB_COPILOT => {
            let auth_manager = ctx.copilot_auth_manager.write().await;
            auth_manager
                .set_default_account(account_id)
                .await
                .map_err(|e| e.to_string())
        }
        AUTH_PROVIDER_CODEX_OAUTH => {
            let auth_manager = ctx.codex_oauth_manager.write().await;
            auth_manager
                .set_default_account(account_id)
                .await
                .map_err(|e| e.to_string())
        }
        _ => unreachable!(),
    }
}

pub async fn auth_logout(ctx: &CoreContext, auth_provider: &str) -> Result<(), String> {
    let auth_provider = ensure_auth_provider(auth_provider)?;
    match auth_provider {
        AUTH_PROVIDER_GITHUB_COPILOT => {
            let auth_manager = ctx.copilot_auth_manager.write().await;
            auth_manager.clear_auth().await.map_err(|e| e.to_string())
        }
        AUTH_PROVIDER_CODEX_OAUTH => {
            let auth_manager = ctx.codex_oauth_manager.write().await;
            auth_manager.clear_auth().await.map_err(|e| e.to_string())
        }
        _ => unreachable!(),
    }
}

pub async fn copilot_start_device_flow(
    ctx: &CoreContext,
    github_domain: Option<&str>,
) -> Result<GitHubDeviceCodeResponse, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    auth_manager
        .start_device_flow(github_domain)
        .await
        .map_err(|e| e.to_string())
}

pub async fn copilot_poll_for_auth(
    ctx: &CoreContext,
    device_code: &str,
    github_domain: Option<&str>,
) -> Result<bool, String> {
    let auth_manager = ctx.copilot_auth_manager.write().await;
    match auth_manager
        .poll_for_token(device_code, github_domain)
        .await
    {
        Ok(Some(_)) => Ok(true),
        Ok(None) => Ok(false),
        Err(cc_switch::CopilotAuthError::AuthorizationPending) => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

pub async fn copilot_poll_for_account(
    ctx: &CoreContext,
    device_code: &str,
    github_domain: Option<&str>,
) -> Result<Option<GitHubAccount>, String> {
    let auth_manager = ctx.copilot_auth_manager.write().await;
    match auth_manager
        .poll_for_token(device_code, github_domain)
        .await
    {
        Ok(account) => Ok(account),
        Err(cc_switch::CopilotAuthError::AuthorizationPending) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub async fn copilot_list_accounts(ctx: &CoreContext) -> Result<Vec<GitHubAccount>, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    Ok(auth_manager.list_accounts().await)
}

pub async fn copilot_remove_account(ctx: &CoreContext, account_id: &str) -> Result<(), String> {
    let auth_manager = ctx.copilot_auth_manager.write().await;
    auth_manager
        .remove_account(account_id)
        .await
        .map_err(|e| e.to_string())
}

pub async fn copilot_set_default_account(
    ctx: &CoreContext,
    account_id: &str,
) -> Result<(), String> {
    let auth_manager = ctx.copilot_auth_manager.write().await;
    auth_manager
        .set_default_account(account_id)
        .await
        .map_err(|e| e.to_string())
}

pub async fn copilot_get_auth_status(ctx: &CoreContext) -> Result<CopilotAuthStatus, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    Ok(auth_manager.get_status().await)
}

pub async fn copilot_is_authenticated(ctx: &CoreContext) -> Result<bool, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    // v4 移除了 is_authenticated()：改为取状态里的 authenticated（有任意账号即为 true）
    Ok(auth_manager.get_status().await.authenticated)
}

pub async fn copilot_logout(ctx: &CoreContext) -> Result<(), String> {
    let auth_manager = ctx.copilot_auth_manager.write().await;
    auth_manager.clear_auth().await.map_err(|e| e.to_string())
}

pub async fn copilot_get_token(ctx: &CoreContext) -> Result<String, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    auth_manager
        .get_valid_token()
        .await
        .map_err(|e| e.to_string())
}

pub async fn copilot_get_token_for_account(
    ctx: &CoreContext,
    account_id: &str,
) -> Result<String, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    auth_manager
        .get_valid_token_for_account(account_id)
        .await
        .map_err(|e| e.to_string())
}

pub async fn copilot_get_models(ctx: &CoreContext) -> Result<Vec<CopilotModel>, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    auth_manager.fetch_models().await.map_err(|e| e.to_string())
}

pub async fn copilot_get_models_for_account(
    ctx: &CoreContext,
    account_id: &str,
) -> Result<Vec<CopilotModel>, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    auth_manager
        .fetch_models_for_account(account_id)
        .await
        .map_err(|e| e.to_string())
}

pub async fn copilot_get_usage(ctx: &CoreContext) -> Result<CopilotUsageResponse, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    auth_manager.fetch_usage().await.map_err(|e| e.to_string())
}

pub async fn copilot_get_usage_for_account(
    ctx: &CoreContext,
    account_id: &str,
) -> Result<CopilotUsageResponse, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    auth_manager
        .fetch_usage_for_account(account_id)
        .await
        .map_err(|e| e.to_string())
}

fn claude_provider_models_are_claude_safe(provider: &Provider) -> bool {
    let Some(env) = provider
        .settings_config
        .get("env")
        .and_then(|value| value.as_object())
    else {
        return true;
    };

    [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
    ]
    .into_iter()
    .filter_map(|key| env.get(key).and_then(|value| value.as_str()))
    .map(str::trim)
    .filter(|value| !value.is_empty())
    .all(cc_switch::is_claude_safe_model_id)
}

fn suggested_claude_desktop_routes(
    provider: &Provider,
) -> Option<std::collections::HashMap<String, cc_switch::ClaudeDesktopModelRoute>> {
    let env = provider
        .settings_config
        .get("env")
        .and_then(|value| value.as_object())?;
    let mut routes = std::collections::HashMap::new();

    fn add_route(
        routes: &mut std::collections::HashMap<String, cc_switch::ClaudeDesktopModelRoute>,
        env: &serde_json::Map<String, serde_json::Value>,
        route_id: &str,
        env_key: &str,
        display_name: &str,
    ) {
        if let Some(model) = env
            .get(env_key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            routes.insert(
                route_id.to_string(),
                cc_switch::ClaudeDesktopModelRoute {
                    model: model.to_string(),
                    label_override: Some(display_name.to_string()),
                    supports_1m: Some(true),
                },
            );
        }
    }

    for spec in cc_switch::DEFAULT_PROXY_ROUTES {
        add_route(&mut routes, env, spec.route_id, spec.env_key, spec.route_id);
    }

    let primary_route = cc_switch::DEFAULT_PROXY_ROUTES[0];
    if !routes.contains_key(primary_route.route_id) {
        add_route(
            &mut routes,
            env,
            primary_route.route_id,
            "ANTHROPIC_MODEL",
            primary_route.route_id,
        );
    }

    (!routes.is_empty()).then_some(routes)
}

/// 获取自定义端点列表
pub fn get_custom_endpoints(
    ctx: &CoreContext,
    app: &str,
    provider_id: &str,
) -> Result<serde_json::Value, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    let endpoints = ProviderService::get_custom_endpoints(ctx.app_state(), app_type, provider_id)
        .map_err(|e| e.to_string())?;
    serde_json::to_value(endpoints).map_err(|e| e.to_string())
}

/// 添加自定义端点
pub fn add_custom_endpoint(
    ctx: &CoreContext,
    app: &str,
    provider_id: &str,
    url: String,
) -> Result<(), String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::add_custom_endpoint(ctx.app_state(), app_type, provider_id, url)
        .map_err(|e| e.to_string())
}

/// 删除自定义端点
pub fn remove_custom_endpoint(
    ctx: &CoreContext,
    app: &str,
    provider_id: &str,
    url: String,
) -> Result<(), String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::remove_custom_endpoint(ctx.app_state(), app_type, provider_id, url)
        .map_err(|e| e.to_string())
}

/// 更新端点最后使用时间
///
/// v4 上游移除了端点 last_used 追踪（provider_endpoints 不再记录），Web RPC 保留
/// 命令兼容但不再落库。
pub fn update_endpoint_last_used(
    _ctx: &CoreContext,
    _app: &str,
    _provider_id: &str,
    _url: String,
) -> Result<(), String> {
    Ok(())
}

pub async fn stream_check_provider(
    ctx: &CoreContext,
    app_type: &str,
    provider_id: &str,
) -> Result<StreamCheckResult, String> {
    let app_type = AppType::from_str(app_type).map_err(|e| e.to_string())?;
    let providers = ctx
        .app_state()
        .db
        .get_all_providers(&app_type)
        .map_err(|e| e.to_string())?;
    let provider = providers
        .get(provider_id)
        .ok_or_else(|| format!("供应商 {provider_id} 不存在"))?;

    // v4 的检查参数固定为默认值（不对用户开放）；Copilot 端点动态解析，与桌面命令一致。
    let config = StreamCheckConfig::default();
    let base_url_override = resolve_copilot_base_url_override(ctx, provider).await;

    StreamCheckService::check_with_retry(&app_type, provider, &config, base_url_override)
        .await
        .map_err(|e| e.to_string())
}

/// Copilot 供应商的 base_url 需要从 OAuth 管理器动态解析（按账号或默认端点），
/// 与桌面 `commands::stream_check::resolve_copilot_base_url_override` 语义一致；
/// 其余供应商传 `None`，由服务层从 settings_config 提取。
async fn resolve_copilot_base_url_override(
    ctx: &CoreContext,
    provider: &Provider,
) -> Option<String> {
    if !provider.is_github_copilot() {
        return None;
    }
    let is_full_url = provider
        .meta
        .as_ref()
        .and_then(|meta| meta.is_full_url)
        .unwrap_or(false);
    if is_full_url {
        return None;
    }

    let auth_manager = ctx.copilot_auth_manager.read().await;
    let account_id = provider
        .meta
        .as_ref()
        .and_then(|meta| meta.managed_account_id_for(AUTH_PROVIDER_GITHUB_COPILOT));

    let endpoint = match account_id.as_deref() {
        Some(id) => auth_manager.get_api_endpoint(id).await,
        None => auth_manager.get_default_api_endpoint().await,
    };

    Some(endpoint)
}

pub async fn stream_check_all_providers(
    ctx: &CoreContext,
    app_type: &str,
    proxy_targets_only: bool,
) -> Result<Vec<(String, StreamCheckResult)>, String> {
    let app_type = AppType::from_str(app_type).map_err(|e| e.to_string())?;
    let config = StreamCheckConfig::default();
    let providers = ctx
        .app_state()
        .db
        .get_all_providers(&app_type)
        .map_err(|e| e.to_string())?;

    let allowed_ids = if proxy_targets_only {
        let mut ids = std::collections::HashSet::new();
        if let Ok(Some(current_id)) = ctx.app_state().db.get_current_provider(&app_type) {
            ids.insert(current_id);
        }
        if let Ok(queue) = ctx.app_state().db.get_failover_queue(&app_type) {
            for item in queue {
                ids.insert(item.provider_id);
            }
        }
        Some(ids)
    } else {
        None
    };

    let mut results = Vec::new();
    for (id, provider) in providers {
        if let Some(ids) = &allowed_ids {
            if !ids.contains(&id) {
                continue;
            }
        }

        let base_url_override = resolve_copilot_base_url_override(ctx, &provider).await;
        let result = StreamCheckService::check_with_retry(&app_type, &provider, &config, base_url_override)
            .await
            .unwrap_or_else(|e| StreamCheckResult {
                status: HealthStatus::Failed,
                success: false,
                message: e.to_string(),
                response_time_ms: None,
                http_status: None,
                tested_at: Utc::now().timestamp(),
                retry_count: 0,
                error_kind: None,
            });

        results.push((id, result));
    }

    Ok(results)
}

/// v4 移除了连通性检查的持久化配置（参数固定默认值）；Web RPC 保留命令兼容，
/// 读取始终返回默认配置。
pub fn get_stream_check_config(_ctx: &CoreContext) -> Result<StreamCheckConfig, String> {
    Ok(StreamCheckConfig::default())
}

/// v4 移除了连通性检查的持久化配置；Web RPC 保留命令兼容，保存为无操作。
pub fn save_stream_check_config(_ctx: &CoreContext) -> Result<(), String> {
    Ok(())
}

pub fn get_usage_summary(
    ctx: &CoreContext,
    start_date: Option<i64>,
    end_date: Option<i64>,
    app_type: Option<&str>,
) -> Result<UsageSummary, String> {
    ctx.app_state()
        .db
        .get_usage_summary(start_date, end_date, app_type, None, None)
        .map_err(|e| e.to_string())
}

pub fn get_usage_summary_by_app(
    ctx: &CoreContext,
    start_date: Option<i64>,
    end_date: Option<i64>,
) -> Result<Vec<UsageSummaryByApp>, String> {
    ctx.app_state()
        .db
        .get_usage_summary_by_app(start_date, end_date, None, None)
        .map_err(|e| e.to_string())
}

pub fn get_usage_trends(
    ctx: &CoreContext,
    start_date: Option<i64>,
    end_date: Option<i64>,
    app_type: Option<&str>,
) -> Result<Vec<DailyStats>, String> {
    ctx.app_state()
        .db
        .get_daily_trends(start_date, end_date, app_type, None, None)
        .map_err(|e| e.to_string())
}

pub fn get_provider_stats(
    ctx: &CoreContext,
    start_date: Option<i64>,
    end_date: Option<i64>,
    app_type: Option<&str>,
) -> Result<Vec<ProviderStats>, String> {
    ctx.app_state()
        .db
        .get_provider_stats(start_date, end_date, app_type, None, None)
        .map_err(|e| e.to_string())
}

pub fn get_model_stats(
    ctx: &CoreContext,
    start_date: Option<i64>,
    end_date: Option<i64>,
    app_type: Option<&str>,
) -> Result<Vec<ModelStats>, String> {
    ctx.app_state()
        .db
        .get_model_stats(start_date, end_date, app_type, None, None)
        .map_err(|e| e.to_string())
}

pub fn get_request_logs(
    ctx: &CoreContext,
    filters: LogFilters,
    page: u32,
    page_size: u32,
) -> Result<PaginatedLogs, String> {
    ctx.app_state()
        .db
        .get_request_logs(&filters, page, page_size)
        .map_err(|e| e.to_string())
}

pub fn get_request_detail(
    ctx: &CoreContext,
    request_id: &str,
) -> Result<Option<RequestLogDetail>, String> {
    ctx.app_state()
        .db
        .get_request_detail(request_id)
        .map_err(|e| e.to_string())
}

pub async fn sync_session_usage(ctx: &CoreContext) -> Result<SessionSyncResult, String> {
    // 与桌面手动同步入口一致：持有互斥锁，避免与后台定期同步并发执行
    let _guard = cc_switch::session_sync_mutex().lock().await;
    let result = cc_switch::sync_all_session_usage(ctx.app_state().db.as_ref())
        .map_err(|e| e.to_string())?;

    if let Some(error) = result.errors.first() {
        log::warn!(
            "[SESSION-SYNC] completed with errors: imported={}, skipped={}, files_scanned={}, errors={}, first_error={}",
            result.imported,
            result.skipped,
            result.files_scanned,
            result.errors.len(),
            error
        );
    } else {
        log::info!(
            "[SESSION-SYNC] completed: imported={}, skipped={}, files_scanned={}",
            result.imported,
            result.skipped,
            result.files_scanned
        );
    }

    Ok(result)
}

pub fn get_usage_data_sources(ctx: &CoreContext) -> Result<Vec<DataSourceSummary>, String> {
    cc_switch::get_usage_data_sources_summary(ctx.app_state().db.as_ref())
        .map_err(|e| e.to_string())
}

pub fn get_model_pricing(ctx: &CoreContext) -> Result<Vec<CoreModelPricingInfo>, String> {
    cc_switch::list_model_pricing(&ctx.app_state().db).map_err(|e| e.to_string())
}

pub fn update_model_pricing(
    ctx: &CoreContext,
    model_id: String,
    display_name: String,
    input_cost: String,
    output_cost: String,
    cache_read_cost: String,
    cache_creation_cost: String,
) -> Result<(), String> {
    cc_switch::upsert_model_pricing(
        &ctx.app_state().db,
        model_id,
        display_name,
        input_cost,
        output_cost,
        cache_read_cost,
        cache_creation_cost,
    )
    .map_err(|e| e.to_string())
}

pub fn delete_model_pricing(ctx: &CoreContext, model_id: String) -> Result<(), String> {
    cc_switch::remove_model_pricing(&ctx.app_state().db, model_id).map_err(|e| e.to_string())
}

pub fn update_model_pricing_batch(
    ctx: &CoreContext,
    entries: Vec<CoreModelPricingInfo>,
) -> Result<usize, String> {
    cc_switch::update_model_pricing_batch(&ctx.app_state().db, entries).map_err(|e| e.to_string())
}

pub fn get_models_dev_sync_config(ctx: &CoreContext) -> Result<ModelsDevSyncState, String> {
    cc_switch::get_models_dev_sync_state(&ctx.app_state().db).map_err(|e| e.to_string())
}

pub fn save_models_dev_sync_config(
    ctx: &CoreContext,
    config: ModelsDevSyncConfig,
) -> Result<(), String> {
    cc_switch::save_models_dev_sync_config(&ctx.app_state().db, config).map_err(|e| e.to_string())
}

pub fn record_models_dev_sync_result(
    ctx: &CoreContext,
    synced_at: Option<i64>,
    error: Option<String>,
) -> Result<(), String> {
    cc_switch::record_models_dev_sync_result(&ctx.app_state().db, synced_at, error)
        .map_err(|e| e.to_string())
}

pub async fn rebuild_codex_usage(ctx: &CoreContext) -> Result<SessionSyncResult, String> {
    cc_switch::rebuild_codex_usage_db(ctx.app_state().db.clone())
        .await
        .map_err(|e| e.to_string())
}

pub fn get_pi_current_state(ctx: &CoreContext) -> Result<PiCurrentState, String> {
    cc_switch::PiStateService::current(ctx.app_state()).map_err(|e| e.to_string())
}

pub fn update_pi_provider_usage_script(
    ctx: &CoreContext,
    app: &str,
    id: &str,
    usage_script: UsageScript,
) -> Result<bool, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::ProviderService::update_pi_usage_script(ctx.app_state(), app_type, id, usage_script)
        .map_err(|e| e.to_string())
}

pub fn get_pi_session_discovery() -> PiSessionDiscovery {
    cc_switch::get_pi_session_discovery()
}

pub fn ensure_grokbuild_official_provider(ctx: &CoreContext) -> Result<bool, String> {
    cc_switch::ensure_grokbuild_official_provider(ctx.app_state())
}

pub async fn get_opencode_models() -> Result<Vec<OpenCodeModelRef>, String> {
    cc_switch::get_opencode_models().await
}

pub async fn get_xai_oauth_quota(
    account_id: Option<String>,
) -> Result<SubscriptionQuota, String> {
    let manager = cc_switch::XaiOAuthManager::new(cc_switch::get_app_config_dir());
    cc_switch::query_xai_oauth_quota(&manager, account_id).await
}

pub async fn get_xai_oauth_models(
    account_id: Option<String>,
) -> Result<Vec<FetchedModel>, String> {
    let manager = cc_switch::XaiOAuthManager::new(cc_switch::get_app_config_dir());
    cc_switch::fetch_xai_oauth_models(&manager, account_id).await
}

pub fn get_pi_prompt_file(kind: PiPromptFileKind) -> Result<PiPromptFileSnapshot, String> {
    cc_switch::PiPromptFileService::read(kind).map_err(|e| e.to_string())
}

pub fn replace_pi_prompt_file(
    kind: PiPromptFileKind,
    expected_revision: &str,
    content: &str,
) -> Result<PiPromptFileSnapshot, String> {
    cc_switch::PiPromptFileService::replace(kind, expected_revision, content)
        .map_err(|e| e.to_string())
}

pub fn delete_pi_prompt_file(
    kind: PiPromptFileKind,
    expected_revision: &str,
) -> Result<bool, String> {
    cc_switch::PiPromptFileService::delete(kind, expected_revision).map_err(|e| e.to_string())
}

pub fn list_pi_prompt_templates() -> Result<Vec<PiPromptTemplate>, String> {
    cc_switch::PiPromptTemplateService::list().map_err(|e| e.to_string())
}

pub fn delete_pi_prompt_template(slug: &str, expected_revision: &str) -> Result<bool, String> {
    cc_switch::PiPromptTemplateService::delete(slug, expected_revision).map_err(|e| e.to_string())
}

pub fn upsert_pi_prompt_template(
    slug: &str,
    original_slug: Option<&str>,
    expected_revision: &str,
    content: &str,
) -> Result<PiPromptTemplate, String> {
    cc_switch::PiPromptTemplateService::upsert(slug, original_slug, expected_revision, content)
        .map_err(|e| e.to_string())
}

pub fn check_provider_limits(
    ctx: &CoreContext,
    provider_id: &str,
    app_type: &str,
) -> Result<ProviderLimitStatus, String> {
    ctx.app_state()
        .db
        .check_provider_limits(provider_id, app_type)
        .map_err(|e| e.to_string())
}

/// 测试第三方/自定义供应商端点的网络延迟
pub async fn test_api_endpoints(
    urls: Vec<String>,
    timeout_secs: Option<u64>,
) -> Result<Vec<EndpointLatency>, String> {
    SpeedtestService::test_endpoints(urls, timeout_secs)
        .await
        .map_err(|e| e.to_string())
}

/// Web / 服务器模式下更新托盘菜单（无操作，返回 true 以兼容前端调用）
pub fn update_tray_menu(_ctx: &CoreContext) -> Result<bool, String> {
    Ok(true)
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileDto {
    pub id: String,
    pub name: String,
    pub payload: ProfilePayload,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

impl TryFrom<cc_switch::Profile> for ProfileDto {
    type Error = String;

    fn try_from(profile: cc_switch::Profile) -> Result<Self, Self::Error> {
        Ok(Self {
            id: profile.id,
            name: profile.name,
            payload: serde_json::from_str(&profile.payload).unwrap_or_default(),
            created_at: profile.created_at,
            updated_at: profile.updated_at,
        })
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentProfileIds {
    pub claude: Option<String>,
    pub claude_desktop: Option<String>,
    pub codex: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfilesResponse {
    pub profiles: Vec<ProfileDto>,
    pub current_ids: CurrentProfileIds,
}

pub fn ensure_claude_desktop_official_provider(ctx: &CoreContext) -> Result<bool, String> {
    ctx.app_state()
        .db
        .ensure_official_seed_by_id("claude-desktop-official", AppType::ClaudeDesktop)
        .map_err(|e| e.to_string())
}

pub fn ensure_codex_official_provider(ctx: &CoreContext) -> Result<bool, String> {
    ctx.app_state()
        .db
        .ensure_official_seed_by_id("codex-official", AppType::Codex)
        .map_err(|e| e.to_string())
}

pub fn update_toml_common_config_snippet(
    config_toml: &str,
    snippet_toml: &str,
    enabled: bool,
) -> Result<String, String> {
    cc_switch::update_toml_common_config_snippet(config_toml, snippet_toml, enabled)
        .map_err(|e| e.to_string())
}

pub fn has_codex_unify_history_backup() -> bool {
    cc_switch::has_codex_unify_history_backup()
}

pub async fn restore_codex_unified_history() -> Result<serde_json::Value, String> {
    let outcome = tokio::task::spawn_blocking(cc_switch::restore_codex_unified_history)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "restoredJsonlFiles": outcome.restored_jsonl_files,
        "restoredStateRows": outcome.restored_state_rows,
        "skippedReason": outcome.skipped_reason,
    }))
}

pub fn list_profiles(ctx: &CoreContext) -> Result<ProfilesResponse, String> {
    let profiles = ProfileService::list(ctx.app_state())?
        .into_iter()
        .map(ProfileDto::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    let db = &ctx.app_state().db;
    Ok(ProfilesResponse {
        profiles,
        current_ids: CurrentProfileIds {
            claude: db.get_current_profile_id(ProfileScope::Claude.as_str())?,
            claude_desktop: db.get_current_profile_id(ProfileScope::ClaudeDesktop.as_str())?,
            codex: db.get_current_profile_id(ProfileScope::Codex.as_str())?,
        },
    })
}

pub fn create_profile(ctx: &CoreContext, name: &str, scope: &str) -> Result<ProfileDto, String> {
    let scope = ProfileScope::parse(scope).map_err(|e| e.to_string())?;
    ProfileService::create(ctx.app_state(), name, scope)
        .map_err(|e| e.to_string())?
        .try_into()
}

pub fn update_profile(
    ctx: &CoreContext,
    id: &str,
    name: Option<String>,
    resnapshot: bool,
    scope: Option<&str>,
) -> Result<ProfileDto, String> {
    let scope = scope
        .map(ProfileScope::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    ProfileService::update(ctx.app_state(), id, name, resnapshot, scope)
        .map_err(|e| e.to_string())?
        .try_into()
}

pub fn delete_profile(ctx: &CoreContext, id: &str) -> Result<(), String> {
    ProfileService::delete(ctx.app_state(), id).map_err(|e| e.to_string())
}

pub fn clear_current_profile(ctx: &CoreContext, scope: &str) -> Result<(), String> {
    let scope = ProfileScope::parse(scope).map_err(|e| e.to_string())?;
    ctx.app_state()
        .db
        .set_current_profile_id(scope.as_str(), None)
        .map_err(|e| e.to_string())
}

pub async fn apply_profile(
    ctx: &CoreContext,
    id: &str,
    scope: &str,
) -> Result<(Vec<String>, ProfileScope), String> {
    let scope = ProfileScope::parse(scope).map_err(|e| e.to_string())?;
    let id = id.to_string();
    let state = AppState::new(ctx.app_state().db.clone());
    // v4 的 apply 只返回 warnings 列表（不再附带 should_stop_proxy）
    let warnings = tokio::task::spawn_blocking(move || {
        ProfileService::apply(&state, &id, scope).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok((warnings, scope))
}

fn required_s3_settings() -> Result<S3SyncSettings, String> {
    let settings =
        cc_switch::get_s3_sync_settings().ok_or_else(|| "S3 sync is not configured".to_string())?;
    if !settings.enabled {
        return Err("S3 sync is disabled".to_string());
    }
    Ok(settings)
}

pub async fn s3_test_connection(
    mut settings: S3SyncSettings,
    preserve_empty_secret: bool,
) -> Result<serde_json::Value, String> {
    if preserve_empty_secret && settings.secret_access_key.is_empty() {
        if let Some(existing) = cc_switch::get_s3_sync_settings() {
            settings.secret_access_key = existing.secret_access_key;
        }
    }
    cc_switch::s3_check_connection(&settings)
        .await
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "success": true, "message": "S3 connection ok" }))
}

pub async fn s3_sync_upload(
    ctx: &CoreContext,
    allow_plaintext_overwrite: Option<bool>,
) -> Result<serde_json::Value, String> {
    let mut settings = required_s3_settings()?;
    // 与桌面命令一致：参数缺省时不允许明文覆盖远端
    let result = cc_switch::s3_run_with_sync_lock(cc_switch::s3_upload(
        ctx.app_state().db.as_ref(),
        &mut settings,
        allow_plaintext_overwrite.unwrap_or(false),
    ))
    .await;
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            persist_s3_sync_error(&mut settings, &error, "manual");
            Err(error.to_string())
        }
    }
}

pub async fn s3_sync_download(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let mut settings = required_s3_settings()?;
    let _suppression = cc_switch::S3AutoSyncSuppressionGuard::new();
    let download_result = cc_switch::s3_run_with_sync_lock(cc_switch::s3_download(
        ctx.app_state().db.as_ref(),
        &mut settings,
    ))
    .await;
    let mut result = match download_result {
        Ok(value) => value,
        Err(error) => {
            persist_s3_sync_error(&mut settings, &error, "manual");
            return Err(error.to_string());
        }
    };
    let db = ctx.app_state().db.clone();
    if let Err(error) = tokio::task::spawn_blocking(move || cc_switch::sync_post_import(db))
        .await
        .map_err(|e| e.to_string())?
    {
        if let Some(object) = result.as_object_mut() {
            object.insert("warning".to_string(), serde_json::json!(error.to_string()));
        }
    }
    Ok(result)
}

pub fn s3_sync_save_settings(
    mut settings: S3SyncSettings,
    password_touched: bool,
) -> Result<serde_json::Value, String> {
    if let Some(existing) = cc_switch::get_s3_sync_settings() {
        if !password_touched && settings.secret_access_key.is_empty() {
            settings.secret_access_key = existing.secret_access_key;
        }
        settings.status = existing.status;
    }
    settings.normalize();
    settings.validate().map_err(|e| e.to_string())?;
    cc_switch::set_s3_sync_settings(Some(settings)).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "success": true }))
}

pub async fn s3_sync_fetch_remote_info() -> Result<serde_json::Value, String> {
    let settings = required_s3_settings()?;
    Ok(cc_switch::s3_fetch_remote_info(&settings)
        .await
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| serde_json::json!({ "empty": true })))
}

// ========================
// Settings 相关 API
// ========================

/// 获取应用设置
pub fn get_settings() -> AppSettings {
    cc_switch::get_settings_for_frontend()
}

/// 保存应用设置
pub async fn save_settings(ctx: &CoreContext, mut settings: AppSettings) -> Result<bool, String> {
    let db = ctx.app_state().db.clone();
    tokio::task::spawn_blocking(move || {
        let existing = cc_switch::get_settings();
        match (&mut settings.webdav_sync, &existing.webdav_sync) {
            (None, current) => settings.webdav_sync = current.clone(),
            (Some(incoming), Some(current)) if incoming.password.is_empty() => {
                incoming.password = current.password.clone();
            }
            _ => {}
        }
        match (&mut settings.s3_sync, &existing.s3_sync) {
            (None, current) => settings.s3_sync = current.clone(),
            (Some(incoming), Some(current)) if incoming.secret_access_key.is_empty() => {
                incoming.secret_access_key = current.secret_access_key.clone();
            }
            _ => {}
        }
        settings.local_migrations = existing.local_migrations.clone();
        let unify_enabled = settings.unify_codex_session_history;
        let unify_changed = unify_enabled != existing.unify_codex_session_history;
        cc_switch::update_settings(settings).map_err(|e| e.to_string())?;
        if unify_changed {
            let state = AppState::new(db);
            if let Err(error) = cc_switch::reapply_current_codex_official_live(&state) {
                let _ = cc_switch::update_settings(existing);
                return Err(error.to_string());
            }
            std::thread::spawn(move || {
                if let Err(error) =
                    cc_switch::apply_codex_history_setting_side_effect(unify_enabled)
                {
                    log::warn!("Codex unified history side effect failed: {error}");
                }
            });
        }
        Ok(true)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 获取整流器配置
pub fn get_rectifier_config(ctx: &CoreContext) -> Result<RectifierConfig, String> {
    ctx.app_state()
        .db
        .get_rectifier_config()
        .map_err(|e| e.to_string())
}

/// 设置整流器配置
pub fn set_rectifier_config(ctx: &CoreContext, config: RectifierConfig) -> Result<bool, String> {
    ctx.app_state()
        .db
        .set_rectifier_config(&config)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// 获取优化器配置
pub fn get_optimizer_config(ctx: &CoreContext) -> Result<OptimizerConfig, String> {
    ctx.app_state()
        .db
        .get_optimizer_config()
        .map_err(|e| e.to_string())
}

/// 设置优化器配置
pub fn set_optimizer_config(ctx: &CoreContext, config: OptimizerConfig) -> Result<bool, String> {
    ctx.app_state()
        .db
        .set_optimizer_config(&config)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// 获取日志配置
pub fn get_log_config(ctx: &CoreContext) -> Result<LogConfig, String> {
    ctx.app_state()
        .db
        .get_log_config()
        .map_err(|e| e.to_string())
}

/// 设置日志配置
pub fn set_log_config(ctx: &CoreContext, config: LogConfig) -> Result<bool, String> {
    ctx.app_state()
        .db
        .set_log_config(&config)
        .map_err(|e| e.to_string())?;
    log::set_max_level(config.to_level_filter());
    log::info!(
        "日志配置已更新: enabled={}, level={}",
        config.enabled,
        config.level
    );
    Ok(true)
}

/// 获取 Claude Code 配置状态
pub fn get_claude_config_status() -> ConfigStatus {
    cc_switch::get_claude_config_status_sync()
}

/// 获取指定应用配置状态
///
/// `workbuddy_edition` 是前端 `get_config_status` 附带的 `workbuddyEdition`
/// （"global" | "cn"）。与桌面命令一致：传了用传的版本，没传用设备当前选中版；
/// WorkBuddy AI 版（国际版）的目录和国内版不同，不能忽略。
pub fn get_config_status(app: &str, workbuddy_edition: Option<&str>) -> Result<ConfigStatus, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    let workbuddy_edition = match workbuddy_edition {
        Some(raw) => Some(
            WorkBuddyEdition::parse(raw)
                .ok_or_else(|| format!("无效的 WorkBuddy 版本: {raw}"))?,
        ),
        None => None,
    };
    let status = match app_type {
        AppType::Claude => cc_switch::get_claude_config_status_sync(),
        AppType::Codex => {
            let auth_path = cc_switch::get_codex_auth_path();
            ConfigStatus {
                exists: auth_path.exists(),
                path: cc_switch::get_codex_config_dir()
                    .to_string_lossy()
                    .to_string(),
            }
        }
        AppType::Gemini => {
            let env_path = cc_switch::get_gemini_env_path();
            ConfigStatus {
                exists: env_path.exists(),
                path: cc_switch::get_gemini_dir().to_string_lossy().to_string(),
            }
        }
        AppType::OpenCode => {
            let config_path = cc_switch::get_opencode_config_path().map_err(|e| e.to_string())?;
            ConfigStatus {
                exists: config_path.try_exists().map_err(|e| e.to_string())?,
                path: cc_switch::get_opencode_dir().to_string_lossy().to_string(),
            }
        }
        AppType::OpenClaw => {
            let config_path = cc_switch::get_openclaw_config_path();
            ConfigStatus {
                exists: config_path.exists(),
                path: cc_switch::get_openclaw_dir().to_string_lossy().to_string(),
            }
        }
        AppType::GrokBuild => {
            let config_path = cc_switch::get_grok_config_path();
            ConfigStatus {
                exists: config_path.exists(),
                path: cc_switch::get_grok_config_dir().to_string_lossy().to_string(),
            }
        }
        AppType::Pi => {
            let config_path = cc_switch::get_pi_models_path().map_err(|e| e.to_string())?;
            ConfigStatus {
                exists: config_path.exists(),
                path: cc_switch::get_pi_agent_dir()
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .to_string(),
            }
        }
        AppType::WorkBuddy => {
            // 与桌面一致：`workbuddy_edition.map(data_dir_for).unwrap_or_else(data_dir)`。
            // 存在性仍按目录判断（与下方 v4 新应用一致，桌面是逐文件检测）。
            let dir = match workbuddy_edition {
                Some(edition) => workbuddy_data_dir_for_edition(edition),
                None => cc_switch::app_config_dir(app_type.as_str())?,
            };
            ConfigStatus {
                exists: dir.exists(),
                path: dir.to_string_lossy().to_string(),
            }
        }
        AppType::Mcode
        | AppType::Kimi
        | AppType::Dsh
        | AppType::Agy
        | AppType::Omp
        | AppType::Copilot
        | AppType::Codebuddy
        | AppType::ZCode
        | AppType::Qoder => {
            // v4 新增应用：Web 侧按各应用的配置目录给出状态（存在性以目录为准，
            // 与桌面版逐文件检测略有差异）。
            let dir = cc_switch::app_config_dir(app_type.as_str())?;
            ConfigStatus {
                exists: dir.exists(),
                path: dir.to_string_lossy().to_string(),
            }
        }
        AppType::ClaudeDesktop | AppType::Hermes => ConfigStatus {
            exists: false,
            path: String::new(),
        },
    };

    Ok(status)
}

/// WorkBuddy 指定版本的数据目录。
///
/// 桌面侧 `workbuddy_config::data_dir_for` 是 pub(crate)，crates 侧拿不到；这里按
/// 相同的解析顺序复刻：设置里的版本目录覆盖 → 环境变量覆盖（`WORKBUDDY_AI_CONFIG_DIR`
/// 只给国际版；`WORKBUDDY_CONFIG_DIR` 按路径末段归属）→ 家目录默认（`.workbuddy` /
/// `.workbuddy-ai`）。桌面侧解析逻辑改动时需同步。
fn workbuddy_data_dir_for_edition(edition: WorkBuddyEdition) -> std::path::PathBuf {
    let home = headless_home_dir();

    // settings.rs::resolve_override_path + get_workbuddy_override_dir：设置里的目录
    // 覆盖（两版彼此独立），~ 前缀按家目录展开。
    let resolve_override = |raw: &str, home: &std::path::Path| -> std::path::PathBuf {
        if raw == "~" {
            return home.to_path_buf();
        }
        if let Some(stripped) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
            return stripped
                .split(['/', '\\'])
                .fold(home.to_path_buf(), |path, part| path.join(part));
        }
        std::path::PathBuf::from(raw)
    };
    let settings = cc_switch::get_settings();
    let override_dir = match edition {
        WorkBuddyEdition::Cn => settings.workbuddy_config_dir.as_deref(),
        WorkBuddyEdition::Global => settings.workbuddy_ai_config_dir.as_deref(),
    }
    .map(|raw| resolve_override(raw, &home));
    if let Some(dir) = override_dir {
        return dir;
    }

    // workbuddy_config.rs::resolve_data_dir：环境变量覆盖。
    let explicit = |value: Option<String>| -> Option<std::path::PathBuf> {
        value
            .map(|path| path.trim().to_string())
            .filter(|path| !path.is_empty())
            .map(std::path::PathBuf::from)
    };
    let config_override = explicit(std::env::var("WORKBUDDY_CONFIG_DIR").ok());
    let ai_override = explicit(std::env::var("WORKBUDDY_AI_CONFIG_DIR").ok());
    if edition == WorkBuddyEdition::Global {
        if let Some(path) = ai_override {
            return path;
        }
    }
    // WORKBUDDY_CONFIG_DIR 只在路径末段与版本匹配时生效：末段 .workbuddy-ai 归国际版，
    // 其余（默认 .workbuddy）归国内版，保证凭据路径不跨版本串读。
    if let Some(path) = config_override.filter(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case(".workbuddy-ai") == (edition == WorkBuddyEdition::Global)
            })
    }) {
        return path;
    }

    home.join(edition.dir_name())
}

/// config.rs::get_home_dir 的 headless 简化版：测试覆盖 → USERPROFILE（Windows）→
/// HOME → 当前目录。
fn headless_home_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("CC_SWITCH_TEST_HOME") {
        let trimmed = dir.to_string_lossy().trim().to_string();
        if !trimmed.is_empty() {
            return std::path::PathBuf::from(trimmed);
        }
    }
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
        return std::path::PathBuf::from(dir);
    }
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// 重启应用 (stub - not applicable for web server)
pub fn restart_app() -> Result<bool, String> {
    // Web server mode does not support app restart
    // Return true to indicate the request was received
    Ok(true)
}

/// 检查更新 (stub - not applicable for web server)
/// Returns the update URL for the client to handle
pub fn check_for_updates() -> Result<String, String> {
    Ok("https://github.com/farion1231/cc-switch/releases/latest".to_string())
}

/// 判断是否为便携版运行
pub fn is_portable_mode() -> Result<bool, String> {
    let exe_path = std::env::current_exe().map_err(|e| format!("获取可执行路径失败: {e}"))?;
    if let Some(dir) = exe_path.parent() {
        Ok(dir.join("portable.ini").is_file())
    } else {
        Ok(false)
    }
}

/// 获取配置目录路径
///
/// v4 新增了 10 个应用，桌面端 `commands::config::app_config_dir` 是唯一的
/// 全量映射表，这里直接复用它（含 Codex/Agy/Qoder/WorkBuddy 等）。
pub fn get_config_dir(app: &str) -> Result<String, String> {
    cc_switch::app_config_dir(app).map(|dir| dir.to_string_lossy().to_string())
}

/// 打开配置文件夹 (stub - not applicable for web server)
/// Returns the path for the client to handle
pub fn open_config_folder(app: &str) -> Result<String, String> {
    get_config_dir(app)
}

/// 选择目录 (stub - not applicable for web server)
/// Returns None as directory picking requires native dialog
pub fn pick_directory() -> Result<Option<String>, String> {
    Ok(None)
}

/// 获取 Claude Code 配置文件路径
pub fn get_claude_code_config_path() -> String {
    cc_switch::get_claude_settings_path()
        .to_string_lossy()
        .to_string()
}

/// 获取应用配置文件路径
pub fn get_app_config_path() -> String {
    cc_switch::get_app_config_path()
        .to_string_lossy()
        .to_string()
}

/// 获取应用配置目录路径
pub fn get_app_config_dir() -> String {
    cc_switch::get_app_config_dir()
        .to_string_lossy()
        .to_string()
}

/// 打开应用配置文件夹 (stub - not applicable for web server)
/// Returns the path for the client to handle
pub fn open_app_config_folder() -> Result<String, String> {
    Ok(get_app_config_dir())
}

/// 获取 app_config_dir 覆盖配置
/// In web mode, we read from environment variable or return None
pub fn get_app_config_dir_override() -> Option<String> {
    std::env::var("CC_SWITCH_CONFIG_DIR").ok()
}

/// 设置 app_config_dir 覆盖配置 (stub - not fully applicable for web server)
/// In web mode, this would require server restart to take effect
pub fn set_app_config_dir_override(_path: Option<&str>) -> Result<bool, String> {
    // Web server mode does not support runtime config dir changes
    // The config dir is determined at startup
    Ok(true)
}

/// 应用 Claude 插件配置
pub fn apply_claude_plugin_config(official: bool) -> Result<bool, String> {
    if official {
        cc_switch::clear_claude_config().map_err(|e| e.to_string())
    } else {
        cc_switch::write_claude_config().map_err(|e| e.to_string())
    }
}

/// 保存文件对话框 (stub - not applicable for web server)
/// Returns None as file dialogs require native UI
pub fn save_file_dialog() -> Result<Option<String>, String> {
    Ok(None)
}

/// 打开文件对话框 (stub - not applicable for web server)
/// Returns None as file dialogs require native UI
pub fn open_file_dialog() -> Result<Option<String>, String> {
    Ok(None)
}

/// 导出配置到文件
pub fn export_config_to_file(
    ctx: &CoreContext,
    file_path: &str,
) -> Result<serde_json::Value, String> {
    let target_path = std::path::PathBuf::from(file_path);
    export_database_to_file(ctx.app_state().db.clone(), &target_path).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "success": true,
        "message": "SQL exported successfully",
        "filePath": file_path
    }))
}

pub fn export_config_as_sql(ctx: &CoreContext) -> Result<(String, Vec<u8>), String> {
    let file_name = default_sql_export_file_name();
    let sql = export_database_sql(ctx.app_state().db.clone()).map_err(|e| e.to_string())?;
    Ok((file_name, sql.into_bytes()))
}

/// 从文件导入配置
pub fn import_config_from_file(
    ctx: &CoreContext,
    file_path: &str,
) -> Result<serde_json::Value, String> {
    let path_buf = std::path::PathBuf::from(file_path);
    import_database_with_post_sync(ctx.app_state().db.clone(), |db| db.import_sql(&path_buf))
        .map_err(|e| e.to_string())
}

pub fn import_config_from_sql_bytes(
    ctx: &CoreContext,
    sql_bytes: &[u8],
) -> Result<serde_json::Value, String> {
    let sql_content =
        std::str::from_utf8(sql_bytes).map_err(|e| format!("SQL 文件编码无效: {e}"))?;
    import_database_with_post_sync(ctx.app_state().db.clone(), |db| {
        db.import_sql_string(sql_content)
    })
    .map_err(|e| e.to_string())
}

/// 同步当前供应商到 live 配置
pub fn sync_current_providers_live(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    ProviderService::sync_current_to_live(ctx.app_state()).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "success": true,
        "message": "Live configuration synchronized"
    }))
}

/// 打开 ZIP 文件对话框 (stub - not applicable for web server)
pub fn open_zip_file_dialog() -> Result<Option<String>, String> {
    Ok(None)
}

/// 创建数据库备份
pub fn create_db_backup(ctx: &CoreContext) -> Result<String, String> {
    match ctx
        .app_state()
        .db
        .backup_database_file()
        .map_err(|e| e.to_string())?
    {
        Some(path) => Ok(path
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default()),
        None => Err("Database file not found, backup skipped".to_string()),
    }
}

/// 列出数据库备份
pub fn list_db_backups() -> Result<Vec<BackupEntry>, String> {
    cc_switch::Database::list_backups().map_err(|e| e.to_string())
}

/// 恢复数据库备份
pub fn restore_db_backup(ctx: &CoreContext, filename: &str) -> Result<String, String> {
    ctx.app_state()
        .db
        .restore_from_backup(filename)
        .map_err(|e| e.to_string())
}

/// 重命名数据库备份
pub fn rename_db_backup(old_filename: &str, new_name: &str) -> Result<String, String> {
    cc_switch::Database::rename_backup(old_filename, new_name).map_err(|e| e.to_string())
}

/// 删除数据库备份
pub fn delete_db_backup(filename: &str) -> Result<(), String> {
    cc_switch::Database::delete_backup(filename).map_err(|e| e.to_string())
}

fn webdav_not_configured_error() -> String {
    cc_switch::AppError::localized(
        "webdav.sync.not_configured",
        "未配置 WebDAV 同步",
        "WebDAV sync is not configured.",
    )
    .to_string()
}

fn webdav_sync_disabled_error() -> String {
    cc_switch::AppError::localized(
        "webdav.sync.disabled",
        "WebDAV 同步未启用",
        "WebDAV sync is disabled.",
    )
    .to_string()
}

fn require_enabled_webdav_settings() -> Result<WebDavSyncSettings, String> {
    let settings = cc_switch::get_webdav_sync_settings().ok_or_else(webdav_not_configured_error)?;
    if !settings.enabled {
        return Err(webdav_sync_disabled_error());
    }
    Ok(settings)
}

fn resolve_password_for_request(
    mut incoming: WebDavSyncSettings,
    existing: Option<WebDavSyncSettings>,
    preserve_empty_password: bool,
) -> WebDavSyncSettings {
    if let Some(existing_settings) = existing {
        if preserve_empty_password && incoming.password.is_empty() {
            incoming.password = existing_settings.password;
        }
    }
    incoming
}

fn persist_s3_sync_error(settings: &mut S3SyncSettings, error: &cc_switch::AppError, source: &str) {
    settings.status.last_error = Some(error.to_string());
    settings.status.last_error_source = Some(source.to_string());
    let _ = cc_switch::update_s3_sync_status(settings.status.clone());
}

fn persist_sync_error(
    settings: &mut WebDavSyncSettings,
    error: &cc_switch::AppError,
    source: &str,
) {
    settings.status.last_error = Some(error.to_string());
    settings.status.last_error_source = Some(source.to_string());
    let _ = cc_switch::update_webdav_sync_status(settings.status.clone());
}

fn post_sync_warning(err: impl std::fmt::Display) -> String {
    cc_switch::AppError::localized(
        "sync.post_operation_sync_failed",
        format!("后置同步状态失败: {err}"),
        format!("Post-operation synchronization failed: {err}"),
    )
    .to_string()
}

fn attach_warning(mut value: serde_json::Value, warning: Option<String>) -> serde_json::Value {
    if let Some(message) = warning {
        if let Some(obj) = value.as_object_mut() {
            obj.insert("warning".to_string(), serde_json::Value::String(message));
        }
    }
    value
}

/// 测试 WebDAV 连接
pub async fn webdav_test_connection(
    settings: WebDavSyncSettings,
    preserve_empty_password: Option<bool>,
) -> Result<serde_json::Value, String> {
    let preserve_empty = preserve_empty_password.unwrap_or(true);
    let resolved = resolve_password_for_request(
        settings,
        cc_switch::get_webdav_sync_settings(),
        preserve_empty,
    );
    cc_switch::webdav_check_connection(&resolved)
        .await
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "success": true,
        "message": "WebDAV connection ok"
    }))
}

/// 上传 WebDAV 同步快照
pub async fn webdav_sync_upload(
    ctx: &CoreContext,
    allow_plaintext_overwrite: Option<bool>,
) -> Result<serde_json::Value, String> {
    let db = ctx.app_state().db.clone();
    let mut settings = require_enabled_webdav_settings()?;

    // 与桌面命令一致：参数缺省时不允许明文覆盖远端
    let result = cc_switch::webdav_run_with_sync_lock(cc_switch::webdav_upload(
        &db,
        &mut settings,
        allow_plaintext_overwrite.unwrap_or(false),
    ))
    .await;
    match result {
        Ok(value) => Ok(value),
        Err(err) => {
            persist_sync_error(&mut settings, &err, "manual");
            Err(err.to_string())
        }
    }
}

/// 下载 WebDAV 同步快照
pub async fn webdav_sync_download(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let db = ctx.app_state().db.clone();
    let mut settings = require_enabled_webdav_settings()?;

    let result =
        cc_switch::webdav_run_with_sync_lock(cc_switch::webdav_download(&db, &mut settings)).await;
    let mut value = match result {
        Ok(value) => value,
        Err(err) => {
            persist_sync_error(&mut settings, &err, "manual");
            return Err(err.to_string());
        }
    };

    let warning = match ProviderService::sync_current_to_live(ctx.app_state()) {
        Ok(()) => match cc_switch::reload_settings() {
            Ok(()) => None,
            Err(err) => Some(post_sync_warning(err)),
        },
        Err(err) => Some(post_sync_warning(err)),
    };
    if let Some(msg) = warning.as_ref() {
        log::warn!("[WebDAV] post-download sync warning: {msg}");
    }
    value = attach_warning(value, warning);
    Ok(value)
}

/// 保存 WebDAV 同步设置
pub fn webdav_sync_save_settings(
    settings: WebDavSyncSettings,
    password_touched: Option<bool>,
) -> Result<serde_json::Value, String> {
    let password_touched = password_touched.unwrap_or(false);
    let existing = cc_switch::get_webdav_sync_settings();
    let mut sync_settings =
        resolve_password_for_request(settings, existing.clone(), !password_touched);

    if let Some(existing_settings) = existing {
        sync_settings.status = existing_settings.status;
    }

    sync_settings.normalize();
    sync_settings.validate().map_err(|e| e.to_string())?;
    cc_switch::set_webdav_sync_settings(Some(sync_settings)).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "success": true }))
}

/// 获取 WebDAV 远端信息
pub async fn webdav_sync_fetch_remote_info() -> Result<serde_json::Value, String> {
    let settings = require_enabled_webdav_settings()?;
    let info = cc_switch::webdav_fetch_remote_info(&settings)
        .await
        .map_err(|e| e.to_string())?;
    Ok(info.unwrap_or_else(|| serde_json::json!({ "empty": true })))
}

/// 获取统一供应商列表
pub fn get_universal_providers(
    ctx: &CoreContext,
) -> Result<std::collections::HashMap<String, UniversalProvider>, String> {
    ProviderService::list_universal(ctx.app_state()).map_err(|e| e.to_string())
}

/// 获取单个统一供应商
pub fn get_universal_provider(
    ctx: &CoreContext,
    id: &str,
) -> Result<Option<UniversalProvider>, String> {
    ctx.app_state()
        .db
        .get_universal_provider(id)
        .map_err(|e| e.to_string())
}

/// 新增或更新统一供应商
pub fn upsert_universal_provider(
    ctx: &CoreContext,
    provider: UniversalProvider,
) -> Result<bool, String> {
    ProviderService::upsert_universal(ctx.app_state(), provider).map_err(|e| e.to_string())
}

/// 删除统一供应商
pub fn delete_universal_provider(ctx: &CoreContext, id: &str) -> Result<bool, String> {
    ProviderService::delete_universal(ctx.app_state(), id).map_err(|e| e.to_string())
}

/// 同步统一供应商到各应用 live 配置
pub fn sync_universal_provider(ctx: &CoreContext, id: &str) -> Result<bool, String> {
    ProviderService::sync_universal_to_apps(ctx.app_state(), id).map_err(|e| e.to_string())
}

const ALLOWED_WORKSPACE_FILES: &[&str] = &[
    "AGENTS.md",
    "SOUL.md",
    "USER.md",
    "IDENTITY.md",
    "TOOLS.md",
    "MEMORY.md",
    "HEARTBEAT.md",
    "BOOTSTRAP.md",
    "BOOT.md",
];

fn validate_workspace_filename(filename: &str) -> Result<(), String> {
    if !ALLOWED_WORKSPACE_FILES.contains(&filename) {
        return Err(format!(
            "Invalid workspace filename: {filename}. Allowed: {}",
            ALLOWED_WORKSPACE_FILES.join(", ")
        ));
    }
    Ok(())
}

fn validate_daily_memory_filename(filename: &str) -> Result<(), String> {
    let bytes = filename.as_bytes();
    let valid = bytes.len() == 13
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && filename.ends_with(".md")
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit);
    if !valid {
        return Err(format!(
            "Invalid daily memory filename: {filename}. Expected: YYYY-MM-DD.md"
        ));
    }
    Ok(())
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn workspace_root() -> std::path::PathBuf {
    cc_switch::get_openclaw_dir().join("workspace")
}

fn memory_root() -> std::path::PathBuf {
    workspace_root().join("memory")
}

/// 读取工作区文件
pub fn read_workspace_file(filename: &str) -> Result<Option<String>, String> {
    validate_workspace_filename(filename)?;
    let path = workspace_root().join(filename);
    if !path.exists() {
        return Ok(None);
    }
    std::fs::read_to_string(&path)
        .map(Some)
        .map_err(|e| format!("Failed to read workspace file {filename}: {e}"))
}

/// 写入工作区文件
pub fn write_workspace_file(filename: &str, content: &str) -> Result<(), String> {
    validate_workspace_filename(filename)?;
    let root = workspace_root();
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("Failed to create workspace directory: {e}"))?;
    let path = root.join(filename);
    cc_switch::write_text_file(&path, content).map_err(|e| e.to_string())
}

/// 列出 daily memory 文件
pub fn list_daily_memory_files() -> Result<Vec<serde_json::Value>, String> {
    let root = memory_root();
    if !root.exists() {
        return Ok(Vec::new());
    }

    let mut files = Vec::new();
    for entry in
        std::fs::read_dir(&root).map_err(|e| format!("Failed to read memory directory: {e}"))?
    {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".md") {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(meta) if meta.is_file() => meta,
            _ => continue,
        };
        let modified_at = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let preview = std::fs::read_to_string(entry.path())
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect::<String>();
        files.push(serde_json::json!({
            "filename": name,
            "date": name.trim_end_matches(".md"),
            "sizeBytes": meta.len(),
            "modifiedAt": modified_at,
            "preview": preview,
        }));
    }

    files.sort_by(|a, b| {
        b.get("filename")
            .and_then(|v| v.as_str())
            .cmp(&a.get("filename").and_then(|v| v.as_str()))
    });
    Ok(files)
}

/// 读取 daily memory 文件
pub fn read_daily_memory_file(filename: &str) -> Result<Option<String>, String> {
    validate_daily_memory_filename(filename)?;
    let path = memory_root().join(filename);
    if !path.exists() {
        return Ok(None);
    }
    std::fs::read_to_string(&path)
        .map(Some)
        .map_err(|e| format!("Failed to read daily memory file {filename}: {e}"))
}

/// 写入 daily memory 文件
pub fn write_daily_memory_file(filename: &str, content: &str) -> Result<(), String> {
    validate_daily_memory_filename(filename)?;
    let root = memory_root();
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("Failed to create memory directory: {e}"))?;
    let path = root.join(filename);
    cc_switch::write_text_file(&path, content).map_err(|e| e.to_string())
}

/// 删除 daily memory 文件
pub fn delete_daily_memory_file(filename: &str) -> Result<(), String> {
    validate_daily_memory_filename(filename)?;
    let path = memory_root().join(filename);
    if path.exists() {
        std::fs::remove_file(&path)
            .map_err(|e| format!("Failed to delete daily memory file {filename}: {e}"))?;
    }
    Ok(())
}

/// 搜索 daily memory 文件
pub fn search_daily_memory_files(query: &str) -> Result<Vec<serde_json::Value>, String> {
    let root = memory_root();
    if !root.exists() || query.is_empty() {
        return Ok(Vec::new());
    }

    let query_lower = query.to_lowercase();
    let mut results = Vec::new();
    for entry in
        std::fs::read_dir(&root).map_err(|e| format!("Failed to read memory directory: {e}"))?
    {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".md") {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(meta) if meta.is_file() => meta,
            _ => continue,
        };
        let date = name.trim_end_matches(".md").to_string();
        let content = std::fs::read_to_string(entry.path()).unwrap_or_default();
        let content_lower = content.to_lowercase();
        let content_matches: Vec<usize> = content_lower
            .match_indices(&query_lower)
            .map(|(i, _)| i)
            .collect();
        let date_matches = date.to_lowercase().contains(&query_lower);
        if content_matches.is_empty() && !date_matches {
            continue;
        }
        let snippet = if let Some(&first_pos) = content_matches.first() {
            let start = if first_pos > 50 {
                floor_char_boundary(&content, first_pos - 50)
            } else {
                0
            };
            let end = ceil_char_boundary(&content, (first_pos + 70).min(content.len()));
            let mut s = String::new();
            if start > 0 {
                s.push_str("...");
            }
            s.push_str(&content[start..end]);
            if end < content.len() {
                s.push_str("...");
            }
            s
        } else {
            let end = ceil_char_boundary(&content, 120.min(content.len()));
            let mut s = content[..end].to_string();
            if end < content.len() {
                s.push_str("...");
            }
            s
        };
        let modified_at = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        results.push(serde_json::json!({
            "filename": name,
            "date": date,
            "sizeBytes": meta.len(),
            "modifiedAt": modified_at,
            "snippet": snippet,
            "matchCount": content_matches.len(),
        }));
    }

    results.sort_by(|a, b| {
        b.get("filename")
            .and_then(|v| v.as_str())
            .cmp(&a.get("filename").and_then(|v| v.as_str()))
    });
    Ok(results)
}

/// 打开工作区目录 (web-safe stub)
pub fn open_workspace_directory(subdir: &str) -> Result<String, String> {
    let dir = match subdir {
        "memory" => memory_root(),
        _ => workspace_root(),
    };
    if !dir.exists() {
        std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create directory: {e}"))?;
    }
    Ok(dir.to_string_lossy().to_string())
}

/// 打开外部链接 (stub - not applicable for web server)
/// Returns the URL for the client to handle
pub fn open_external(url: &str) -> Result<String, String> {
    let url = if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("https://{url}")
    };
    Ok(url)
}

/// 设置开机自启 (stub - not applicable for web server)
pub fn set_auto_launch(_enabled: bool) -> Result<bool, String> {
    // Web server mode does not support auto launch
    Ok(true)
}

/// 获取开机自启状态 (stub - returns false for web server)
pub fn get_auto_launch_status() -> Result<bool, String> {
    // Web server mode does not support auto launch
    Ok(false)
}

fn unsupported_in_web(command: &str) -> String {
    format!("{command} is not supported in web server mode")
}

fn get_skill_service(ctx: &CoreContext) -> Result<&Arc<SkillService>, String> {
    ctx.skill_service()
        .ok_or_else(|| "SkillService 未初始化".to_string())
}

fn parse_skill_app_type(app: &str) -> Result<AppType, String> {
    match app.to_lowercase().as_str() {
        "claude" => Ok(AppType::Claude),
        "codex" => Ok(AppType::Codex),
        "gemini" => Ok(AppType::Gemini),
        "opencode" => Ok(AppType::OpenCode),
        _ => Err(format!("不支持的 app 类型: {app}")),
    }
}

// ========================
// Skill 相关 API
// ========================

/// 获取所有技能（返回 JSON 值，避免直接依赖内部 Skill 类型）
///
/// v4 移除了 `list_skills`（发现+安装的合并视图），旧 RPC 退化为「可发现的
/// 技能」；前端 v4 已改用 `get_installed_skills` / `discover_available_skills`。
pub async fn get_skills(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let service = ctx
        .skill_service()
        .ok_or_else(|| "SkillService 未初始化".to_string())?;

    let repos = ctx
        .app_state()
        .db
        .get_skill_repos()
        .map_err(|e| e.to_string())?;

    let skills = service
        .discover_available(repos)
        .await
        .map_err(|e| e.to_string())?;

    serde_json::to_value(skills).map_err(|e| e.to_string())
}

/// 获取所有已安装的 Skills
pub fn get_installed_skills(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let skills = SkillService::get_all_installed(&ctx.app_state().db).map_err(|e| e.to_string())?;
    serde_json::to_value(skills).map_err(|e| e.to_string())
}

pub fn get_skill_backups() -> Result<Vec<SkillBackupEntry>, String> {
    SkillService::list_backups().map_err(|e| e.to_string())
}

pub fn delete_skill_backup(backup_id: &str) -> Result<bool, String> {
    SkillService::delete_backup(backup_id).map_err(|e| e.to_string())?;
    Ok(true)
}

/// 安装 Skill（新版统一安装）
pub async fn install_skill_unified(
    ctx: &CoreContext,
    skill: DiscoverableSkill,
    current_app: &str,
) -> Result<serde_json::Value, String> {
    let app_type = parse_skill_app_type(current_app)?;
    let installed = get_skill_service(ctx)?
        .install(&ctx.app_state().db, &skill, &app_type)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(installed).map_err(|e| e.to_string())
}

/// 卸载 Skill（新版统一卸载）
pub fn uninstall_skill_unified(ctx: &CoreContext, id: &str) -> Result<bool, String> {
    SkillService::uninstall(&ctx.app_state().db, id).map_err(|e| e.to_string())?;
    Ok(true)
}

pub fn restore_skill_backup(
    ctx: &CoreContext,
    backup_id: &str,
    current_app: &str,
) -> Result<serde_json::Value, String> {
    let app_type = parse_skill_app_type(current_app)?;
    let installed = SkillService::restore_from_backup(&ctx.app_state().db, backup_id, &app_type)
        .map_err(|e| e.to_string())?;
    serde_json::to_value(installed).map_err(|e| e.to_string())
}

/// 切换 Skill 的应用启用状态
pub fn toggle_skill_app(
    ctx: &CoreContext,
    id: &str,
    app: &str,
    enabled: bool,
) -> Result<bool, String> {
    let app_type = parse_skill_app_type(app)?;
    SkillService::toggle_app(&ctx.app_state().db, id, &app_type, enabled)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// 扫描未管理的 Skills
pub fn scan_unmanaged_skills(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let skills = SkillService::scan_unmanaged(&ctx.app_state().db).map_err(|e| e.to_string())?;
    serde_json::to_value(skills).map_err(|e| e.to_string())
}

/// 从应用目录导入 Skills
pub fn import_skills_from_apps(
    ctx: &CoreContext,
    imports: Vec<ImportSkillSelection>,
) -> Result<serde_json::Value, String> {
    let installed =
        SkillService::import_from_apps(&ctx.app_state().db, imports).map_err(|e| e.to_string())?;
    serde_json::to_value(installed).map_err(|e| e.to_string())
}

/// 发现可安装的 Skills
pub async fn discover_available_skills(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let repos = ctx
        .app_state()
        .db
        .get_skill_repos()
        .map_err(|e| e.to_string())?;
    let skills = get_skill_service(ctx)?
        .discover_available(repos)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(skills).map_err(|e| e.to_string())
}

pub async fn check_skill_updates(ctx: &CoreContext) -> Result<Vec<SkillUpdateInfo>, String> {
    get_skill_service(ctx)?
        .check_updates(&ctx.app_state().db)
        .await
        .map_err(|e| e.to_string())
}

pub async fn update_skill(ctx: &CoreContext, id: &str) -> Result<serde_json::Value, String> {
    let installed = get_skill_service(ctx)?
        .update_skill(&ctx.app_state().db, id)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(installed).map_err(|e| e.to_string())
}

pub async fn migrate_skill_storage(
    ctx: &CoreContext,
    target: SkillStorageLocation,
) -> Result<SkillMigrationResult, String> {
    SkillService::migrate_storage(&ctx.app_state().db, target).map_err(|e| e.to_string())
}

pub async fn search_skills_sh(
    query: &str,
    limit: usize,
    offset: usize,
) -> Result<SkillsShSearchResult, String> {
    SkillService::search_skills_sh(query, limit, offset)
        .await
        .map_err(|e| e.to_string())
}

/// 获取指定应用的技能列表
pub async fn get_skills_for_app(ctx: &CoreContext, app: &str) -> Result<serde_json::Value, String> {
    let _ = parse_skill_app_type(app)?;
    get_skills(ctx).await
}

/// 安装技能（兼容旧 API）
pub async fn install_skill(ctx: &CoreContext, directory: &str) -> Result<bool, String> {
    install_skill_for_app(ctx, "claude", directory).await
}

/// 安装指定应用的技能（兼容旧 API）
pub async fn install_skill_for_app(
    ctx: &CoreContext,
    app: &str,
    directory: &str,
) -> Result<bool, String> {
    let app_type = parse_skill_app_type(app)?;
    let repos = ctx
        .app_state()
        .db
        .get_skill_repos()
        .map_err(|e| e.to_string())?;
    let skills = get_skill_service(ctx)?
        .discover_available(repos)
        .await
        .map_err(|e| e.to_string())?;

    let skill = skills
        .into_iter()
        .find(|skill| {
            let install_name = Path::new(&skill.directory)
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| skill.directory.clone());
            install_name.eq_ignore_ascii_case(directory)
                || skill.directory.eq_ignore_ascii_case(directory)
        })
        .ok_or_else(|| format!("未找到可安装的 Skill: {directory}"))?;

    get_skill_service(ctx)?
        .install(&ctx.app_state().db, &skill, &app_type)
        .await
        .map_err(|e| e.to_string())?;

    Ok(true)
}

/// 卸载技能（兼容旧 API）
pub fn uninstall_skill(ctx: &CoreContext, directory: &str) -> Result<bool, String> {
    uninstall_skill_for_app(ctx, "claude", directory)
}

/// 卸载指定应用的技能（兼容旧 API）
pub fn uninstall_skill_for_app(
    ctx: &CoreContext,
    app: &str,
    directory: &str,
) -> Result<bool, String> {
    let _ = parse_skill_app_type(app)?;
    let skills = SkillService::get_all_installed(&ctx.app_state().db).map_err(|e| e.to_string())?;

    let skill = skills
        .into_iter()
        .find(|skill| skill.directory.eq_ignore_ascii_case(directory))
        .ok_or_else(|| format!("未找到已安装的 Skill: {directory}"))?;

    SkillService::uninstall(&ctx.app_state().db, &skill.id).map_err(|e| e.to_string())?;
    Ok(true)
}

/// 获取技能仓库列表
pub fn get_skill_repos(ctx: &CoreContext) -> Result<Vec<SkillRepo>, String> {
    ctx.app_state()
        .db
        .get_skill_repos()
        .map_err(|e| e.to_string())
}

/// 添加技能仓库
pub fn add_skill_repo(ctx: &CoreContext, repo: SkillRepo) -> Result<bool, String> {
    ctx.app_state()
        .db
        .save_skill_repo(&repo)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// 删除技能仓库
pub fn remove_skill_repo(ctx: &CoreContext, owner: &str, name: &str) -> Result<bool, String> {
    ctx.app_state()
        .db
        .delete_skill_repo(owner, name)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// 从 ZIP 文件安装 Skills
pub fn install_skills_from_zip(
    ctx: &CoreContext,
    file_path: &str,
    current_app: &str,
) -> Result<serde_json::Value, String> {
    let app_type = parse_skill_app_type(current_app)?;
    let installed =
        SkillService::install_from_zip(&ctx.app_state().db, Path::new(file_path), &app_type)
            .map_err(|e| e.to_string())?;
    serde_json::to_value(installed).map_err(|e| e.to_string())
}

/// 获取 Skills 自动导入迁移结果
pub async fn get_skills_migration_result() -> Result<serde_json::Value, String> {
    let result = cc_switch::get_skills_migration_result().await?;
    serde_json::to_value(result).map_err(|e| e.to_string())
}

/// 获取工具版本信息
pub async fn get_tool_versions(
    tools: Option<Vec<String>>,
    wsl_shell_by_tool: Option<HashMap<String, WslShellPreferenceInput>>,
) -> Result<serde_json::Value, String> {
    let versions = cc_switch::get_tool_versions(tools, wsl_shell_by_tool).await?;
    serde_json::to_value(versions).map_err(|e| e.to_string())
}

pub async fn run_tool_lifecycle_action(
    tools: Vec<String>,
    action: String,
    wsl_shell_by_tool: Option<HashMap<String, WslShellPreferenceInput>>,
) -> Result<(), String> {
    cc_switch::run_tool_lifecycle_action(tools, action, wsl_shell_by_tool).await
}

pub async fn probe_tool_installations(
    tools: Vec<String>,
    native_only: Option<bool>,
    install_method: Option<InstallMethod>,
    include_latest: Option<bool>,
) -> Result<serde_json::Value, String> {
    let report =
        cc_switch::probe_tool_installations(tools, native_only, install_method, include_latest)
            .await?;
    serde_json::to_value(report).map_err(|e| e.to_string())
}

/// 获取会话列表
pub async fn list_sessions() -> Result<serde_json::Value, String> {
    let sessions = cc_switch::list_sessions().await?;
    serde_json::to_value(sessions).map_err(|e| e.to_string())
}

/// 读取会话消息
pub async fn get_session_messages(
    provider_id: &str,
    source_path: &str,
) -> Result<serde_json::Value, String> {
    let messages =
        cc_switch::get_session_messages(provider_id.to_string(), source_path.to_string()).await?;
    serde_json::to_value(messages).map_err(|e| e.to_string())
}

/// 启动会话终端（web 不支持）
pub async fn launch_session_terminal(
    _command: &str,
    _cwd: Option<String>,
    _custom_config: Option<String>,
) -> Result<bool, String> {
    Err(unsupported_in_web("launch_session_terminal"))
}

/// 删除会话
pub async fn delete_session(
    provider_id: &str,
    session_id: &str,
    source_path: &str,
) -> Result<bool, String> {
    cc_switch::delete_session(
        provider_id.to_string(),
        session_id.to_string(),
        source_path.to_string(),
    )
    .await
}

pub fn delete_sessions(
    items: Vec<DeleteSessionRequest>,
) -> Result<Vec<DeleteSessionOutcome>, String> {
    Ok(cc_switch::delete_sessions_batch(&items))
}

/// 获取 Claude 插件配置状态
pub async fn get_claude_plugin_status() -> Result<ConfigStatus, String> {
    cc_switch::get_claude_plugin_status().await
}

/// 读取 Claude 插件配置
pub async fn read_claude_plugin_config() -> Result<Option<String>, String> {
    cc_switch::read_claude_plugin_config().await
}

/// Claude 插件是否已应用
pub async fn is_claude_plugin_applied() -> Result<bool, String> {
    cc_switch::is_claude_plugin_applied().await
}

/// 跳过 Claude onboarding
pub async fn apply_claude_onboarding_skip() -> Result<bool, String> {
    cc_switch::apply_claude_onboarding_skip().await
}

/// 清除 Claude onboarding 跳过状态
pub async fn clear_claude_onboarding_skip() -> Result<bool, String> {
    cc_switch::clear_claude_onboarding_skip().await
}

/// 提取通用配置片段
pub fn extract_common_config_snippet(
    ctx: &CoreContext,
    app_type: &str,
    settings_config: Option<&str>,
) -> Result<String, String> {
    let app = AppType::from_str(app_type).map_err(|e| e.to_string())?;

    if let Some(settings_config) = settings_config.filter(|value| !value.trim().is_empty()) {
        let settings: serde_json::Value =
            serde_json::from_str(settings_config).map_err(|e| format!("无效的 JSON 格式: {e}"))?;

        return ProviderService::extract_common_config_snippet_from_settings(app, &settings)
            .map_err(|e| e.to_string());
    }

    ProviderService::extract_common_config_snippet(ctx.app_state(), app).map_err(|e| e.to_string())
}

/// 从 live 配置移除 provider
pub fn remove_provider_from_live_config(
    ctx: &CoreContext,
    app: &str,
    id: &str,
) -> Result<bool, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    ProviderService::remove_from_live_config(ctx.app_state(), app_type, id)
        .map(|_| true)
        .map_err(|e| e.to_string())
}

/// 从各应用导入 MCP（v4：按受管应用批量导入，可选按 id 过滤，与桌面命令一致）
pub fn import_mcp_from_apps(
    ctx: &CoreContext,
    ids: Option<Vec<String>>,
) -> Result<usize, String> {
    let selection = ids.map(|ids| ids.into_iter().collect::<std::collections::HashSet<_>>());
    cc_switch::McpService::import_selected(ctx.app_state(), selection.as_ref())
        .map_err(|e| e.to_string())
}

/// 从 deep link 导入 provider（兼容旧 API）
pub fn import_from_deeplink(
    ctx: &CoreContext,
    request: cc_switch::DeepLinkImportRequest,
) -> Result<String, String> {
    cc_switch::import_provider_from_deeplink(ctx.app_state(), request).map_err(|e| e.to_string())
}

/// 导入 OpenClaw live providers
pub fn import_openclaw_providers_from_live(ctx: &CoreContext) -> Result<usize, String> {
    cc_switch::import_openclaw_providers_from_live(ctx.app_state()).map_err(|e| e.to_string())
}

/// 获取 OpenClaw live provider IDs
pub fn get_openclaw_live_provider_ids() -> Result<Vec<String>, String> {
    cc_switch::get_openclaw_live_provider_ids().map_err(|e| e.to_string())
}

/// 获取单个 OpenClaw live provider
pub fn get_openclaw_live_provider(provider_id: &str) -> Result<Option<serde_json::Value>, String> {
    cc_switch::get_openclaw_live_provider(provider_id.to_string()).map_err(|e| e.to_string())
}

/// 扫描 OpenClaw 配置健康状态
pub fn scan_openclaw_config_health() -> Result<serde_json::Value, String> {
    let warnings = cc_switch::scan_openclaw_config_health().map_err(|e| e.to_string())?;
    serde_json::to_value(warnings).map_err(|e| e.to_string())
}

/// 获取 OpenClaw 默认模型
pub fn get_openclaw_default_model() -> Result<serde_json::Value, String> {
    let model = cc_switch::get_openclaw_default_model().map_err(|e| e.to_string())?;
    serde_json::to_value(model).map_err(|e| e.to_string())
}

/// 设置 OpenClaw 默认模型
pub fn set_openclaw_default_model(
    model: OpenClawDefaultModel,
) -> Result<serde_json::Value, String> {
    let outcome = cc_switch::set_openclaw_default_model(model).map_err(|e| e.to_string())?;
    serde_json::to_value(outcome).map_err(|e| e.to_string())
}

/// 获取 OpenClaw 模型目录
pub fn get_openclaw_model_catalog() -> Result<serde_json::Value, String> {
    let catalog = cc_switch::get_openclaw_model_catalog().map_err(|e| e.to_string())?;
    serde_json::to_value(catalog).map_err(|e| e.to_string())
}

/// 设置 OpenClaw 模型目录
pub fn set_openclaw_model_catalog(
    catalog: HashMap<String, OpenClawModelCatalogEntry>,
) -> Result<serde_json::Value, String> {
    let outcome = cc_switch::set_openclaw_model_catalog(catalog).map_err(|e| e.to_string())?;
    serde_json::to_value(outcome).map_err(|e| e.to_string())
}

/// 获取 OpenClaw agents defaults
pub fn get_openclaw_agents_defaults() -> Result<serde_json::Value, String> {
    let defaults = cc_switch::get_openclaw_agents_defaults().map_err(|e| e.to_string())?;
    serde_json::to_value(defaults).map_err(|e| e.to_string())
}

/// 设置 OpenClaw agents defaults
pub fn set_openclaw_agents_defaults(
    defaults: OpenClawAgentsDefaults,
) -> Result<serde_json::Value, String> {
    let outcome = cc_switch::set_openclaw_agents_defaults(defaults).map_err(|e| e.to_string())?;
    serde_json::to_value(outcome).map_err(|e| e.to_string())
}

/// 获取 OpenClaw env 配置
pub fn get_openclaw_env() -> Result<serde_json::Value, String> {
    let env = cc_switch::get_openclaw_env().map_err(|e| e.to_string())?;
    serde_json::to_value(env).map_err(|e| e.to_string())
}

/// 设置 OpenClaw env 配置
pub fn set_openclaw_env(env: OpenClawEnvConfig) -> Result<serde_json::Value, String> {
    let outcome = cc_switch::set_openclaw_env(env).map_err(|e| e.to_string())?;
    serde_json::to_value(outcome).map_err(|e| e.to_string())
}

/// 获取 OpenClaw tools 配置
pub fn get_openclaw_tools() -> Result<serde_json::Value, String> {
    let tools = cc_switch::get_openclaw_tools().map_err(|e| e.to_string())?;
    serde_json::to_value(tools).map_err(|e| e.to_string())
}

/// 设置 OpenClaw tools 配置
pub fn set_openclaw_tools(tools: OpenClawToolsConfig) -> Result<serde_json::Value, String> {
    let outcome = cc_switch::set_openclaw_tools(tools).map_err(|e| e.to_string())?;
    serde_json::to_value(outcome).map_err(|e| e.to_string())
}

/// 获取全局代理 URL
pub fn get_global_proxy_url(ctx: &CoreContext) -> Result<Option<String>, String> {
    ctx.app_state()
        .db
        .get_global_proxy_url()
        .map_err(|e| e.to_string())
}

/// 设置全局代理 URL
pub fn set_global_proxy_url(ctx: &CoreContext, url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    let url_opt = (!trimmed.is_empty()).then_some(trimmed);
    cc_switch::validate_global_proxy(url_opt).map_err(|e| e.to_string())?;
    ctx.app_state()
        .db
        .set_global_proxy_url(url_opt)
        .map_err(|e| e.to_string())?;
    cc_switch::apply_global_proxy(url_opt).map_err(|e| e.to_string())
}

/// 测试全局代理 URL
pub async fn test_proxy_url(url: &str) -> Result<serde_json::Value, String> {
    let result = cc_switch::test_proxy_url(url.to_string()).await?;
    serde_json::to_value(result).map_err(|e| e.to_string())
}

/// 获取当前上游代理状态
pub fn get_upstream_proxy_status() -> Result<serde_json::Value, String> {
    let status = cc_switch::get_upstream_proxy_status();
    serde_json::to_value(status).map_err(|e| e.to_string())
}

/// 扫描本地代理
pub async fn scan_local_proxies() -> Result<serde_json::Value, String> {
    let proxies = cc_switch::scan_local_proxies().await;
    serde_json::to_value(proxies).map_err(|e| e.to_string())
}

/// 设置窗口主题（web no-op）
pub fn set_window_theme(_theme: &str) -> Result<(), String> {
    Ok(())
}

/// 读取 OMO 本地文件
pub async fn read_omo_local_file() -> Result<serde_json::Value, String> {
    let data = cc_switch::read_omo_local_file().await?;
    serde_json::to_value(data).map_err(|e| e.to_string())
}

/// 获取当前 OMO provider ID
pub fn get_current_omo_provider_id(ctx: &CoreContext) -> Result<String, String> {
    let provider = ctx
        .app_state()
        .db
        .get_current_omo_provider(&AppType::OpenCode, "omo")
        .map_err(|e| e.to_string())?;
    Ok(provider.map(|value| value.id).unwrap_or_default())
}

/// 禁用当前 OMO
pub fn disable_current_omo(ctx: &CoreContext) -> Result<(), String> {
    let providers = ctx
        .app_state()
        .db
        .get_all_providers(&AppType::OpenCode)
        .map_err(|e| e.to_string())?;
    for (id, provider) in &providers {
        if provider.category.as_deref() == Some("omo") {
            ctx.app_state()
                .db
                .clear_omo_provider_current(&AppType::OpenCode, id, "omo")
                .map_err(|e| e.to_string())?;
        }
    }
    cc_switch::OmoService::delete_config_file(&cc_switch::OMO_STANDARD).map_err(|e| e.to_string())
}

/// 读取 OMO Slim 本地文件
pub async fn read_omo_slim_local_file() -> Result<serde_json::Value, String> {
    let data = cc_switch::read_omo_slim_local_file().await?;
    serde_json::to_value(data).map_err(|e| e.to_string())
}

/// 获取当前 OMO Slim provider ID
pub fn get_current_omo_slim_provider_id(ctx: &CoreContext) -> Result<String, String> {
    let provider = ctx
        .app_state()
        .db
        .get_current_omo_provider(&AppType::OpenCode, "omo-slim")
        .map_err(|e| e.to_string())?;
    Ok(provider.map(|value| value.id).unwrap_or_default())
}

/// 禁用当前 OMO Slim
pub fn disable_current_omo_slim(ctx: &CoreContext) -> Result<(), String> {
    let providers = ctx
        .app_state()
        .db
        .get_all_providers(&AppType::OpenCode)
        .map_err(|e| e.to_string())?;
    for (id, provider) in &providers {
        if provider.category.as_deref() == Some("omo-slim") {
            ctx.app_state()
                .db
                .clear_omo_provider_current(&AppType::OpenCode, id, "omo-slim")
                .map_err(|e| e.to_string())?;
        }
    }
    cc_switch::OmoService::delete_config_file(&cc_switch::OMO_SLIM).map_err(|e| e.to_string())
}

/// 导入 OpenCode live providers
pub fn import_opencode_providers_from_live(ctx: &CoreContext) -> Result<usize, String> {
    cc_switch::import_opencode_providers_from_live(ctx.app_state()).map_err(|e| e.to_string())
}

/// 获取 OpenCode live provider IDs
pub fn get_opencode_live_provider_ids() -> Result<Vec<String>, String> {
    cc_switch::get_opencode_live_provider_ids().map_err(|e| e.to_string())
}

/// 打开 provider terminal（web 不支持）
pub async fn open_provider_terminal(
    _ctx: &CoreContext,
    _app: &str,
    _provider_id: &str,
) -> Result<bool, String> {
    Err(unsupported_in_web("open_provider_terminal"))
}

// ========================
// MCP 相关 API
// ========================

/// MCP 状态信息
pub use cc_switch::McpStatus;

/// 获取 Claude MCP 状态
pub fn get_claude_mcp_status() -> Result<McpStatus, String> {
    cc_switch::get_claude_mcp_status_raw().map_err(|e| e.to_string())
}

/// 读取 Claude MCP 配置文件内容
pub fn read_claude_mcp_config() -> Result<Option<String>, String> {
    cc_switch::read_claude_mcp_config_raw().map_err(|e| e.to_string())
}

/// 在 Claude MCP 配置中添加或更新服务器
pub fn upsert_claude_mcp_server(id: &str, spec: serde_json::Value) -> Result<bool, String> {
    cc_switch::upsert_claude_mcp_server_raw(id, spec).map_err(|e| e.to_string())
}

/// 在 Claude MCP 配置中删除服务器
pub fn delete_claude_mcp_server(id: &str) -> Result<bool, String> {
    cc_switch::delete_claude_mcp_server_raw(id).map_err(|e| e.to_string())
}

/// 校验命令是否在 PATH 中可用
pub fn validate_mcp_command(cmd: &str) -> Result<bool, String> {
    cc_switch::validate_mcp_command_raw(cmd).map_err(|e| e.to_string())
}

/// MCP 配置响应（用于兼容旧 API）
#[derive(serde::Serialize)]
pub struct McpConfigResponse {
    pub config_path: String,
    pub servers: std::collections::HashMap<String, serde_json::Value>,
}

/// 获取 MCP 配置（来自 ~/.cc-switch/config.json）
///
/// v4 是统一 MCP 存储（按应用的启用位），这里从统一列表过滤出该应用启用的
/// server spec，保持旧 RPC 的响应形态。
#[allow(deprecated)]
pub fn get_mcp_config(ctx: &CoreContext, app: &str) -> Result<McpConfigResponse, String> {
    let config_path = cc_switch::get_app_config_path()
        .to_string_lossy()
        .to_string();
    let app_ty = AppType::from_str(app).map_err(|e| e.to_string())?;
    let servers = cc_switch::McpService::get_all_servers(ctx.app_state())
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(_, server)| server.apps.is_enabled_for(&app_ty))
        .map(|(id, server)| (id, server.server))
        .collect();
    Ok(McpConfigResponse {
        config_path,
        servers,
    })
}

/// 在 config.json 中新增或更新一个 MCP 服务器定义（兼容旧 API）
pub fn upsert_mcp_server_in_config(
    ctx: &CoreContext,
    app: &str,
    id: &str,
    spec: serde_json::Value,
    sync_other_side: Option<bool>,
) -> Result<bool, String> {
    use cc_switch::McpApps;

    let app_ty = AppType::from_str(app).map_err(|e| e.to_string())?;

    // 读取现有的服务器（如果存在）
    let existing_server = {
        let servers = ctx
            .app_state()
            .db
            .get_all_mcp_servers()
            .map_err(|e| e.to_string())?;
        servers.get(id).cloned()
    };

    // 构建新的统一服务器结构
    let mut new_server = if let Some(mut existing) = existing_server {
        // 更新现有服务器
        existing.server = spec.clone();
        existing.apps.set_enabled_for(&app_ty, true);
        existing
    } else {
        // 创建新服务器
        let mut apps = McpApps::default();
        apps.set_enabled_for(&app_ty, true);

        // 尝试从 spec 中提取 name，否则使用 id
        let name = spec
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(id)
            .to_string();

        McpServer {
            id: id.to_string(),
            name,
            server: spec,
            apps,
            description: None,
            homepage: None,
            docs: None,
            tags: Vec::new(),
        }
    };

    // 如果 sync_other_side 为 true，也启用其他应用
    if sync_other_side.unwrap_or(false) {
        new_server.apps.claude = true;
        new_server.apps.codex = true;
        new_server.apps.gemini = true;
    }

    cc_switch::McpService::upsert_server(ctx.app_state(), new_server)
        .map(|_| true)
        .map_err(|e| e.to_string())
}

/// 在 config.json 中删除一个 MCP 服务器定义
pub fn delete_mcp_server_in_config(ctx: &CoreContext, id: &str) -> Result<bool, String> {
    cc_switch::McpService::delete_server(ctx.app_state(), id).map_err(|e| e.to_string())
}

/// 设置启用状态并同步到客户端配置
///
/// v4 用统一的 `toggle_app`（改启用位 + 写 live 配置）承担旧 `set_enabled` 的语义。
/// 与桌面命令一致走 `toggle_app_locked`：先拿这个应用的切换锁再读改写 live 配置
/// （`McpService::toggle_app` 的契约要求调用方持锁）。
pub async fn set_mcp_enabled(
    ctx: &CoreContext,
    app: &str,
    id: &str,
    enabled: bool,
) -> Result<bool, String> {
    let app_ty = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::McpService::toggle_app_locked(ctx.app_state(), id, app_ty, enabled)
        .await
        .map(|_| true)
        .map_err(|e| e.to_string())
}

/// 获取所有 MCP 服务器（统一结构）
pub fn get_mcp_servers(ctx: &CoreContext) -> Result<IndexMap<String, McpServer>, String> {
    cc_switch::McpService::get_all_servers(ctx.app_state()).map_err(|e| e.to_string())
}

/// 添加或更新 MCP 服务器（统一结构）
pub fn upsert_mcp_server(ctx: &CoreContext, server: McpServer) -> Result<(), String> {
    cc_switch::McpService::upsert_server(ctx.app_state(), server).map_err(|e| e.to_string())
}

/// 删除 MCP 服务器
pub fn delete_mcp_server(ctx: &CoreContext, id: &str) -> Result<bool, String> {
    cc_switch::McpService::delete_server(ctx.app_state(), id).map_err(|e| e.to_string())
}

/// 切换 MCP 服务器在指定应用的启用状态
///
/// 与桌面命令一致走 `toggle_app_locked`：先拿这个应用的切换锁再读改写 live 配置
/// （`McpService::toggle_app` 的契约要求调用方持锁）。
pub async fn toggle_mcp_app(
    ctx: &CoreContext,
    server_id: &str,
    app: &str,
    enabled: bool,
) -> Result<(), String> {
    let app_ty = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::McpService::toggle_app_locked(ctx.app_state(), server_id, app_ty, enabled)
        .await
        .map_err(|e| e.to_string())
}

// ========================
// Prompt 相关 API
// ========================

/// 导出 Prompt 类型
pub use cc_switch::Prompt;

/// 获取所有提示词
pub fn get_prompts(
    ctx: &CoreContext,
    app: &str,
) -> Result<IndexMap<String, cc_switch::Prompt>, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::PromptService::get_prompts(ctx.app_state(), app_type).map_err(|e| e.to_string())
}

/// 添加或更新提示词
pub fn upsert_prompt(
    ctx: &CoreContext,
    app: &str,
    id: &str,
    prompt: cc_switch::Prompt,
) -> Result<(), String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::PromptService::upsert_prompt(ctx.app_state(), app_type, id, prompt)
        .map_err(|e| e.to_string())
}

/// 删除提示词
pub fn delete_prompt(ctx: &CoreContext, app: &str, id: &str) -> Result<(), String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::PromptService::delete_prompt(ctx.app_state(), app_type, id)
        .map_err(|e| e.to_string())
}

/// 启用提示词
pub fn enable_prompt(ctx: &CoreContext, app: &str, id: &str) -> Result<(), String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::PromptService::enable_prompt(ctx.app_state(), app_type, id)
        .map_err(|e| e.to_string())
}

/// 从文件导入提示词
pub fn import_prompt_from_file(ctx: &CoreContext, app: &str) -> Result<String, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::PromptService::import_from_file(ctx.app_state(), app_type).map_err(|e| e.to_string())
}

/// 获取当前提示词文件内容
pub fn get_current_prompt_file_content(app: &str) -> Result<Option<String>, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    cc_switch::PromptService::get_current_file_content(app_type).map_err(|e| e.to_string())
}

// ========================
// Environment 相关 API
// ========================

/// 导出环境变量相关类型
pub use cc_switch::{BackupInfo, EnvConflict};

/// 检查环境变量冲突
pub fn check_env_conflicts(app: &str) -> Result<Vec<cc_switch::EnvConflict>, String> {
    cc_switch::check_env_conflicts(app)
}

/// 删除环境变量（带备份）
pub fn delete_env_vars(
    conflicts: Vec<cc_switch::EnvConflict>,
) -> Result<cc_switch::BackupInfo, String> {
    cc_switch::delete_env_vars(conflicts)
}

/// 从备份恢复环境变量
pub fn restore_env_backup(backup_path: &str) -> Result<(), String> {
    cc_switch::restore_from_backup(backup_path.to_string())
}

// ========================
// Config Snippet 相关 API
// ========================

/// 获取 Claude 通用配置片段（已废弃，使用 get_common_config_snippet）
pub fn get_claude_common_config_snippet(ctx: &CoreContext) -> Result<Option<String>, String> {
    ctx.app_state()
        .db
        .get_config_snippet(&AppType::Claude)
        .map_err(|e| e.to_string())
}

/// 设置 Claude 通用配置片段（已废弃，使用 set_common_config_snippet）
pub fn set_claude_common_config_snippet(ctx: &CoreContext, snippet: &str) -> Result<(), String> {
    // 验证是否为有效的 JSON（如果不为空）
    if !snippet.trim().is_empty() {
        serde_json::from_str::<serde_json::Value>(snippet)
            .map_err(|e| format!("无效的 JSON 格式: {e}"))?;
    }

    let value = if snippet.trim().is_empty() {
        None
    } else {
        Some(snippet.to_string())
    };

    ctx.app_state()
        .db
        .set_config_snippet(&AppType::Claude, value)
        .map_err(|e| e.to_string())
}

/// 获取通用配置片段（统一接口）
pub fn get_common_config_snippet(
    ctx: &CoreContext,
    app_type: &str,
) -> Result<Option<String>, String> {
    let app_ty = AppType::from_str(app_type).map_err(|e| e.to_string())?;
    ctx.app_state()
        .db
        .get_config_snippet(&app_ty)
        .map_err(|e| e.to_string())
}

/// 设置通用配置片段（统一接口）
pub fn set_common_config_snippet(
    ctx: &CoreContext,
    app_type: &str,
    snippet: &str,
) -> Result<(), String> {
    // 验证格式（根据应用类型）
    if !snippet.trim().is_empty() {
        match app_type {
            "claude" | "gemini" => {
                // 验证 JSON 格式
                serde_json::from_str::<serde_json::Value>(snippet)
                    .map_err(|e| format!("无效的 JSON 格式: {e}"))?;
            }
            "codex" => {
                // TOML 格式暂不验证
            }
            _ => {}
        }
    }

    let value = if snippet.trim().is_empty() {
        None
    } else {
        Some(snippet.to_string())
    };

    let app_ty = AppType::from_str(app_type).map_err(|e| e.to_string())?;
    ctx.app_state()
        .db
        .set_config_snippet(&app_ty, value)
        .map_err(|e| e.to_string())
}

// ========================
// DeepLink 相关 API
// ========================

/// 导出 DeepLinkImportRequest 类型
pub use cc_switch::DeepLinkImportRequest;

/// 解析深链接 URL
pub fn parse_deeplink(url: &str) -> Result<cc_switch::DeepLinkImportRequest, String> {
    cc_switch::parse_deeplink_url(url).map_err(|e| e.to_string())
}

/// 隐私过滤器配置（别名导出，供 dispatch 按 Core 前缀引用）
pub use cc_switch::PrivacyFilterConfig as CorePrivacyFilterConfig;

/// 合并深链接配置（从 Base64/URL 解析并填充完整配置）
pub fn merge_deeplink_config(
    request: cc_switch::DeepLinkImportRequest,
) -> Result<cc_switch::DeepLinkImportRequest, String> {
    cc_switch::parse_and_merge_config(&request).map_err(|e| e.to_string())
}

/// 统一导入深链接资源
pub fn import_from_deeplink_unified(
    ctx: &CoreContext,
    request: cc_switch::DeepLinkImportRequest,
) -> Result<serde_json::Value, String> {
    match request.resource.as_str() {
        "provider" => {
            let provider_id = cc_switch::import_provider_from_deeplink(ctx.app_state(), request)
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "type": "provider",
                "id": provider_id
            }))
        }
        "prompt" => {
            let prompt_id = cc_switch::import_prompt_from_deeplink(ctx.app_state(), request)
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "type": "prompt",
                "id": prompt_id
            }))
        }
        "mcp" => {
            let result = cc_switch::import_mcp_from_deeplink(ctx.app_state(), request)
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "type": "mcp",
                "importedCount": result.imported_count,
                "importedIds": result.imported_ids,
                "failed": result.failed
            }))
        }
        "skill" => {
            let skill_key = cc_switch::import_skill_from_deeplink(ctx.app_state(), request)
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "type": "skill",
                "key": skill_key
            }))
        }
        _ => Err(format!("Unsupported resource type: {}", request.resource)),
    }
}

// ========================
// v4.0.56 合并后的 Web RPC 补齐（审计 A 类）
//
// 桌面命令层（src-tauri/src/commands）与 Web 门面共用 service 层；桌面专属的
// tauri State / AppHandle / Channel 触点在门面里以 CoreContext / 事件发布替代。
// ========================

/// 单个会话的用量汇总（会话阅读页头部）
pub fn get_session_usage_summary(
    ctx: &CoreContext,
    app_type: &str,
    session_id: &str,
) -> Result<UsageSummary, String> {
    ctx.app_state()
        .db
        .get_session_usage_summary(app_type, session_id)
        .map_err(|e| e.to_string())
}

/// 最早有用量记录的日期（本地 `YYYY-MM-DD`），没有记录时为 null
pub fn get_usage_first_date(
    ctx: &CoreContext,
    app_type: Option<&str>,
    provider_name: Option<&str>,
    model: Option<&str>,
) -> Result<Option<String>, String> {
    ctx.app_state()
        .db
        .get_first_usage_date(app_type, provider_name, model)
        .map_err(|e| e.to_string())
}

/// 拉取 models.dev 数据（服务端 HTTP 抓取，返回 JSON 文本，前端自行解析）
pub async fn fetch_models_dev() -> Result<String, String> {
    cc_switch::fetch_models_dev().await
}

/// 取 USD 对各显示币种的汇率；失败时前端保留上次缓存
pub async fn fetch_exchange_rates() -> Result<serde_json::Value, String> {
    let rates = cc_switch::fetch_exchange_rates()
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(rates).map_err(|e| e.to_string())
}

/// 会话日志扫描最近一次完成的时间（毫秒时间戳），本次启动后还没扫过时为 null
pub fn get_session_usage_last_sync() -> Option<i64> {
    cc_switch::get_session_usage_last_sync()
}

/// 绑了账号的 Claude 官方卡的额度：按那个账号自己的登录查，带上它的套餐
pub async fn get_claude_account_quota(
    ctx: &CoreContext,
    account_id: &str,
) -> Result<serde_json::Value, String> {
    let account_id = account_id.trim().to_string();
    let result = cc_switch::query_claude_account_quota(
        cc_switch::get_app_config_dir(),
        account_id.clone(),
    )
    .await;
    if let Ok(quota) = &result {
        // 与桌面一致：结果按账号写进用量缓存（卡片和托盘语义上的同一份）
        ctx.app_state()
            .usage_cache
            .put_claude_account(account_id, quota.quota.clone());
    }
    serde_json::to_value(result?).map_err(|e| e.to_string())
}

/// Claude Code 默认登录的套餐（没绑账号的官方卡显示）；没登录或凭据里没写时为 null
pub async fn get_claude_default_plan() -> Result<serde_json::Value, String> {
    let plan = cc_switch::get_claude_default_plan().await?;
    serde_json::to_value(plan).map_err(|e| e.to_string())
}

/// 切卡时切换 Claude Code 登录的状态（blocked 原因 + 当前登录的账号 key）
pub async fn get_claude_login_switch() -> Result<serde_json::Value, String> {
    let status = cc_switch::get_claude_login_switch().await?;
    serde_json::to_value(status).map_err(|e| e.to_string())
}

/// 浏览器回不到本机时，把落地页地址或登录页上的代码交给正在等待的 `claude auth login`
pub async fn claude_account_submit_paste(
    ctx: &CoreContext,
    flow_id: &str,
    pasted: &str,
) -> Result<(), String> {
    ctx.claude_account_manager()
        .submit_paste(flow_id, pasted)
        .await
        .map_err(|e| e.to_string())
}

/// 在消息正文里搜索，按会话聚合；`provider_ids` 为空时不按应用过滤
pub async fn search_session_content(
    query: &str,
    provider_ids: Option<Vec<String>>,
    limit: Option<usize>,
    request_id: Option<String>,
) -> Result<serde_json::Value, String> {
    cc_switch::search_session_content_json(
        query.to_string(),
        provider_ids,
        limit,
        request_id,
    )
    .await
}

/// 取消一次进行中的正文搜索（前端 abort 时调用）
pub fn cancel_session_content_search(request_id: &str) {
    cc_switch::cancel_session_content_search_json(request_id);
}

/// 在后台把会话正文索引同步到当前会话列表；进度经 Web 事件发布器以
/// `session-index-status` 推送（桌面走 AppHandle.emit）。已在同步时只排一次重跑。
pub fn sync_session_index() -> Result<serde_json::Value, String> {
    cc_switch::sync_session_index_with_callback(|status| {
        publish_web_event("session-index-status", status);
    })
}

/// 删除会话正文索引文件（关闭「搜索消息正文」时调用）
pub async fn clear_session_index() -> Result<bool, String> {
    cc_switch::clear_session_index_json().await
}

/// 按 ContentRef 取工具输出 / 参数 / 思考 / diff 全文，按字符分页（默认且最多 512K 字符一页）
pub async fn get_session_block_content(
    provider_id: &str,
    source_path: &str,
    content_ref: serde_json::Value,
    offset: Option<u32>,
    limit: Option<u32>,
) -> Result<serde_json::Value, String> {
    cc_switch::get_session_block_content_value(
        provider_id.to_string(),
        source_path.to_string(),
        content_ref,
        offset,
        limit,
    )
    .await
}

/// 读取会话图片。桌面返回原始字节（tauri Response）；Web RPC 没有 IPC 字节通道，
/// 返回 base64 编码的字符串，前端按 `ImageRef.mediaType` 解码成 Blob。
pub async fn get_session_image(
    provider_id: &str,
    source_path: &str,
    image: serde_json::Value,
) -> Result<String, String> {
    cc_switch::get_session_image_base64(provider_id.to_string(), source_path.to_string(), image)
        .await
}

/// 分块流式读取会话（同步降级）：Web RPC 没有 tauri `Channel`，无法逐包推送，
/// 这里一次性返回与桌面分块形状相同的 `TranscriptChunk` 序列（Header → Messages → Done）。
/// 前端若只认 Channel 包则忽略返回值并回退 get_session_messages，行为不劣化。
pub async fn stream_session_messages(
    provider_id: &str,
    source_path: &str,
) -> Result<serde_json::Value, String> {
    cc_switch::get_session_transcript_chunks(provider_id.to_string(), source_path.to_string())
        .await
}

/// 库里读不出来的 MCP 服务器（只给界面展示、删除）
pub fn get_unreadable_mcp_servers(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let servers = cc_switch::McpService::list_unreadable(ctx.app_state()).map_err(|e| e.to_string())?;
    serde_json::to_value(servers).map_err(|e| e.to_string())
}

/// 发现未纳管的用户级 MCP（不导入、不写 live 配置）
pub fn scan_unmanaged_mcp_servers(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let result = cc_switch::McpService::scan_unmanaged(ctx.app_state()).map_err(|e| e.to_string())?;
    serde_json::to_value(result).map_err(|e| e.to_string())
}

/// 按数据库里的开关把 MCP 重新写进各应用的 live 配置，逐应用返回结果。
/// `apps` 缺省或为空时同步全部受管应用；每个应用先拿它的切换锁，与切换供应商互斥。
pub async fn resync_mcp_to_apps(
    ctx: &CoreContext,
    apps: Option<Vec<String>>,
) -> Result<serde_json::Value, String> {
    let targets = cc_switch::McpService::resync_targets(apps.as_deref())
        .map_err(|e| e.to_string())?;
    let mut outcomes = Vec::with_capacity(targets.len());
    for app in targets {
        let _guard = ctx
            .app_state()
            .proxy_service
            .lock_switch_for_app(app.as_str())
            .await;
        outcomes.push(cc_switch::McpService::resync_app(ctx.app_state(), &app));
    }
    serde_json::to_value(outcomes).map_err(|e| e.to_string())
}

/// 启动一批有界的 MCP 连通性检查（Web 降级）：桌面把每个结果经 tauri `Channel`
/// 推回页面；Web RPC 没有 Channel，改为逐条经 Web 事件发布器以
/// `mcp-connectivity-result` 事件推送，命令返回批次 ID（与桌面一致）。
pub fn start_mcp_connectivity_checks(
    ctx: &CoreContext,
    server_ids: Vec<String>,
) -> Result<String, String> {
    let servers = cc_switch::McpService::get_all_servers(ctx.app_state())
        .map_err(|e| e.to_string())?;
    // 用页面的启用选择：应用开关是乐观更新的，数据库的启用位可能滞后于 UI
    let selected = servers
        .into_iter()
        .filter(|(id, _)| server_ids.contains(id))
        .map(|(_, server)| server)
        .collect();
    Ok(cc_switch::start_checks(selected, |result| {
        match serde_json::to_value(result) {
            Ok(value) => {
                publish_web_event("mcp-connectivity-result", value);
                true
            }
            Err(error) => {
                log::warn!("[McpConnectivity] 序列化连通性结果失败: {error}");
                false
            }
        }
    }))
}

/// 取消一批 MCP 连通性检查
pub fn cancel_mcp_connectivity_checks(batch_id: &str) {
    cc_switch::cancel_checks(batch_id);
}

/// 立即重新同步：按数据库里的开关把 Skill 重新投影到各应用目录，逐应用返回结果
pub fn resync_skills_to_apps(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let outcomes = cc_switch::SkillService::resync_all_apps(&ctx.app_state().db);
    serde_json::to_value(outcomes).map_err(|e| e.to_string())
}

/// 刷新本机技能的元数据快照（技能页打开时后台执行）
pub fn refresh_local_skill_metadata(ctx: &CoreContext) -> Result<usize, String> {
    cc_switch::SkillService::refresh_local_skill_metadata(&ctx.app_state().db)
        .map_err(|e| e.to_string())
}

/// 设置了访问令牌的技能仓库主机（不含令牌本身）
pub fn get_skill_repo_tokens(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let list = get_skill_service(ctx)?.repo_token_list().map_err(|e| e.to_string())?;
    serde_json::to_value(list).map_err(|e| e.to_string())
}

/// 保存（覆盖）一台主机的技能仓库访问令牌，返回规范化后的主机名。
/// 读写钥匙串会起子进程，放到阻塞线程里做（与桌面命令一致）。
pub async fn set_skill_repo_token(ctx: &CoreContext, host: &str, token: &str) -> Result<String, String> {
    let service = Arc::clone(get_skill_service(ctx)?);
    let host = host.to_string();
    let token = token.to_string();
    tokio::task::spawn_blocking(move || service.set_repo_token(&host, &token))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// 删除一台主机的技能仓库访问令牌，返回规范化后的主机名
pub async fn delete_skill_repo_token(ctx: &CoreContext, host: &str) -> Result<String, String> {
    let service = Arc::clone(get_skill_service(ctx)?);
    let host = host.to_string();
    tokio::task::spawn_blocking(move || service.delete_repo_token(&host))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// CC Switch 目录下放 Skill 主副本的位置（改过配置目录就是改后的）
pub async fn get_cc_switch_skills_dir() -> Result<String, String> {
    cc_switch::get_cc_switch_skills_dir().await
}

/// Codex 会话压缩开关当前是否开启
pub async fn get_codex_session_compression() -> Result<bool, String> {
    cc_switch::get_codex_session_compression()
        .await
        .map_err(|e| e.to_string())
}

/// 开关 Codex 会话压缩，返回写入后的状态
pub async fn set_codex_session_compression(ctx: &CoreContext, enabled: bool) -> Result<bool, String> {
    cc_switch::set_codex_session_compression(ctx.app_state().db.clone(), enabled).await
}

/// Codex 会话目录（sessions + archived_sessions）当前占用的字节数
pub async fn get_codex_sessions_disk_usage() -> Result<u64, String> {
    cc_switch::get_codex_sessions_disk_usage().await
}

/// 读取隐私过滤器配置
pub fn get_privacy_filter_config(ctx: &CoreContext) -> Result<serde_json::Value, String> {
    let config = ctx
        .app_state()
        .db
        .get_privacy_filter_config()
        .map_err(|e| e.to_string())?;
    serde_json::to_value(config).map_err(|e| e.to_string())
}

/// 更新隐私过滤器配置；开关打开时在后台预热规则编译（与桌面命令一致）
pub fn set_privacy_filter_config(
    ctx: &CoreContext,
    config: cc_switch::PrivacyFilterConfig,
) -> Result<bool, String> {
    ctx.app_state()
        .db
        .set_privacy_filter_config(&config)
        .map_err(|e| e.to_string())?;
    if config.enabled {
        std::thread::spawn(cc_switch::warm_up_privacy_filter);
    }
    Ok(true)
}

/// 在本机遗忘 WebDAV 同步设置（远端快照不动）。与桌面命令一致持有同步锁。
pub async fn webdav_sync_clear_settings() -> Result<serde_json::Value, String> {
    cc_switch::webdav_run_with_sync_lock(async {
        cc_switch::set_webdav_sync_settings(None)
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "success": true }))
}

/// 在本机遗忘 S3 同步设置（远端快照不动）。与桌面命令一致持有同步锁。
pub async fn s3_sync_clear_settings() -> Result<serde_json::Value, String> {
    cc_switch::s3_run_with_sync_lock(async {
        cc_switch::set_s3_sync_settings(None)
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "success": true }))
}

/// 库里读不出来的供应商（只给界面展示、删除）
pub fn get_unreadable_providers(
    ctx: &CoreContext,
    app: &str,
) -> Result<serde_json::Value, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    let entries = cc_switch::ProviderService::list_unreadable(ctx.app_state(), app_type)
        .map_err(|e| e.to_string())?;
    serde_json::to_value(entries).map_err(|e| e.to_string())
}

/// 供应商编辑器底部 JSON 的显示内容（get_provider_editor_view）：切到这个供应商之后
/// 配置文件会是什么样。`settings_config` 是供应商的行（新增时传空对象）；编辑已有供应商时
/// 传 `provider_id` 让后端按库里那一行认官方卡，`meta` 保留 Codex Copilot 等的认证身份。
/// 纯投影计算（读库 + 按 settings_config 拼装），无本机探测，Web 可用。
pub fn get_provider_editor_view(
    ctx: &CoreContext,
    app: &str,
    settings_config: &serde_json::Value,
    category: Option<&str>,
    provider_id: Option<&str>,
    meta: Option<&cc_switch::ProviderMeta>,
) -> Result<serde_json::Value, String> {
    let app_type = AppType::from_str(app).map_err(|e| e.to_string())?;
    let state = ctx.app_state();
    let category = cc_switch::ProviderService::editor_category(
        state,
        &app_type,
        provider_id,
        category.map(str::to_string),
    )
    .map_err(|e| e.to_string())?;
    let view = cc_switch::ProviderService::editor_view_with_meta(
        state,
        app_type,
        settings_config,
        category.as_deref(),
        provider_id,
        meta,
    )
    .map_err(|e| e.to_string())?;
    serde_json::to_value(view).map_err(|e| e.to_string())
}

/// OpenCode 顶层 `model`（`<provider>/<model>`）
pub fn get_opencode_default_model() -> Result<Option<String>, String> {
    cc_switch::get_opencode_default_model().map_err(|e| e.to_string())
}

/// 设置 OpenCode 顶层 `model`（`<provider>/<model>`）
pub fn set_opencode_default_model(model: &str) -> Result<(), String> {
    cc_switch::set_opencode_default_model(model.to_string()).map_err(|e| e.to_string())
}

/// 官方 Copilot CLI 卡片没绑账号时，用量查询跟着 Copilot CLI 当前登录的账号走。
/// Copilot CLI 没登录时返回 null。
pub async fn copilot_cli_signed_in_account(
    ctx: &CoreContext,
) -> Result<serde_json::Value, String> {
    let auth_manager = ctx.copilot_auth_manager.read().await;
    let account = cc_switch::copilot_cli_signed_in_account_with(&auth_manager).await?;
    serde_json::to_value(account).map_err(|e| e.to_string())
}

/// 检查出站链路（不动配置、不改变当前路由）
pub async fn diagnose_ip(url: &str) -> Result<serde_json::Value, String> {
    let report = cc_switch::diagnose_ip(url.to_string()).await?;
    serde_json::to_value(report).map_err(|e| e.to_string())
}

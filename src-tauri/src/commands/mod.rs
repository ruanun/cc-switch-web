#[cfg(feature = "desktop")]
mod agy_account;
mod auth;
mod balance;
mod claude_account;
mod codebuddy_account;
mod codex_oauth;
mod coding_plan;
mod config;
mod copilot;
#[cfg(feature = "desktop")]
mod copilot_vscode;

// Web（crates/core）复用的可见性再导出：仅 pub 化已有项，不改逻辑。
pub use config::app_config_dir;
pub use misc::InstallMethod;
#[cfg(feature = "desktop")]
mod custom_icon;
#[cfg(feature = "desktop")]
mod deeplink;
#[cfg(feature = "desktop")]
mod dsh;
mod env;
mod failover;
mod global_proxy;
mod hermes;
mod import_export;
#[cfg(feature = "desktop")]
mod kimi_oauth;
mod mcp;
mod misc;
mod model_fetch;
pub(crate) mod official_cards_sync;
mod omo;
mod omp;
mod openclaw;
mod pi;
mod plugin;
#[cfg(feature = "desktop")]
mod plugin_manager;
mod profile;
mod prompt;
mod provider;
mod proxy;
#[cfg(feature = "desktop")]
mod qoder;
#[cfg(feature = "desktop")]
mod qoder_auth;
mod session_manager;
mod settings;
pub mod skill;
mod stream_check;
mod subscription;
pub(crate) mod sync_support;
pub(crate) mod terminal_launch;
#[cfg(feature = "desktop")]
mod xai_oauth;

#[cfg(feature = "desktop")]
mod s3_sync;
mod usage;
#[cfg(feature = "desktop")]
mod webdav_sync;
#[cfg(feature = "desktop")]
mod workbuddy_account;
#[cfg(feature = "desktop")]
mod workspace;
#[cfg(feature = "desktop")]
mod zcode;

// 两者都依赖 tauri（Manager / mock_builder）与 desktop-only 命令；headless 测试不编译
#[cfg(all(test, feature = "desktop"))]
mod provider_concurrency_tests;
#[cfg(all(test, feature = "desktop"))]
mod startup_tests;

#[cfg(feature = "desktop")]
pub use agy_account::*;
pub use auth::*;
pub use balance::*;
pub use claude_account::*;
pub use codebuddy_account::*;
pub use codex_oauth::*;
pub use coding_plan::*;
pub use config::*;
pub use copilot::*;
#[cfg(feature = "desktop")]
pub use copilot_vscode::*;
#[cfg(feature = "desktop")]
pub use custom_icon::*;
#[cfg(feature = "desktop")]
pub use deeplink::*;
#[cfg(feature = "desktop")]
pub use dsh::*;
pub use env::*;
pub use failover::*;
pub use global_proxy::*;
pub use hermes::*;
pub use import_export::*;
#[cfg(feature = "desktop")]
pub use kimi_oauth::*;
pub use mcp::*;
pub use misc::*;
pub use model_fetch::*;
pub use omo::*;
pub(crate) use omp::*;
pub use openclaw::*;
pub use pi::*;
pub use plugin::*;
#[cfg(feature = "desktop")]
pub use plugin_manager::*;
pub use profile::*;
pub use prompt::*;
pub use provider::*;
pub use proxy::*;
#[cfg(feature = "desktop")]
pub use qoder::*;
#[cfg(feature = "desktop")]
pub use qoder_auth::*;
pub use session_manager::*;
pub use settings::*;
pub use skill::*;
pub use stream_check::*;
pub use subscription::*;
#[cfg(feature = "desktop")]
pub use terminal_launch::*;
#[cfg(feature = "desktop")]
pub use xai_oauth::*;

#[cfg(feature = "desktop")]
pub use s3_sync::*;
pub use usage::*;
#[cfg(feature = "desktop")]
pub use webdav_sync::*;
#[cfg(feature = "desktop")]
pub use workbuddy_account::*;
#[cfg(feature = "desktop")]
pub use workspace::*;
#[cfg(feature = "desktop")]
pub use zcode::*;

/// 同步命令在 Tauri 2 里跑在主线程上：要等数据库连接锁（或等切换锁，切换时要拿库）的
/// 命令放到阻塞线程池里跑，否则会话同步占着连接锁时整个窗口和托盘都跟着卡住。
/// 同 `usage.rs` 的 `run_db_query`，只是闭包拿 `AppState`（服务层大多收它）、错误是 `String`。
#[cfg(feature = "desktop")]
async fn run_db_task<T, E, F>(
    state: &tauri::State<'_, crate::store::AppState>,
    task: F,
) -> Result<T, String>
where
    T: Send + 'static,
    E: Into<String> + Send + 'static,
    F: FnOnce(&crate::store::AppState) -> Result<T, E> + Send + 'static,
{
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || task(&state))
        .await
        .map_err(|error| format!("数据库任务失败: {error}"))?
        .map_err(Into::into)
}

#[cfg(not(target_os = "windows"))]
pub(crate) use misc::tool_discovery::{cached_login_shell_path, merge_path_segments};

// Shared CLI policy for native runtime callers outside the commands module.
// fork：headless（Web runtime）在 Windows 上同样使用这几项（工具定位/执行、
// agy CLI、claude 登录子进程整树终止）。各项在 tool_process/tool_discovery/
// tool_version 内有按平台的实现（unix 走 libc 进程组，Windows 走 taskkill
// 等），名字按目标平台解析；上面 unix-only 的登录 shell 项保持原门控不动。
pub(crate) use misc::tool_discovery::{agy_installation_is_runnable, CliLookupError};
pub(crate) use misc::tool_process::{
    detected_tool_command, is_safe_tool_command_arg, locate_cli_for_cc_switch_typed,
    locate_detected_tool, run_detected_tool_command_with_timeout, terminate_child_tree,
    CommandDeadline, AGY_CONFIG_DIR_ENV,
};
pub(crate) use misc::tool_version::local_tool_version;

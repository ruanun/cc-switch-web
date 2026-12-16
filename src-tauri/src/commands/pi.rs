#[cfg(feature = "desktop")]
use super::run_db_task;
use crate::app_config::AppType;
use crate::provider::UsageScript;
use crate::services::pi_state::{PiCurrentState, PiStateService};
use crate::services::ProviderService;
use crate::session_manager::providers::pi::PiSessionDiscovery;
#[cfg(feature = "desktop")]
use crate::store::AppState;
use std::str::FromStr;
#[cfg(feature = "desktop")]
use tauri::State;

#[cfg(feature = "desktop")]
#[tauri::command]
pub(crate) async fn get_pi_current_state(
    state: State<'_, AppState>,
) -> Result<PiCurrentState, String> {
    run_db_task(&state, |state| {
        PiStateService::current(state).map_err(|error| error.to_string())
    })
    .await
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub(crate) async fn update_pi_provider_usage_script(
    state: State<'_, AppState>,
    app: String,
    id: String,
    #[allow(non_snake_case)] usageScript: UsageScript,
) -> Result<bool, String> {
    let app_type = AppType::from_str(&app)?;
    run_db_task(&state, move |state| {
        ProviderService::update_pi_usage_script(state, app_type, &id, usageScript)
            .map_err(|error| error.to_string())
    })
    .await
}

/// headless 复用：crates/core 会直接调用此纯函数（无 tauri 依赖）。
#[cfg_attr(feature = "desktop", tauri::command)]
pub fn get_pi_session_discovery() -> PiSessionDiscovery {
    crate::session_manager::providers::pi::session_discovery()
}

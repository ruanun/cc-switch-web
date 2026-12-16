#[cfg(feature = "desktop")]
use crate::provider::UsageResult;

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_balance(base_url: String, api_key: String) -> Result<UsageResult, String> {
    crate::services::balance::get_balance(&base_url, &api_key).await
}

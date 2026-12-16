//! WebDAV backend for the shared auto sync worker in [`super::auto_sync`].
//!
//! Desktop builds delegate debouncing/upload to the shared generic worker.
//! Headless (Web runtime) builds keep the fork's semantics: the fork's Web
//! mode only starts a standalone S3 worker (`start_s3_auto_sync_worker`) and
//! has no WebDAV background worker, so only the notification/suppression
//! surface is kept here.

#[cfg(feature = "desktop")]
use std::future::Future;

#[cfg(feature = "desktop")]
use serde_json::Value;

#[cfg(feature = "desktop")]
use super::auto_sync::{self, AutoSyncBackend, AutoSyncState};
#[cfg(not(feature = "desktop"))]
use crate::services::sync_protocol::should_trigger_auto_sync_for_table;
#[cfg(not(feature = "desktop"))]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "desktop")]
use crate::database::Database;
#[cfg(feature = "desktop")]
use crate::error::AppError;
#[cfg(feature = "desktop")]
use crate::services::webdav_sync;
#[cfg(feature = "desktop")]
use crate::settings::{self, WebDavSyncSettings, WebDavSyncStatus};

// ==================== Desktop：v4 共享 auto sync worker 的 WebDAV 后端 ====================

#[cfg(feature = "desktop")]
pub(crate) struct WebDavAutoSync;

#[cfg(feature = "desktop")]
static STATE: AutoSyncState = AutoSyncState::new();

#[cfg(feature = "desktop")]
impl AutoSyncBackend for WebDavAutoSync {
    type Settings = WebDavSyncSettings;
    const NAME: &'static str = "WebDAV";
    const STATUS_EVENT: &'static str = "webdav-sync-status-updated";

    fn state() -> &'static AutoSyncState {
        &STATE
    }
    fn load() -> Option<WebDavSyncSettings> {
        settings::get_webdav_sync_settings()
    }
    fn wants_auto_sync(settings: &WebDavSyncSettings) -> bool {
        settings.enabled && settings.auto_sync
    }
    fn status_mut(settings: &mut WebDavSyncSettings) -> &mut WebDavSyncStatus {
        &mut settings.status
    }
    fn store_status(status: WebDavSyncStatus) -> Result<(), AppError> {
        settings::update_webdav_sync_status(status)
    }
    fn upload<'a>(
        db: &'a Database,
        settings: &'a mut WebDavSyncSettings,
    ) -> impl Future<Output = Result<Value, AppError>> + Send + 'a {
        // Auto-sync never downgrades an encrypted remote snapshot to plaintext.
        webdav_sync::upload(db, settings, false)
    }
}

#[cfg(feature = "desktop")]
pub(crate) type AutoSyncSuppressionGuard = auto_sync::SuppressionGuard<WebDavAutoSync>;

#[cfg(all(feature = "desktop", test))]
pub(crate) fn is_auto_sync_suppressed() -> bool {
    auto_sync::is_suppressed::<WebDavAutoSync>()
}

// ==================== Headless（Web runtime）：fork 的通知/抑制面 ====================
// fork 的 Web 模式不为 WebDAV 启动后台 worker（只有 S3 有独立 worker），这里只保留
// `notify_db_changed` 与抑制守卫，供 database update hook 与 Web RPC 调用。

#[cfg(not(feature = "desktop"))]
static AUTO_SYNC_SUPPRESS_DEPTH: AtomicUsize = AtomicUsize::new(0);

#[cfg(not(feature = "desktop"))]
pub struct AutoSyncSuppressionGuard;

#[cfg(not(feature = "desktop"))]
impl AutoSyncSuppressionGuard {
    pub fn new() -> Self {
        AUTO_SYNC_SUPPRESS_DEPTH.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

#[cfg(not(feature = "desktop"))]
impl Default for AutoSyncSuppressionGuard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(feature = "desktop"))]
impl Drop for AutoSyncSuppressionGuard {
    fn drop(&mut self) {
        let _ =
            AUTO_SYNC_SUPPRESS_DEPTH.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |value| {
                Some(value.saturating_sub(1))
            });
    }
}

#[cfg(not(feature = "desktop"))]
#[allow(dead_code)]
pub(crate) fn is_auto_sync_suppressed() -> bool {
    AUTO_SYNC_SUPPRESS_DEPTH.load(Ordering::SeqCst) > 0
}

/// fork 语义：Web 模式没有 WebDAV 后台 worker，DB 变更通知仅做抑制/表过滤判定后丢弃。
#[cfg(not(feature = "desktop"))]
#[allow(dead_code)]
pub fn notify_db_changed(table: &str) {
    if is_auto_sync_suppressed() {
        return;
    }
    if !should_trigger_auto_sync_for_table(table) {
        return;
    }
    // No worker consumes WebDAV signals in headless mode (S3-only, matching the fork).
}

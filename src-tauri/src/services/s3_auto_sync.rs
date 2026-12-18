//! S3 backend for the shared auto sync worker in [`super::auto_sync`].
//!
//! Desktop builds delegate debouncing/upload to the shared generic worker;
//! headless (Web runtime) builds keep the fork's standalone worker so they do
//! not depend on the Tauri runtime (see the `not(feature = "desktop")` block).

#[cfg(feature = "desktop")]
use std::future::Future;

#[cfg(feature = "desktop")]
use super::auto_sync::{self, AutoSyncBackend, AutoSyncState};
#[cfg(not(feature = "desktop"))]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(feature = "desktop"))]
use std::sync::{Arc, OnceLock, RwLock};
#[cfg(not(feature = "desktop"))]
use std::time::{Duration, Instant};
#[cfg(not(feature = "desktop"))]
use tokio::sync::mpsc::error::TrySendError;
#[cfg(not(feature = "desktop"))]
use tokio::sync::mpsc::{channel, Sender};

#[cfg(feature = "desktop")]
use serde_json::Value;

#[cfg(feature = "desktop")]
use crate::database::Database;
use crate::error::AppError;
use crate::services::s3_sync;
#[cfg(not(feature = "desktop"))]
use crate::services::sync_protocol::{run_with_sync_lock, should_trigger_auto_sync_for_table};
#[cfg(feature = "desktop")]
use crate::settings::WebDavSyncStatus;
use crate::settings::{self, S3SyncSettings};

// ==================== Headless (Web runtime) 回调与独立 worker ====================
// fork 独有：桌面构建走上方共享 worker；headless 构建无 tauri::AppHandle，
// 通过注册回调把同步状态抛给 Web 服务器。

#[cfg(not(feature = "desktop"))]
const AUTO_SYNC_DEBOUNCE_MS: u64 = 1000;
#[cfg(not(feature = "desktop"))]
const MAX_AUTO_SYNC_WAIT_MS: u64 = 10_000;

#[cfg(not(feature = "desktop"))]
static DB_CHANGE_TX: OnceLock<Sender<String>> = OnceLock::new();
#[cfg(not(feature = "desktop"))]
static HEADLESS_STATUS_CALLBACK: OnceLock<RwLock<Option<HeadlessStatusCallback>>> = OnceLock::new();
#[cfg(not(feature = "desktop"))]
static AUTO_SYNC_SUPPRESS_DEPTH: AtomicUsize = AtomicUsize::new(0);

/// headless（Web 服务器）模式下接收 S3 自动同步状态更新的回调。
#[cfg(not(feature = "desktop"))]
pub type HeadlessStatusCallback = Arc<dyn Fn(&str, Option<&str>) + Send + Sync>;

#[cfg(not(feature = "desktop"))]
pub fn set_headless_status_callback(callback: HeadlessStatusCallback) {
    let slot = HEADLESS_STATUS_CALLBACK.get_or_init(|| RwLock::new(None));
    if let Ok(mut current) = slot.write() {
        *current = Some(callback);
    }
}

#[cfg(not(feature = "desktop"))]
fn emit_headless_status_updated(status: &str, error: Option<&str>) {
    let callback = HEADLESS_STATUS_CALLBACK
        .get()
        .and_then(|slot| slot.read().ok())
        .and_then(|callback| callback.clone());
    if let Some(callback) = callback {
        callback(status, error);
    }
}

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

#[cfg(not(feature = "desktop"))]
pub fn notify_db_changed(table: &str) {
    if is_auto_sync_suppressed() {
        return;
    }
    if !should_trigger_auto_sync_for_table(table) {
        return;
    }
    let Some(tx) = DB_CHANGE_TX.get() else {
        return;
    };
    let _ = enqueue_change_signal(tx, table);
}

#[cfg(not(feature = "desktop"))]
pub(crate) fn enqueue_change_signal(tx: &Sender<String>, table: &str) -> bool {
    match tx.try_send(table.to_string()) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) | Err(TrySendError::Closed(_)) => false,
    }
}

#[cfg(not(feature = "desktop"))]
pub(crate) fn auto_sync_wait_duration(started_at: Instant, now: Instant) -> Option<Duration> {
    let max_wait = Duration::from_millis(MAX_AUTO_SYNC_WAIT_MS);
    let debounce = Duration::from_millis(AUTO_SYNC_DEBOUNCE_MS);
    let elapsed = now.saturating_duration_since(started_at);
    if elapsed >= max_wait {
        return None;
    }
    Some(debounce.min(max_wait - elapsed))
}

#[cfg(not(feature = "desktop"))]
fn should_run_auto_sync(settings: Option<&S3SyncSettings>) -> bool {
    let Some(sync) = settings else {
        return false;
    };
    sync.enabled && sync.auto_sync
}

#[cfg(not(feature = "desktop"))]
fn persist_auto_sync_error(settings: &mut S3SyncSettings, error: &AppError) {
    settings.status.last_error = Some(error.to_string());
    settings.status.last_error_source = Some("auto".to_string());
    let _ = settings::update_s3_sync_status(settings.status.clone());
}

#[cfg(not(feature = "desktop"))]
pub fn start_headless_worker(db: Arc<crate::database::Database>) {
    if DB_CHANGE_TX.get().is_some() {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        log::warn!("[S3][AutoSync] Tokio runtime unavailable; worker not started");
        return;
    };
    let (tx, mut rx) = channel::<String>(1);
    if DB_CHANGE_TX.set(tx).is_err() {
        return;
    }
    runtime.spawn(async move {
        while let Some(first_table) = rx.recv().await {
            let started_at = Instant::now();
            let mut merged_count = 1usize;
            while let Some(wait_for) = auto_sync_wait_duration(started_at, Instant::now()) {
                match tokio::time::timeout(wait_for, rx.recv()).await {
                    Ok(Some(_)) => merged_count += 1,
                    Ok(None) => return,
                    Err(_) => break,
                }
            }
            log::debug!(
                "[S3][AutoSync] Triggered by table={first_table}, merged_changes={merged_count}"
            );
            let mut settings = settings::get_s3_sync_settings();
            if !should_run_auto_sync(settings.as_ref()) {
                continue;
            }
            let Some(mut sync_settings) = settings.take() else {
                continue;
            };
            match run_with_sync_lock(s3_sync::upload(&db, &mut sync_settings, false)).await {
                Ok(_) => emit_headless_status_updated("success", None),
                Err(error) => {
                    persist_auto_sync_error(&mut sync_settings, &error);
                    emit_headless_status_updated("error", Some(&error.to_string()));
                    log::warn!("[S3][AutoSync] Upload failed: {error}");
                }
            }
        }
    });
}

// ==================== Desktop：v4 共享 auto sync worker 的 S3 后端 ====================

#[cfg(feature = "desktop")]
pub(crate) struct S3AutoSync;

#[cfg(feature = "desktop")]
static STATE: AutoSyncState = AutoSyncState::new();

#[cfg(feature = "desktop")]
impl AutoSyncBackend for S3AutoSync {
    type Settings = S3SyncSettings;
    const NAME: &'static str = "S3";
    const STATUS_EVENT: &'static str = "s3-sync-status-updated";

    fn state() -> &'static AutoSyncState {
        &STATE
    }
    fn load() -> Option<S3SyncSettings> {
        settings::get_s3_sync_settings()
    }
    fn wants_auto_sync(settings: &S3SyncSettings) -> bool {
        settings.enabled && settings.auto_sync
    }
    fn status_mut(settings: &mut S3SyncSettings) -> &mut WebDavSyncStatus {
        &mut settings.status
    }
    fn store_status(status: WebDavSyncStatus) -> Result<(), AppError> {
        settings::update_s3_sync_status(status)
    }
    fn upload<'a>(
        db: &'a Database,
        settings: &'a mut S3SyncSettings,
    ) -> impl Future<Output = Result<Value, AppError>> + Send + 'a {
        // Auto-sync never downgrades an encrypted remote snapshot to plaintext.
        s3_sync::upload(db, settings, false)
    }
}

#[cfg(feature = "desktop")]
pub(crate) type AutoSyncSuppressionGuard = auto_sync::SuppressionGuard<S3AutoSync>;

#[cfg(all(feature = "desktop", test))]
pub(crate) fn is_auto_sync_suppressed() -> bool {
    auto_sync::is_suppressed::<S3AutoSync>()
}

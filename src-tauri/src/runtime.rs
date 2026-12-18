//! 桌面 / headless 双 runtime 桥接。
//!
//! services 层的同步代码（如 spawn_blocking 线程、测试）需要阻塞等待异步结果。
//! 桌面端沿用 tauri 的全局 tokio runtime；headless（Web runtime）下没有
//! tauri，回退到当前线程的 tokio context，没有时临时构建一个。

#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tauri::async_runtime::block_on(fut)
}

#[cfg(not(feature = "desktop"))]
#[allow(dead_code)]
pub(crate) fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.block_on(fut)
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to build temporary tokio runtime")
            .block_on(fut)
    }
}

/// `tauri::async_runtime::handle` 的对应物：供测试里 `handle().block_on(...)`
/// 使用。桌面端沿用 tauri 的全局 runtime；headless 下用 OnceLock 常驻的
/// multi-thread runtime（永不 drop，Handle 才保持有效），测试体无需改动。
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn handle() -> tokio::runtime::Handle {
    tauri::async_runtime::handle().inner().clone()
}

#[cfg(not(feature = "desktop"))]
#[allow(dead_code)]
pub(crate) fn handle() -> tokio::runtime::Handle {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to build fallback tokio runtime")
        })
        .handle()
        .clone()
}

/// 派发后台异步任务：桌面端走 tauri 的全局 runtime；headless 下优先复用当前
/// tokio context（Web 服务器常驻 runtime），调用方不在 runtime context（如
/// 同步刷新线程）时落到独立线程的临时 runtime，避免 `tokio::spawn` panic。
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn spawn<F>(future: F)
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    tauri::async_runtime::spawn(future);
}

#[cfg(not(feature = "desktop"))]
#[allow(dead_code)]
pub(crate) fn spawn<F>(future: F)
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(future);
    } else {
        std::thread::Builder::new()
            .name("cc-switch-runtime-spawn".into())
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to build temporary tokio runtime")
                    .block_on(future);
            })
            .expect("failed to spawn runtime-spawn thread");
    }
}

/**
 * 运行环境判定（fork 统一入口）。
 *
 * fork 的 SPA 同时部署在桌面（Tauri webview）与 Web（浏览器 + cc-switch-web 服务器）
 * 两种形态：桌面专属能力（托盘、窗口、OAuth 托管登录、工具安装、应用接管/Stack、
 * 桌面官方账号管理等）在 Web 模式必须隐藏或降级，而不是报错。
 * 新代码一律从这里导入，不要再散落 `"__TAURI__" in window` 字面判断。
 */
export function isDesktopRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI__" in (window as object);
}

export function isWebMode(): boolean {
  return !isDesktopRuntime();
}

/**
 * 是否真的具备 Tauri IPC 通道（`__TAURI_INTERNALS__`）。
 * 与 isDesktopRuntime 的差别只在测试环境：tauriMocks 会设 `__TAURI__`（模拟桌面、
 * 关掉 Web 守卫）但不提供 IPC，因此「要不要真的调原生 API / 启用桌面查询」
 * 这类能力判断必须用它，否则测试里会触发无 mock 的原生调用。
 */
export function hasTauriIpc(): boolean {
  return (
    typeof window !== "undefined" &&
    "__TAURI_INTERNALS__" in (window as unknown as Record<string, unknown>)
  );
}

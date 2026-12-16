import React from "react";
import { useTranslation } from "react-i18next";
import { useAuth } from "@/contexts/AuthContext";
import { LoginPage } from "@/components/LoginPage";

/**
 * 认证渲染门（fork web 适配，桌面模式 authEnabled 恒为 false 直接放行）：
 * - 解析中显示轻量 loading；
 * - 开了密码保护且未登录（含初始化彻底失败进入的锁定态，见 AuthContext 的 fail-closed）时
 *   只渲染登录页——App 不会挂载，它带起的全部查询 / 事件订阅 / WS 连接自然静止，
 *   未登录的浏览器不会向后端发任何业务请求。
 * 单独成文件而不是放在 AuthProvider 里，避免 AuthContext ↔ LoginPage 的循环导入。
 */
export function AuthGate({ children }: { children: React.ReactNode }) {
  const { t } = useTranslation();
  const { isLoading, isAuthenticated, authEnabled } = useAuth();

  if (isLoading) {
    return (
      <div className="flex min-h-screen items-center justify-center bg-app">
        <div className="flex flex-col items-center gap-4">
          <div className="h-8 w-8 animate-spin rounded-full border-4 border-blue-500 border-t-transparent" />
          <p className="text-sm text-fg-2">
            {t("auth.checking", { defaultValue: "Checking authentication..." })}
          </p>
        </div>
      </div>
    );
  }
  if (authEnabled && !isAuthenticated) {
    return <LoginPage />;
  }
  return <>{children}</>;
}

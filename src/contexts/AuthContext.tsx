import React, {
  createContext,
  useContext,
  useState,
  useEffect,
  useCallback,
} from "react";
import { checkStatus, checkSession, login as apiLogin } from "@/lib/api/auth";
import { isDesktopRuntime } from "@/lib/webMode";

interface AuthContextValue {
  isLoading: boolean;
  isAuthenticated: boolean;
  authEnabled: boolean;
  error: string | null;
  login: (password: string) => Promise<boolean>;
}

const AuthContext = createContext<AuthContextValue | undefined>(undefined);

/** 初始化失败后的退避重试间隔：首查失败再试 2 次（500ms / 1000ms），都失败才落定 */
const INIT_RETRY_DELAYS_MS = [500, 1000];

export function AuthProvider({ children }: { children: React.ReactNode }) {
  const [isLoading, setIsLoading] = useState(true);
  const [isAuthenticated, setIsAuthenticated] = useState(false);
  const [authEnabled, setAuthEnabled] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    const sleep = (ms: number) =>
      new Promise((resolve) => setTimeout(resolve, ms));

    const initAuth = async () => {
      setIsLoading(true);
      setError(null);

      // 桌面没有 /api 服务器，检查必然失败：不重试，单次落定（保持原有直通行为，不拖慢启动）
      const retryDelays = isDesktopRuntime() ? [] : INIT_RETRY_DELAYS_MS;
      let lastError: unknown = null;
      for (let attempt = 0; attempt <= retryDelays.length; attempt++) {
        if (attempt > 0) await sleep(retryDelays[attempt - 1]);
        if (cancelled) return;
        try {
          const statusRes = await checkStatus();
          setAuthEnabled(statusRes.enabled);

          if (statusRes.enabled) {
            const sessionRes = await checkSession();
            setIsAuthenticated(sessionRes.valid);
          } else {
            setIsAuthenticated(true);
          }
          lastError = null;
          break;
        } catch (err) {
          lastError = err;
          console.error(
            `[Auth] Failed to initialize auth (attempt ${attempt + 1}):`,
            err,
          );
        }
      }
      if (cancelled) return;

      if (lastError !== null) {
        if (isDesktopRuntime()) {
          // 桌面没有密码保护这回事，检查失败直接放行
          setAuthEnabled(false);
          setIsAuthenticated(true);
        } else {
          // Web fail-closed：服务器暂时不可达不能当成「没开密码保护」放行，按未认证锁定；
          // 错误显示在登录页上，登录成功后整页重载会重新初始化（这是恢复路径）。
          setError(
            lastError instanceof Error
              ? lastError.message
              : "Auth initialization failed",
          );
          setAuthEnabled(true);
          setIsAuthenticated(false);
        }
      }
      setIsLoading(false);
    };

    void initAuth();
    return () => {
      cancelled = true;
    };
  }, []);

  // 启动语言同步（settings 查询）不在本组件里：由 main.tsx 的 StartupLanguageSync
  // 挂在 AuthGate 内部完成——只有认证放行后才会挂载，未登录的浏览器不会打这条业务查询。

  const login = useCallback(async (password: string): Promise<boolean> => {
    setError(null);

    try {
      const res = await apiLogin(password);

      if (res.success) {
        // Reload page to establish new WebSocket connection with auth cookie
        window.location.reload();
        return true;
      } else {
        setError(res.error || "Login failed");
        return false;
      }
    } catch (err) {
      console.error("[Auth] Login failed:", err);
      setError(err instanceof Error ? err.message : "Login failed");
      return false;
    }
  }, []);

  const value: AuthContextValue = {
    isLoading,
    isAuthenticated,
    authEnabled,
    error,
    login,
  };

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>;
}

export function useAuth() {
  const context = useContext(AuthContext);
  if (!context) {
    throw new Error("useAuth must be used within AuthProvider");
  }
  return context;
}

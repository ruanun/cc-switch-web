import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { DatabaseUpgrade } from "./components/DatabaseUpgrade";
import { UpdateProvider } from "./contexts/UpdateContext";
import { AuthProvider } from "./contexts/AuthContext";
import { AuthGate } from "./contexts/AuthGate";
import "./index.css";
import { QueryClientProvider, useQueryClient } from "@tanstack/react-query";
import { ThemeProvider } from "@/components/theme-provider";
import { TooltipProvider } from "@/components/ui/tooltip";
import { MotionConfig } from "framer-motion";
import { queryClient } from "@/lib/query/queryClient";
import { settingsApi } from "@/lib/api/settings";
import { Toaster } from "@/components/ui/sonner";
import { i18nReady, syncLanguageFromSettings } from "@/i18n";
import { listen, invoke } from "@/lib/transport";
import {
  handleFatalConfigLoadError,
  type ConfigLoadErrorPayload,
} from "@platform/bootstrap";
import { FrontendErrorBoundary } from "./components/FrontendErrorBoundary";
import {
  installGlobalErrorHandlers,
  reportFrontendError,
} from "./lib/frontendLogger";
import {
  MODELS_DEV_SYNC_CONFIG_QUERY_KEY,
  syncModelsDevPricingOnStartup,
} from "./lib/modelsDevAutoSync";
import { notifyBackgroundTaskFailed } from "@/lib/backgroundTaskNotice";
import { initializeWindowActivity } from "@/lib/windowActivity";
import { initializeInputModality } from "@/lib/inputModality";
import { initializeInterfacePrefs } from "@/lib/interfacePrefs";
import { disableContextMenu } from "@/lib/disableContextMenu";

installGlobalErrorHandlers();
disableContextMenu();

try {
  const ua = navigator.userAgent || "";
  const plat = (navigator.platform || "").toLowerCase();
  const isMac = /mac/i.test(ua) || plat.includes("mac");
  if (isMac) {
    document.body.classList.add("is-mac");
  }
} catch {
  // 忽略平台检测失败
}

/**
 * 启动语言同步：首屏语言来自 localStorage 缓存，拿到后端保存的语言后再校正一次。
 * 必须挂在 AuthGate 内部——只有认证放行后才挂载，未登录的浏览器不会打这条 settings 查询
 * （与 useSettingsQuery 共用 ["settings"] 缓存，进设置页不会重复拉取）。
 */
function StartupLanguageSync() {
  const queryClient = useQueryClient();
  React.useEffect(() => {
    void queryClient
      .fetchQuery({ queryKey: ["settings"], queryFn: () => settingsApi.get() })
      .then((settings) => syncLanguageFromSettings(settings.language))
      .catch((error) => reportFrontendError("startup_language_sync", error));
  }, [queryClient]);
  return null;
}

async function bootstrap() {
  // 界面密度和缩放要在任何界面渲染之前用上（含下面的数据库升级界面），首屏不会先按紧凑尺寸画一遍
  initializeInterfacePrefs();

  // 订阅后端配置加载错误事件（经 transport 抽象层，桌面/web 双形态可用）
  try {
    await listen<ConfigLoadErrorPayload | null>(
      "configLoadError",
      async (payload) => {
        await handleFatalConfigLoadError(payload);
      },
    );
  } catch (e) {
    console.error("订阅 configLoadError 事件失败", e);
  }

  // 等待当前语言的按需语言包加载完成（与下方初始化错误查询并行），首帧即显示正确文案
  const initErrorPromise = invoke("get_init_error").catch((e) => {
    reportFrontendError("get_init_error", e);
    return null;
  });
  await i18nReady.catch((e) => reportFrontendError("i18n_init", e));

  // 启动早期主动查询后端初始化错误，避免事件竞态
  try {
    const initError = (await initErrorPromise) as ConfigLoadErrorPayload | null;
    if (initError && initError.kind === "db_version_too_new") {
      // 数据库版本过新：渲染应用内「升级应用」恢复界面，不进入正常 App
      ReactDOM.createRoot(document.getElementById("root")!).render(
        <React.StrictMode>
          <FrontendErrorBoundary>
            <ThemeProvider defaultTheme="system" storageKey="cc-switch-theme">
              <DatabaseUpgrade payload={initError} />
              <Toaster />
            </ThemeProvider>
          </FrontendErrorBoundary>
        </React.StrictMode>,
      );
      return;
    }
    if (initError && (initError.path || initError.error)) {
      await handleFatalConfigLoadError(initError);
      return;
    }
  } catch (e) {
    // 忽略拉取错误，继续渲染
    reportFrontendError("get_init_error", e);
  }

  initializeWindowActivity();
  initializeInputModality();

  ReactDOM.createRoot(document.getElementById("root")!).render(
    <React.StrictMode>
      <FrontendErrorBoundary>
        <QueryClientProvider client={queryClient}>
          <ThemeProvider defaultTheme="system" storageKey="cc-switch-theme">
            <AuthProvider>
              <AuthGate>
                <StartupLanguageSync />
                <UpdateProvider>
                  {/* 系统开了「减少动态效果」时，framer-motion 的位移动画一律跳过 */}
                  <MotionConfig reducedMotion="user">
                    {/* 全局悬停提示：移上去立即出现（HoverTip） */}
                    <TooltipProvider delayDuration={0} skipDelayDuration={0}>
                      <App />
                    </TooltipProvider>
                  </MotionConfig>
                  <Toaster />
                </UpdateProvider>
              </AuthGate>
            </AuthProvider>
          </ThemeProvider>
        </QueryClientProvider>
      </FrontendErrorBoundary>
    </React.StrictMode>,
  );

  void syncModelsDevPricingOnStartup()
    .then((result) => {
      if (!result.skipped) {
        return Promise.all([
          queryClient.invalidateQueries({ queryKey: ["usage"] }),
          queryClient.invalidateQueries({
            queryKey: MODELS_DEV_SYNC_CONFIG_QUERY_KEY,
          }),
        ]);
      }
    })
    .catch((error) => {
      // 离线或 models.dev 暂时不可用不应阻塞应用启动，但要说清楚是哪个请求失败了。
      reportFrontendError("models_dev_startup_sync", error);
      notifyBackgroundTaskFailed("modelsDevSync", error);
      void queryClient.invalidateQueries({
        queryKey: MODELS_DEV_SYNC_CONFIG_QUERY_KEY,
      });
    });
}

void bootstrap().catch((e) => {
  console.error("应用引导失败", e);
});

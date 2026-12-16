import type { ReactNode } from "react";
import { act, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
const listenMock = vi.fn();

vi.mock("@/App", async () => {
  const { useTranslation } = await import("react-i18next");

  return {
    default: function MockApp() {
      const { t } = useTranslation();

      return (
        <main>
          <h1>{t("errors.configLoadFailedTitle")}</h1>
          <p>
            {t("errors.configLoadFailedMessage", {
              path: "/tmp/config.json",
              detail: "boom",
            })}
          </p>
        </main>
      );
    },
  };
});

vi.mock("@/contexts/UpdateContext", () => ({
  UpdateProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
}));

// 真 AuthProvider + AuthGate 跑在测试里（不再 mock 掉）：鉴权关闭直接放行，
// 顺带覆盖 main.tsx 新的挂载结构（gate 在 AuthProvider 内、包住 UpdateProvider/App）
vi.mock("@/lib/api/auth", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/api/auth")>();
  return {
    ...actual,
    checkStatus: () => Promise.resolve({ enabled: false }),
    checkSession: () => Promise.resolve({ valid: true }),
    login: () => Promise.resolve({ success: false, error: "mock" }),
  };
});

vi.mock("@/components/theme-provider", () => ({
  ThemeProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
}));

vi.mock("@/components/ui/sonner", () => ({
  Toaster: () => null,
}));

vi.mock("@/lib/transport", () => ({
  invoke: invokeMock,
  listen: listenMock,
}));

vi.mock("@platform/bootstrap", async () => import("@/platform/bootstrap.web"));

describe("main web bootstrap", () => {
  beforeEach(() => {
    vi.resetModules();
    document.body.innerHTML = '<div id="root"></div>';
    document.body.className = "";
    localStorage.clear();
    localStorage.setItem("language", "zh");
    // 认证放行后 AuthProvider 会发启动语言同步（get_settings）；给个合法 settings，
    // 其余命令保持 null
    invokeMock.mockImplementation((command: string) =>
      command === "get_settings"
        ? Promise.resolve({ language: "zh" })
        : Promise.resolve(null),
    );
    listenMock.mockResolvedValue(() => {});
  });

  afterEach(() => {
    document.body.innerHTML = "";
    document.body.className = "";
    localStorage.clear();
    vi.clearAllMocks();
  });

  it("initializes i18n before rendering translation-bound UI", async () => {
    await act(async () => {
      await import("@/main");
    });

    await waitFor(() => {
      expect(screen.getByText("配置加载失败")).toBeInTheDocument();
    });

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("get_init_error");
    });

    // 启动语言同步（settings 查询）只在认证放行后发（StartupLanguageSync 挂在 AuthGate
    // 内部）：这里鉴权关闭放行，所以这条查询必须发出
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("get_settings");
    });

    const text = document.body.textContent ?? "";
    expect(text).toContain("/tmp/config.json");
    expect(text).toContain("boom");
    expect(text).not.toContain("errors.configLoadFailedTitle");
    expect(text).not.toContain("{{path}}");
    expect(text).not.toContain("{{detail}}");
    expect(listenMock).toHaveBeenCalledWith(
      "configLoadError",
      expect.any(Function),
    );
  });
});

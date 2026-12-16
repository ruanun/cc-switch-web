import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/contexts/AuthContext";
import { AuthGate } from "@/contexts/AuthGate";
import { checkStatus, checkSession, login as apiLogin } from "@/lib/api/auth";

vi.mock("@/lib/api/auth", () => ({
  checkStatus: vi.fn(),
  checkSession: vi.fn(),
  login: vi.fn(),
}));

const checkStatusMock = vi.mocked(checkStatus);
const checkSessionMock = vi.mocked(checkSession);
const loginMock = vi.mocked(apiLogin);

/** App 只在认证放行后才挂载：用标记组件代替真 App，看它在不在文档里 */
function AppMarker() {
  return <div data-testid="app-mounted" />;
}

function renderGate() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const view = render(
    <QueryClientProvider client={client}>
      <AuthProvider>
        <AuthGate>
          <AppMarker />
        </AuthGate>
      </AuthProvider>
    </QueryClientProvider>,
  );
  return view;
}

/** 测试环境（tauriMocks）带 __TAURI__＝桌面形态：Web 用例先摘掉，用完恢复 */
function inWebMode(testFn: () => Promise<void>) {
  return async () => {
    const hadTauri = "__TAURI__" in globalThis;
    delete (globalThis as { __TAURI__?: unknown }).__TAURI__;
    try {
      await testFn();
    } finally {
      if (hadTauri) {
        Object.defineProperty(globalThis, "__TAURI__", {
          value: {},
          configurable: true,
        });
      }
    }
  };
}

describe("AuthGate", () => {
  it("未开启密码保护时直接放行，App 正常挂载", async () => {
    checkStatusMock.mockResolvedValue({ enabled: false });
    renderGate();

    await waitFor(() =>
      expect(screen.getByTestId("app-mounted")).toBeInTheDocument(),
    );
    expect(screen.queryByText("CC Switch")).not.toBeInTheDocument();
  });

  it("解析中显示轻量加载态，不放行", async () => {
    checkStatusMock.mockReturnValue(new Promise(() => {}));
    renderGate();

    expect(
      screen.getByText(/Checking authentication|正在验证身份/),
    ).toBeInTheDocument();
    expect(screen.queryByTestId("app-mounted")).not.toBeInTheDocument();
  });

  it("开启密码保护且未登录时只渲染登录页，App 不挂载（业务查询随挂载一起静止）", async () => {
    checkStatusMock.mockResolvedValue({ enabled: true });
    checkSessionMock.mockResolvedValue({ valid: false });
    renderGate();

    await waitFor(() => {
      expect(screen.getByText("CC Switch")).toBeInTheDocument();
    });
    expect(screen.queryByTestId("app-mounted")).not.toBeInTheDocument();
  });

  it("开启密码保护且已登录时放行", async () => {
    checkStatusMock.mockResolvedValue({ enabled: true });
    checkSessionMock.mockResolvedValue({ valid: true });
    renderGate();

    await waitFor(() =>
      expect(screen.getByTestId("app-mounted")).toBeInTheDocument(),
    );
    expect(screen.queryByText("CC Switch")).not.toBeInTheDocument();
  });

  it(
    "Web 下初始化彻底失败按 fail-closed 锁定：显示登录页与错误，登录仍是恢复路径",
    inWebMode(async () => {
      checkStatusMock.mockRejectedValue(new Error("server unreachable"));
      renderGate();

      // 退避重试（500ms + 1000ms）耗尽后进入锁定态
      await waitFor(
        () => {
          expect(screen.getByText("CC Switch")).toBeInTheDocument();
        },
        { timeout: 4000 },
      );
      expect(screen.getByText(/server unreachable/)).toBeInTheDocument();
      expect(screen.queryByTestId("app-mounted")).not.toBeInTheDocument();

      // 登录流程可用：提交密码会调到登录接口；失败时错误回显在页面上
      loginMock.mockResolvedValue({ success: false, error: "wrong password" });
      // 标签文案随 i18n 语言走，这里中英文都匹配
      await userEvent.type(screen.getByLabelText(/Password|密码/), "secret");
      await userEvent.click(screen.getByRole("button", { name: /Login|登录/ }));
      await waitFor(() => {
        expect(loginMock).toHaveBeenCalledWith("secret");
        expect(screen.getByText(/wrong password/)).toBeInTheDocument();
      });
      expect(screen.queryByTestId("app-mounted")).not.toBeInTheDocument();
    }),
  );

  it("桌面下初始化失败保持直通（不重试、不锁定）", async () => {
    checkStatusMock.mockRejectedValue(new Error("no /api on desktop"));
    renderGate();

    await waitFor(() =>
      expect(screen.getByTestId("app-mounted")).toBeInTheDocument(),
    );
    // 桌面单次落定：不会等 500ms 退避再来第二次
    expect(checkStatusMock).toHaveBeenCalledTimes(1);
    expect(screen.queryByText("CC Switch")).not.toBeInTheDocument();
  });
});

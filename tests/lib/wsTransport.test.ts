import { beforeEach, describe, expect, it, vi } from "vitest";

/**
 * wsTransport 认证暂停重连行为：
 * - 从未成功连接过且无 auth token 时，握手失败后不自动重连
 *   （密码保护开启时登录前握手必然失败；登录成功会整页重载重建连接）
 * - 有 token（已登录 / 构建期注入）时保持原有断线自动重连
 * - 成功连接过一次的实例（hasEverConnected）断线后始终自动重连
 *   ——保证认证关闭的部署在服务器重启后事件流自动恢复
 */

type Listener = ((ev?: unknown) => void) | null;

class MockWebSocket {
  static instances: MockWebSocket[] = [];
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSING = 2;
  static CLOSED = 3;

  readyState = MockWebSocket.CONNECTING;
  onopen: Listener = null;
  onclose: Listener = null;
  onerror: Listener = null;
  onmessage: Listener = null;

  constructor(public url: string) {
    MockWebSocket.instances.push(this);
  }

  close() {
    this.readyState = MockWebSocket.CLOSED;
    this.onclose?.();
  }

  send(data: string) {
    // 自动回一个 JSON-RPC 成功响应，让 sendRequest 的 pending 正常落定
    try {
      const req = JSON.parse(data) as { id?: string };
      queueMicrotask(() =>
        this.onmessage?.({
          data: JSON.stringify({ jsonrpc: "2.0", id: req.id, result: null }),
        }),
      );
    } catch {
      // 非 JSON 负载忽略
    }
  }
}

async function loadFreshModule() {
  vi.resetModules();
  return await import("@/lib/transport/wsTransport");
}

async function flush() {
  await vi.advanceTimersByTimeAsync(0);
}

describe("wsTransport 认证暂停重连", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    MockWebSocket.instances = [];
    vi.stubGlobal("WebSocket", MockWebSocket);
    localStorage.removeItem("cc_switch_auth_token");
  });

  it("无 token 且从未连接成功：握手失败后不重连", async () => {
    const { WebSocketTransport } = await loadFreshModule();

    const invokePromise = WebSocketTransport.invoke("get_init_error").catch(
      () => null,
    );
    await flush();

    // 模拟握手失败（认证保护开启、登录前无 token）
    const first = MockWebSocket.instances[0];
    expect(first).toBeDefined();
    first.onerror?.();
    first.onclose?.();
    await invokePromise;

    // 退避窗口（1s→2s→…→30s 封顶）内不应有任何重连尝试
    await vi.advanceTimersByTimeAsync(65_000);
    expect(MockWebSocket.instances).toHaveLength(1);
  });

  it("有 token：握手失败后按退避自动重连", async () => {
    localStorage.setItem("cc_switch_auth_token", "test-token");
    const { WebSocketTransport } = await loadFreshModule();

    const invokePromise = WebSocketTransport.invoke("x").catch(() => null);
    await flush();

    const first = MockWebSocket.instances[0];
    expect(first.url).toContain("auth=test-token");
    first.onerror?.();
    first.onclose?.();
    await invokePromise;

    await vi.advanceTimersByTimeAsync(1_000);
    expect(MockWebSocket.instances.length).toBeGreaterThan(1);
  });

  it("成功连接过一次后断线：即使无 token 也自动重连（认证关闭场景的服务器重启恢复）", async () => {
    const { WebSocketTransport } = await loadFreshModule();

    const invokePromise = WebSocketTransport.invoke("x").catch(() => null);
    await flush();

    // 首次连接成功（认证关闭部署的常态）
    const first = MockWebSocket.instances[0];
    first.onopen?.();
    await flush();
    await invokePromise;

    // 服务器重启导致断线：应保持自动重连
    first.close();
    await flush();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(MockWebSocket.instances.length).toBeGreaterThan(1);
  });
});

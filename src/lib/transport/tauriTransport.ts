import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen as tauriListen } from "@tauri-apps/api/event";
import type { ApiTransport, UnlistenFn } from "./types";

export const TauriTransport: ApiTransport = {
  mode: "tauri",

  async invoke<T = unknown>(command: string, payload?: unknown): Promise<T> {
    // payload 缺省时不传第二参：与桌面直连 invoke(cmd) 的实参形态完全一致
    // （测试断言按参数个数匹配，多传一个 undefined 会失配）。
    if (payload === undefined) return tauriInvoke<T>(command);
    return tauriInvoke<T>(command, payload as Record<string, unknown>);
  },

  async listen<T = unknown>(
    event: string,
    handler: (payload: T) => void,
  ): Promise<UnlistenFn> {
    const unlisten = await tauriListen<T>(event, (evt) => {
      handler(evt.payload);
    });
    return unlisten;
  },

  debug(msg: string, data?: unknown) {
    if (import.meta.env.DEV) {
      console.debug(`[TauriTransport] ${msg}`, data ?? "");
    }
  },
};

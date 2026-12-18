import { detectTransport } from "@platform/transport-impl";
import type { ApiTransport, UnlistenFn } from "./types";

export type { ApiTransport, UnlistenFn } from "./types";

let cachedTransport: ApiTransport | null = null;

export function getTransport(): ApiTransport {
  if (!cachedTransport) {
    cachedTransport = detectTransport();
  }
  return cachedTransport;
}

export function invoke<T = unknown>(
  command: string,
  payload?: unknown,
): Promise<T> {
  return getTransport().invoke<T>(command, payload);
}

export function listen<T = unknown>(
  event: string,
  handler: (payload: T) => void,
): Promise<UnlistenFn> {
  return getTransport().listen<T>(event, handler);
}

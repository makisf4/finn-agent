import { isTauri } from "@tauri-apps/api/core";
import { MockEngineTransport } from "./mockTransport";
import { TauriEngineTransport } from "./tauriTransport";
import type { EngineTransport } from "./transport";

/** Selects native IPC only inside a real Tauri webview. */
export function createEngineTransport(runtimeCheck: () => boolean = isTauri): EngineTransport {
  return runtimeCheck() ? new TauriEngineTransport() : new MockEngineTransport();
}

import { afterEach, describe, expect, it, vi } from "vitest";
import { createEngineTransport } from "./createTransport";
import { MockEngineTransport } from "./mockTransport";
import { TauriEngineTransport, type TauriBridge } from "./tauriTransport";

type Handler = (event: { payload: unknown }) => void;

class BridgeHarness implements TauriBridge {
  readonly invokes: Array<{ command: string; args?: Record<string, unknown> }> = [];
  readonly unlistened: string[] = [];
  failCommand: string | null = null;
  private handlers = new Map<string, Set<Handler>>();

  async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
    this.invokes.push({ command, ...(args ? { args } : {}) });
    if (command === this.failCommand) throw new Error(`${command} failed`);
    if (command === "credential_status" || command === "commit_openrouter_key") {
      return { hasSavedKey: true } as T;
    }
    return undefined as T;
  }

  async listen<T>(event: string, handler: (event: { payload: T }) => void): Promise<() => void> {
    const handlers = this.handlers.get(event) ?? new Set<Handler>();
    const registered = handler as Handler;
    handlers.add(registered);
    this.handlers.set(event, handlers);
    return () => {
      this.unlistened.push(event);
      handlers.delete(registered);
      if (handlers.size === 0) this.handlers.delete(event);
    };
  }

  emit(event: string, payload: unknown): void {
    for (const handler of this.handlers.get(event) ?? []) handler({ payload });
  }
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("TauriEngineTransport", () => {
  it("streams raw byte payloads and removes both listeners when stopped", async () => {
    const bridge = new BridgeHarness();
    const transport = new TauriEngineTransport(bridge);
    const chunks: number[][] = [];

    await transport.start((chunk) => chunks.push([...chunk]), () => undefined);
    bridge.emit("finn://engine-output", [70, 73, 78, 78]);
    bridge.emit("finn://engine-output", [256]);
    await transport.stop();

    expect(chunks).toEqual([[70, 73, 78, 78]]);
    expect(bridge.unlistened).toEqual([
      "finn://engine-output",
      "finn://engine-closed",
    ]);
    expect(bridge.invokes.map(({ command }) => command)).toEqual([
      "start_engine",
      "stop_engine",
    ]);
  });

  it("treats the close payload as opaque, notifies once, and removes listeners", async () => {
    const bridge = new BridgeHarness();
    const transport = new TauriEngineTransport(bridge);
    const onClose = vi.fn();

    await transport.start(() => undefined, onClose);
    bridge.emit("finn://engine-closed", { reason: "process exited", secret: "ignored" });
    bridge.emit("finn://engine-closed", null);

    expect(onClose).toHaveBeenCalledTimes(1);
    expect(bridge.unlistened).toHaveLength(2);
    await expect(transport.send({ command: "reset" })).rejects.toThrow("not running");
  });

  it("removes both listeners when native engine startup fails", async () => {
    const bridge = new BridgeHarness();
    bridge.failCommand = "start_engine";
    const transport = new TauriEngineTransport(bridge);

    await expect(transport.start(() => undefined, () => undefined)).rejects.toThrow(
      "start_engine failed",
    );

    expect(bridge.unlistened).toEqual([
      "finn://engine-output",
      "finn://engine-closed",
    ]);
  });

  it("can restart without retaining duplicate native listeners", async () => {
    const bridge = new BridgeHarness();
    const transport = new TauriEngineTransport(bridge);
    const chunks: number[][] = [];

    await transport.start((chunk) => chunks.push([...chunk]), () => undefined);
    await transport.stop();
    await transport.start((chunk) => chunks.push([...chunk]), () => undefined);
    bridge.emit("finn://engine-output", [1, 2, 3]);
    await transport.stop();

    expect(chunks).toEqual([[1, 2, 3]]);
    expect(bridge.unlistened).toHaveLength(4);
  });

  it("routes provider-aware configuration and bounds other commands behind the backend", async () => {
    const bridge = new BridgeHarness();
    const transport = new TauriEngineTransport(bridge);
    await transport.start(() => undefined, () => undefined);

    await transport.send({
      command: "configure",
      provider: "openrouter",
      model: "provider/model",
      reasoning: "high",
    });
    await transport.send({
      command: "configure",
      provider: "local",
      base_url: "http://127.0.0.1:11434/v1",
      model: "qwen3:8b",
      vision: true,
    });
    await transport.send({ command: "reset" });

    expect(bridge.invokes.slice(1)).toEqual([
      {
        command: "configure_engine",
        args: { provider: "openrouter", model: "provider/model", reasoning: "high" },
      },
      {
        command: "configure_engine",
        args: {
          provider: "local",
          baseUrl: "http://127.0.0.1:11434/v1",
          model: "qwen3:8b",
          vision: true,
        },
      },
      { command: "send_engine_command", args: { command: { command: "reset" } } },
    ]);
    expect(JSON.stringify(bridge.invokes.slice(1))).not.toContain("api_key");
    expect(JSON.stringify(bridge.invokes[2])).not.toContain("reasoning");
  });

  it("stages, commits, discards, and deletes credentials without browser persistence or logging", async () => {
    const bridge = new BridgeHarness();
    const transport = new TauriEngineTransport(bridge);
    const storage = { setItem: vi.fn(), getItem: vi.fn(), removeItem: vi.fn() };
    vi.stubGlobal("localStorage", storage);
    const log = vi.spyOn(console, "log").mockImplementation(() => undefined);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const error = vi.spyOn(console, "error").mockImplementation(() => undefined);

    await expect(transport.credentialStatus()).resolves.toEqual({ hasSavedKey: true });
    await transport.stageOpenRouterKey("  sk-or-test-fixture  ");
    await expect(transport.commitOpenRouterKey()).resolves.toEqual({ hasSavedKey: true });
    await transport.discardOpenRouterKeyCandidate();
    await transport.deleteOpenRouterKey();

    expect(bridge.invokes).toEqual([
      { command: "credential_status" },
      { command: "stage_openrouter_key", args: { key: "sk-or-test-fixture" } },
      { command: "commit_openrouter_key" },
      { command: "discard_openrouter_key_candidate" },
      { command: "delete_openrouter_key" },
    ]);
    expect(storage.setItem).not.toHaveBeenCalled();
    expect(storage.removeItem).not.toHaveBeenCalled();
    expect(log).not.toHaveBeenCalled();
    expect(warn).not.toHaveBeenCalled();
    expect(error).not.toHaveBeenCalled();
  });

  it("removes listeners and stops the engine before deleting its saved key", async () => {
    const bridge = new BridgeHarness();
    const transport = new TauriEngineTransport(bridge);
    await transport.start(() => undefined, () => undefined);

    await transport.deleteOpenRouterKey();

    expect(bridge.unlistened).toEqual([
      "finn://engine-output",
      "finn://engine-closed",
    ]);
    expect(bridge.invokes.map(({ command }) => command)).toEqual([
      "start_engine",
      "stop_engine",
      "delete_openrouter_key",
    ]);
  });

  it("can start a clean engine after credential deletion fails", async () => {
    const bridge = new BridgeHarness();
    const transport = new TauriEngineTransport(bridge);
    const chunks: number[][] = [];
    await transport.start(() => undefined, () => undefined);
    bridge.failCommand = "delete_openrouter_key";

    await expect(transport.deleteOpenRouterKey()).rejects.toThrow(
      "delete_openrouter_key failed",
    );

    bridge.failCommand = null;
    await transport.start((chunk) => chunks.push([...chunk]), () => undefined);
    bridge.emit("finn://engine-output", [9, 8, 7]);

    expect(chunks).toEqual([[9, 8, 7]]);
    expect(bridge.invokes.map(({ command }) => command)).toEqual([
      "start_engine",
      "stop_engine",
      "delete_openrouter_key",
      "start_engine",
    ]);
  });

  it("selects native IPC only when Tauri reports a native webview", () => {
    expect(createEngineTransport(() => false)).toBeInstanceOf(MockEngineTransport);
    expect(createEngineTransport(() => true)).toBeInstanceOf(TauriEngineTransport);
  });
});

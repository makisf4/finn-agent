import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { CredentialStatus, SecureCredentialTransport } from "./transport";
import type { EngineCommand } from "./types";

const ENGINE_OUTPUT_EVENT = "finn://engine-output";
const ENGINE_CLOSED_EVENT = "finn://engine-closed";

type InvokeArgs = Record<string, unknown>;
type TauriEvent<T> = { payload: T };
type Unlisten = () => void;

export type TauriBridge = {
  invoke<T>(command: string, args?: InvokeArgs): Promise<T>;
  listen<T>(event: string, handler: (event: TauriEvent<T>) => void): Promise<Unlisten>;
};

const defaultBridge: TauriBridge = {
  invoke: (command, args) => invoke(command, args),
  listen: (event, handler) => listen(event, handler),
};

function parseCredentialStatus(value: unknown): CredentialStatus {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error("Finn returned an invalid credential status.");
  }
  const hasSavedKey = (value as Record<string, unknown>).hasSavedKey;
  if (typeof hasSavedKey !== "boolean") {
    throw new Error("Finn returned an invalid credential status.");
  }
  return { hasSavedKey };
}

function parseChunk(value: unknown): Uint8Array | null {
  if (!Array.isArray(value) || value.some((byte) =>
    !Number.isInteger(byte) || byte < 0 || byte > 255)) return null;
  return Uint8Array.from(value);
}

/** Native private-pipe bridge. Provider credentials remain in the Rust backend. */
export class TauriEngineTransport implements SecureCredentialTransport {
  private lifecycle: Promise<void> = Promise.resolve();
  private unlisten: Unlisten[] = [];
  private started = false;

  constructor(private readonly bridge: TauriBridge = defaultBridge) {}

  start(onData: (chunk: Uint8Array) => void, onClose: () => void): Promise<void> {
    return this.enqueue(async () => {
      if (this.started || this.unlisten.length > 0) await this.stopCurrent();

      let closed = false;
      const localUnlisten: Unlisten[] = [];
      const cleanup = () => {
        closed = true;
        this.started = false;
        this.cleanupListeners(localUnlisten);
      };

      try {
        localUnlisten.push(await this.bridge.listen<unknown>(ENGINE_OUTPUT_EVENT, (event) => {
          if (closed) return;
          const chunk = parseChunk(event.payload);
          if (chunk) onData(chunk);
        }));
        localUnlisten.push(await this.bridge.listen<unknown>(ENGINE_CLOSED_EVENT, () => {
          if (closed) return;
          cleanup();
          onClose();
        }));
        this.unlisten = localUnlisten;
        await this.bridge.invoke<void>("start_engine");
        if (!closed) this.started = true;
      } catch (error) {
        cleanup();
        throw error;
      }
    });
  }

  async send(command: EngineCommand): Promise<void> {
    if (command.command === "shutdown") {
      await this.stop();
      return;
    }
    if (!this.started) throw new Error("Finn's engine is not running.");

    if (command.command === "configure") {
      await this.bridge.invoke<void>("configure_engine", command.provider === "openrouter"
        ? {
            provider: "openrouter",
            model: command.model,
            reasoning: command.reasoning,
          }
        : {
            provider: "local",
            baseUrl: command.base_url,
            model: command.model,
            vision: command.vision,
          });
      return;
    }
    await this.bridge.invoke<void>("send_engine_command", { command });
  }

  stop(): Promise<void> {
    return this.enqueue(() => this.stopCurrent());
  }

  async credentialStatus(): Promise<CredentialStatus> {
    const value = await this.bridge.invoke<unknown>("credential_status");
    return parseCredentialStatus(value);
  }

  async stageOpenRouterKey(key: string): Promise<void> {
    const normalizedKey = key.trim();
    if (normalizedKey.length === 0) throw new Error("Paste your OpenRouter API key first.");
    await this.bridge.invoke<unknown>("stage_openrouter_key", { key: normalizedKey });
  }

  async commitOpenRouterKey(): Promise<CredentialStatus> {
    const value = await this.bridge.invoke<unknown>("commit_openrouter_key");
    return parseCredentialStatus(value);
  }

  async discardOpenRouterKeyCandidate(): Promise<void> {
    await this.bridge.invoke<unknown>("discard_openrouter_key_candidate");
  }

  async deleteOpenRouterKey(): Promise<void> {
    // Remove listeners and stop the current process first. The backend also
    // stops defensively while deleting, but doing it here prevents a queued
    // close from reaching listeners registered for the replacement process.
    await this.stop();
    await this.bridge.invoke<unknown>("delete_openrouter_key");
  }

  private enqueue(operation: () => Promise<void>): Promise<void> {
    const result = this.lifecycle.then(operation, operation);
    this.lifecycle = result.catch(() => undefined);
    return result;
  }

  private async stopCurrent(): Promise<void> {
    const shouldStop = this.started;
    this.started = false;
    this.cleanupListeners(this.unlisten);
    if (shouldStop) await this.bridge.invoke<void>("stop_engine");
  }

  private cleanupListeners(listeners: Unlisten[]): void {
    if (this.unlisten === listeners) this.unlisten = [];
    for (const unlisten of listeners.splice(0)) {
      try {
        unlisten();
      } catch {
        // Listener teardown is best-effort; all local references are cleared.
      }
    }
  }
}

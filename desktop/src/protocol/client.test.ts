import { describe, expect, it } from "vitest";
import { FinnProtocolClient } from "./client";
import { DesktopSessionGuard } from "./sessionGuard";
import type { EngineTransport } from "./transport";
import { FRAME_PREFIX, type EngineCommand, type EngineEvent } from "./types";

class SyntheticTransport implements EngineTransport {
  private onData: ((chunk: Uint8Array) => void) | null = null;
  readonly commands: EngineCommand[] = [];
  starts = 0;
  stops = 0;

  async start(onData: (chunk: Uint8Array) => void): Promise<void> {
    this.starts += 1;
    this.onData = onData;
  }

  async send(command: EngineCommand): Promise<void> {
    this.commands.push(command);
  }

  async stop(): Promise<void> {
    this.stops += 1;
    this.onData = null;
  }

  emit(event: object): void {
    this.onData?.(new TextEncoder().encode(`${FRAME_PREFIX}${JSON.stringify(event)}\n`));
  }

  emitRaw(value: Uint8Array): void {
    this.onData?.(value);
  }
}

describe("FinnProtocolClient", () => {
  it.each([4, 5])("rejects protocol %s and never treats later events as usable", async (protocol) => {
    const transport = new SyntheticTransport();
    const client = new FinnProtocolClient(transport);
    const events: EngineEvent[] = [];
    const failures: string[] = [];
    client.subscribe((event) => events.push(event));
    await client.start(() => undefined, (message) => failures.push(message));

    transport.emit({ event: "ready", protocol, version: "incompatible-engine", assistant_models: ["provider/model"], providers: ["openrouter", "local"] });
    transport.emit({ event: "configured", provider: "openrouter", model: "provider/model", reasoning: "medium", privacy: "strict", tools: true, vision: "declared" });

    expect(events).toEqual([]);
    expect(failures).toEqual([
      `Finn engine protocol ${protocol} is unsupported. This app requires protocol 6.`,
    ]);
    await expect(client.send({ command: "reset" })).rejects.toThrow("supported desktop protocol");
    expect(transport.commands).toEqual([]);
  });

  it("turns decoder overflow into an App-style disconnected session that cannot submit", async () => {
    const transport = new SyntheticTransport();
    const client = new FinnProtocolClient(transport, 256);
    const guard = new DesktopSessionGuard();
    let connected = false;
    let restartRequired = false;
    const failures: string[] = [];
    await client.start(() => undefined, (message) => {
      failures.push(message);
      guard.reset();
      connected = false;
      restartRequired = true;
    });
    transport.emit({ event: "ready", protocol: 6, version: "test", assistant_models: ["provider/model"], providers: ["openrouter", "local"] });
    connected = true;
    guard.beginTask("active");

    transport.emitRaw(new Uint8Array(257).fill(65));

    expect(failures).toEqual(["Finn's engine sent an oversized desktop protocol frame."]);
    expect(connected).toBe(false);
    expect(restartRequired).toBe(true);
    expect(guard.activeTaskId).toBeNull();
    await expect(client.send({ command: "task", id: "next", text: "continue" }))
      .rejects.toThrow("supported desktop protocol");
    expect(transport.commands).toEqual([]);
    expect(transport.stops).toBe(1);
  });

  it("rejects an engine-declared fatal frame without dispatching a task failure", async () => {
    const transport = new SyntheticTransport();
    const client = new FinnProtocolClient(transport);
    const events: EngineEvent[] = [];
    const failures: string[] = [];
    client.subscribe((event) => events.push(event));
    await client.start(() => undefined, (message) => failures.push(message));
    transport.emit({ event: "ready", protocol: 6, version: "test", assistant_models: ["provider/model"], providers: ["openrouter", "local"] });
    transport.emit({ event: "fatal", message: "Desktop event exceeded the safe frame limit." });

    expect(events.map((event) => event.event)).toEqual(["ready"]);
    expect(failures).toEqual(["Desktop event exceeded the safe frame limit."]);
    await expect(client.send({ command: "reset" })).rejects.toThrow("supported desktop protocol");
    expect(transport.stops).toBe(1);
  });

  it("restarts the transport without clearing existing subscribers", async () => {
    const transport = new SyntheticTransport();
    const client = new FinnProtocolClient(transport);
    const events: EngineEvent[] = [];
    client.subscribe((event) => events.push(event));
    await client.start(() => undefined);
    transport.emit({ event: "ready", protocol: 6, version: "first", assistant_models: ["provider/first"], providers: ["openrouter", "local"] });

    await client.restart(() => undefined);
    transport.emit({ event: "ready", protocol: 6, version: "second", assistant_models: ["provider/second"], providers: ["openrouter", "local"] });
    await client.send({ command: "reset" });

    expect(transport.starts).toBe(2);
    expect(transport.stops).toBe(1);
    expect(events).toEqual([
      { event: "ready", protocol: 6, version: "first", assistant_models: ["provider/first"], providers: ["openrouter", "local"] },
      { event: "ready", protocol: 6, version: "second", assistant_models: ["provider/second"], providers: ["openrouter", "local"] },
    ]);
    expect(transport.commands).toEqual([{ command: "reset" }]);
  });
});

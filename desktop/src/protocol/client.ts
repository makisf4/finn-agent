import { EngineFrameDecoder } from "./frameDecoder";
import type { EngineEventListener, EngineTransport } from "./transport";
import { PROTOCOL_VERSION, type EngineCommand, type EngineEvent } from "./types";

type ProtocolState = "waiting" | "ready" | "rejected";

export class FinnProtocolClient {
  private readonly decoder: EngineFrameDecoder;
  private listeners = new Set<EngineEventListener>();
  private protocolState: ProtocolState = "waiting";
  private onProtocolFailure: ((message: string) => void) | null = null;

  constructor(private readonly transport: EngineTransport, maxFrameBytes?: number) {
    this.decoder = new EngineFrameDecoder(maxFrameBytes);
  }

  async start(onClose: () => void, onProtocolFailure: (message: string) => void = () => undefined): Promise<void> {
    this.decoder.reset();
    this.protocolState = "waiting";
    this.onProtocolFailure = onProtocolFailure;
    await this.transport.start(
      (chunk) => {
        const result = this.decoder.receive(chunk);
        if (result.kind === "fatal") {
          this.rejectProtocol(result.message);
          return;
        }
        for (const event of result.events) this.receive(event);
      },
      onClose,
    );
  }

  subscribe(listener: EngineEventListener): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  send(command: EngineCommand): Promise<void> {
    if (this.protocolState !== "ready") {
      return Promise.reject(new Error("Finn's engine is not using a supported desktop protocol."));
    }
    return this.transport.send(command);
  }

  async stop(): Promise<void> {
    this.decoder.reset();
    this.protocolState = "waiting";
    this.onProtocolFailure = null;
    this.listeners.clear();
    await this.transport.stop();
  }

  /** Restarts the native process while preserving UI event subscriptions. */
  async restart(onClose: () => void, onProtocolFailure: (message: string) => void = () => undefined): Promise<void> {
    this.decoder.reset();
    this.protocolState = "waiting";
    await this.transport.stop();
    await this.start(onClose, onProtocolFailure);
  }

  private receive(event: EngineEvent): void {
    if (event.event === "fatal") {
      this.rejectProtocol(event.message);
      return;
    }
    if (event.event === "ready") {
      if (this.protocolState !== "waiting") return;
      if (event.protocol !== PROTOCOL_VERSION) {
        this.rejectProtocol(
          `Finn engine protocol ${event.protocol} is unsupported. This app requires protocol ${PROTOCOL_VERSION}.`,
        );
        return;
      }
      this.protocolState = "ready";
      this.dispatch(event);
      return;
    }

    if (this.protocolState !== "ready") {
      // Decoder failures can explain a broken handshake, but no other engine
      // event may make the app usable before a compatible ready frame.
      if (event.event === "error" || event.event === "failed") this.dispatch(event);
      return;
    }
    this.dispatch(event);
  }

  private dispatch(event: EngineEvent): void {
    for (const listener of this.listeners) listener(event);
  }

  private rejectProtocol(message: string): void {
    if (this.protocolState === "rejected") return;
    this.protocolState = "rejected";
    this.onProtocolFailure?.(message);
    // A fatal decoder or protocol failure can happen while the engine is
    // still executing a task. Stop the native process immediately so it
    // cannot continue producing side effects behind a disconnected UI. Keep
    // subscribers intact: restart() reuses them after the user explicitly
    // starts a fresh engine process.
    void this.transport.stop().catch(() => undefined);
  }
}

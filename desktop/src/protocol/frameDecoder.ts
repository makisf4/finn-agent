import { FRAME_PREFIX, parseEngineEvent, type EngineEvent } from "./types";

const DEFAULT_MAX_FRAME_BYTES = 4 * 1024 * 1024;

export type FrameDecodeResult =
  | { kind: "events"; events: EngineEvent[] }
  | { kind: "fatal"; message: string };

function joinBytes(left: Uint8Array, right: Uint8Array): Uint8Array<ArrayBuffer> {
  const joined = new Uint8Array(left.length + right.length);
  joined.set(left);
  joined.set(right, left.length);
  return joined;
}

/** Bounded decoder for FINN_EVENT newline frames from the private engine pipe. */
export class EngineFrameDecoder {
  private pending: Uint8Array<ArrayBufferLike> = new Uint8Array();
  private readonly decoder = new TextDecoder("utf-8", { fatal: true });
  private failed = false;

  constructor(private readonly maxFrameBytes = DEFAULT_MAX_FRAME_BYTES) {}

  receive(chunk: Uint8Array): FrameDecodeResult {
    if (this.failed) return { kind: "events", events: [] };
    const events: EngineEvent[] = [];
    let segmentStart = 0;

    for (let index = 0; index < chunk.length; index += 1) {
      if (chunk[index] !== 10) continue;
      const segment = chunk.subarray(segmentStart, index);
      if (this.pending.length + segment.length > this.maxFrameBytes) return this.rejectOversized();
      const line = joinBytes(this.pending, segment);
      this.pending = new Uint8Array();
      segmentStart = index + 1;
      const parsed = this.parseLine(line);
      if (parsed.kind === "fatal") return parsed;
      if (parsed.event) events.push(parsed.event);
    }

    const remainder = chunk.subarray(segmentStart);
    if (this.pending.length + remainder.length > this.maxFrameBytes) return this.rejectOversized();
    this.pending = joinBytes(this.pending, remainder);
    return { kind: "events", events };
  }

  reset(): void {
    this.pending = new Uint8Array();
    this.failed = false;
  }

  private rejectOversized(): { kind: "fatal"; message: string } {
    return this.reject("Finn's engine sent an oversized desktop protocol frame.");
  }

  private reject(message: string): { kind: "fatal"; message: string } {
    this.pending = new Uint8Array();
    this.failed = true;
    return { kind: "fatal", message };
  }

  private parseLine(bytes: Uint8Array):
    | { kind: "event"; event: EngineEvent | null }
    | { kind: "fatal"; message: string } {
    const normalized = bytes.at(-1) === 13 ? bytes.subarray(0, -1) : bytes;
    let line: string;
    try {
      line = this.decoder.decode(normalized);
    } catch {
      return this.reject("Finn's engine sent invalid UTF-8 on the desktop protocol.");
    }
    if (!line.startsWith(FRAME_PREFIX)) return { kind: "event", event: null };
    try {
      const event = parseEngineEvent(JSON.parse(line.slice(FRAME_PREFIX.length)));
      return event
        ? { kind: "event", event }
        : this.reject("Finn's engine sent an invalid desktop protocol event.");
    } catch {
      return this.reject("Finn's engine sent malformed desktop protocol JSON.");
    }
  }
}

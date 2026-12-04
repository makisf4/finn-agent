import { describe, expect, it } from "vitest";
import { EngineFrameDecoder } from "./frameDecoder";

const bytes = (value: string) => new TextEncoder().encode(value);

describe("EngineFrameDecoder", () => {
  it("decodes UTF-8 frames split at every byte", () => {
    const decoder = new EngineFrameDecoder();
    const frame = bytes('FINN_EVENT {"event":"delta","task_id":"task-1","text":"Παράδοση\\nnext"}\n');
    const received = [];

    for (const byte of frame) {
      const result = decoder.receive(new Uint8Array([byte]));
      if (result.kind === "events") received.push(...result.events);
    }

    expect(received).toEqual([
      { event: "delta", task_id: "task-1", text: "Παράδοση\nnext" },
    ]);
  });

  it("keeps ordered frames while ignoring non-protocol console noise", () => {
    const decoder = new EngineFrameDecoder();
    const result = decoder.receive(bytes([
      "ordinary engine output",
      'FINN_EVENT {"event":"ready","protocol":6,"version":"0.5.0","assistant_models":["moonshotai/kimi-k3","openai/gpt-5.5"],"providers":["openrouter","local"]}',
      'FINN_EVENT {"event":"configured","provider":"openrouter","model":"moonshotai/kimi-k3","reasoning":"medium","privacy":"strict","tools":true,"vision":"declared"}',
      "",
    ].join("\r\n")));

    expect(result.kind).toBe("events");
    if (result.kind === "events") {
      expect(result.events.map((event) => event.event)).toEqual(["ready", "configured"]);
    }
  });

  it("latches an oversized frame as fatal until an explicit restart reset", () => {
    const decoder = new EngineFrameDecoder(64);

    expect(decoder.receive(new Uint8Array(65).fill(65))).toEqual({
      kind: "fatal",
      message: "Finn's engine sent an oversized desktop protocol frame.",
    });
    expect(decoder.receive(bytes('FINN_EVENT {"event":"reset"}\n'))).toEqual({
      kind: "events",
      events: [],
    });
    decoder.reset();
    expect(decoder.receive(bytes('FINN_EVENT {"event":"reset"}\n'))).toEqual({
      kind: "events",
      events: [{ event: "reset" }],
    });
  });

  it("treats malformed or invalid protocol frames as fatal", () => {
    const malformed = new EngineFrameDecoder();
    expect(malformed.receive(bytes("FINN_EVENT not-json\n"))).toEqual({
      kind: "fatal",
      message: "Finn's engine sent malformed desktop protocol JSON.",
    });

    const invalid = new EngineFrameDecoder();
    expect(invalid.receive(bytes('FINN_EVENT {"event":"confirmation","task_id":"task-1","id":"wrong","question":"No"}\n'))).toEqual({
      kind: "fatal",
      message: "Finn's engine sent an invalid desktop protocol event.",
    });
  });
});

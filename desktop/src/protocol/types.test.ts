import { describe, expect, it } from "vitest";
import { parseEngineEvent } from "./types";

describe("desktop protocol v6", () => {
  it("parses the provider catalog and provider-specific configuration lifecycle", () => {
    expect(parseEngineEvent({
      event: "ready",
      protocol: 6,
      version: "1.0.0",
      assistant_models: ["moonshotai/kimi-k3"],
      providers: ["openrouter", "local"],
    })).toEqual({
      event: "ready",
      protocol: 6,
      version: "1.0.0",
      assistant_models: ["moonshotai/kimi-k3"],
      providers: ["openrouter", "local"],
    });
    expect(parseEngineEvent({ event: "configuration_checking", provider: "local" }))
      .toEqual({ event: "configuration_checking", provider: "local" });
    expect(parseEngineEvent({
      event: "configured",
      provider: "local",
      model: "qwen3:8b",
      reasoning: "not_requested",
      privacy: "local_loopback",
      tools: true,
      vision: "not_declared",
    })).toEqual({
      event: "configured",
      provider: "local",
      model: "qwen3:8b",
      reasoning: "not_requested",
      privacy: "local_loopback",
      tools: true,
      vision: "not_declared",
    });
  });

  it("rejects crossed provider privacy, reasoning, and capability claims", () => {
    const local = {
      event: "configured",
      provider: "local",
      model: "qwen3:8b",
      reasoning: "not_requested",
      privacy: "local_loopback",
      tools: true,
      vision: "declared",
    };
    expect(parseEngineEvent({ ...local, privacy: "strict" })).toBeNull();
    expect(parseEngineEvent({ ...local, reasoning: "medium" })).toBeNull();
    expect(parseEngineEvent({ ...local, tools: false })).toBeNull();
    expect(parseEngineEvent({ ...local, vision: "detected" })).toBeNull();
    expect(parseEngineEvent({
      event: "ready",
      protocol: 6,
      version: "1.0.0",
      assistant_models: ["provider/model"],
      providers: ["local", "openrouter"],
    })).toBeNull();
  });

  it("parses sanitized step updates and strips unknown tool detail", () => {
    expect(parseEngineEvent({
      event: "step",
      task_id: "task-1",
      index: 2,
      kind: "write",
      title: "Save the weekly report",
      status: "completed",
      artifact: {
        effect: "created",
        path: "C:\\Users\\Finn\\Documents\\Weekly report.docx",
        name: "Weekly report.docx",
      },
      arguments: { path: "secret raw argument" },
      result: "secret raw result",
    })).toEqual({
      event: "step",
      task_id: "task-1",
      index: 2,
      kind: "write",
      title: "Save the weekly report",
      status: "completed",
      artifact: {
        effect: "created",
        path: "C:\\Users\\Finn\\Documents\\Weekly report.docx",
        name: "Weekly report.docx",
      },
    });
  });

  it("accepts sorted terminal receipt snapshots and their truncation marker", () => {
    expect(parseEngineEvent({
      event: "receipt",
      task_id: "task-1",
      status: "cancelled",
      truncated: false,
      steps: [
        { index: 1, kind: "read", title: "Inspect folder", status: "completed" },
        { index: 2, kind: "write", title: "Save report", status: "uncertain" },
        { index: 3, kind: "web", title: "Load reference", status: "cancelled" },
      ],
    })).toEqual({
      event: "receipt",
      task_id: "task-1",
      status: "cancelled",
      truncated: false,
      steps: [
        { index: 1, kind: "read", title: "Inspect folder", status: "completed" },
        { index: 2, kind: "write", title: "Save report", status: "uncertain" },
        { index: 3, kind: "web", title: "Load reference", status: "cancelled" },
      ],
    });

    const boundedSteps = Array.from({ length: 64 }, (_, index) => ({
      index: index + 1,
      kind: "system",
      title: `Action ${index + 1}`,
      status: "completed",
    }));
    expect(parseEngineEvent({
      event: "receipt",
      task_id: "task-2",
      status: "completed",
      truncated: true,
      steps: boundedSteps,
    })).toEqual({
      event: "receipt",
      task_id: "task-2",
      status: "completed",
      truncated: true,
      steps: boundedSteps,
    });
  });

  it("rejects unbounded, control-bearing, running, duplicated, and legacy receipt data", () => {
    const base = {
      event: "step",
      task_id: "task-1",
      index: 1,
      kind: "read",
      title: "Inspect document",
      status: "running",
    };

    expect(parseEngineEvent({ ...base, index: 65 })).toBeNull();
    expect(parseEngineEvent({ ...base, title: "x".repeat(161) })).toBeNull();
    expect(parseEngineEvent({ ...base, title: "Unsafe\nlabel" })).toBeNull();
    expect(parseEngineEvent({ ...base, title: "Unsafe\u0085label" })).toBeNull();
    expect(parseEngineEvent({ ...base, artifact: { effect: "saved", path: `C:\\${"x".repeat(4097)}` } })).toBeNull();
    expect(parseEngineEvent({ event: "tool", task_id: "task-1", name: "write_file", status: "complete" })).toBeNull();
    expect(parseEngineEvent({
      event: "receipt",
      task_id: "task-1",
      status: "completed",
      truncated: false,
      steps: [{ index: 1, kind: "read", title: "Inspect document", status: "running" }],
    })).toBeNull();
    expect(parseEngineEvent({
      event: "receipt",
      task_id: "task-1",
      status: "failed",
      truncated: false,
      steps: [
        { index: 2, kind: "read", title: "Second", status: "completed" },
        { index: 2, kind: "write", title: "Duplicate", status: "failed" },
      ],
    })).toBeNull();
    expect(parseEngineEvent({
      event: "receipt",
      task_id: "task-1",
      status: "completed",
      truncated: true,
      steps: [{ index: 1, kind: "read", title: "Inspect document", status: "completed" }],
    })).toBeNull();
    expect(parseEngineEvent({
      event: "receipt",
      task_id: "task-1",
      status: "completed",
      steps: [],
    })).toBeNull();
  });
});

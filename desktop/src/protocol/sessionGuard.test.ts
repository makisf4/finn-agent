import { describe, expect, it } from "vitest";
import { DesktopSessionGuard } from "./sessionGuard";

describe("DesktopSessionGuard", () => {
  it("rejects stale task events and stale confirmation identifiers", () => {
    const guard = new DesktopSessionGuard();
    guard.beginTask("current");

    expect(guard.accept({
      event: "delta",
      task_id: "old-task",
      text: "stale answer",
    })).toBe(false);

    expect(guard.accept({
      event: "confirmation",
      task_id: "old-task",
      id: 1,
      question: "Replace the old file?",
    })).toBe(false);
    expect(guard.pendingConfirmation).toBeNull();

    expect(guard.accept({
      event: "confirmation",
      task_id: "current",
      id: 4,
      question: "Replace report.docx?",
    })).toBe(true);
    expect(guard.confirmationCommand(3, true)).toBeNull();
    expect(guard.confirmationCommand(4, false)).toEqual({
      command: "confirm",
      task_id: "current",
      id: 4,
      approved: false,
    });
    expect(guard.confirmationCommand(4, true)).toBeNull();
  });

  it("clears pending approval on cancellation, completion, and reset", () => {
    const guard = new DesktopSessionGuard();
    guard.beginTask("task-2");
    guard.accept({
      event: "confirmation",
      task_id: "task-2",
      id: 7,
      question: "Move this item to the Recycle Bin?",
    });

    expect(guard.cancelCommand()).toEqual({ command: "cancel", id: "task-2" });
    expect(guard.pendingConfirmation).toBeNull();
    guard.finishTask("task-2");
    expect(guard.activeTaskId).toBeNull();

    guard.beginTask("task-3");
    guard.reset();
    expect(guard.activeTaskId).toBeNull();
    expect(guard.pendingConfirmation).toBeNull();
  });

  it("keeps cancellation terminal despite buffered nonterminal events", () => {
    const guard = new DesktopSessionGuard();
    guard.beginTask("task-cancel");
    guard.accept({
      event: "confirmation",
      task_id: "task-cancel",
      id: 8,
      question: "Replace report.docx?",
    });

    expect(guard.cancelCommand()).toEqual({ command: "cancel", id: "task-cancel" });
    expect(guard.cancellationPending).toBe(true);
    expect(guard.cancelCommand()).toBeNull();
    expect(guard.confirmationCommand(8, true)).toBeNull();
    expect(guard.accept({
      event: "activity",
      task_id: "task-cancel",
      text: "Writing",
    })).toBe(false);
    expect(guard.accept({
      event: "step",
      task_id: "task-cancel",
      index: 1,
      kind: "write",
      title: "Write file",
      status: "running",
    })).toBe(false);
    expect(guard.accept({
      event: "confirmation",
      task_id: "task-cancel",
      id: 9,
      question: "Try another write?",
    })).toBe(false);
    expect(guard.pendingConfirmation).toBeNull();

    expect(guard.accept({
      event: "step",
      task_id: "task-cancel",
      index: 1,
      kind: "write",
      title: "Write file",
      status: "uncertain",
    })).toBe(true);
    expect(guard.accept({
      event: "receipt",
      task_id: "task-cancel",
      status: "cancelled",
      steps: [{ index: 1, kind: "write", title: "Write file", status: "uncertain" }],
      truncated: false,
    })).toBe(true);

    expect(guard.accept({
      event: "cancelled",
      task_id: "task-cancel",
      message: "Stopped",
    })).toBe(true);
    guard.finishTask("task-cancel");
    expect(guard.cancellationPending).toBe(false);
  });

  it("requires one matching final action receipt before a task outcome", () => {
    const guard = new DesktopSessionGuard();
    guard.beginTask("missing");
    expect(guard.accept({
      event: "result",
      task_id: "missing",
      answer: "Done",
      model: "provider/model",
      tokens: 1,
      elapsed_ms: 1,
      tool_calls: 0,
      tool_errors: 0,
    })).toBe(false);
    expect(guard.takeProtocolViolation()).toBe("Finn ended a task without a final action receipt.");

    guard.beginTask("mismatch");
    expect(guard.accept({
      event: "receipt",
      task_id: "mismatch",
      status: "failed",
      steps: [],
      truncated: false,
    })).toBe(true);
    expect(guard.activeTaskId).toBe("mismatch");
    expect(guard.accept({
      event: "result",
      task_id: "mismatch",
      answer: "Done",
      model: "provider/model",
      tokens: 1,
      elapsed_ms: 1,
      tool_calls: 0,
      tool_errors: 0,
    })).toBe(false);
    expect(guard.takeProtocolViolation()).toBe("Finn's action receipt did not match the completed task outcome.");

    guard.beginTask("complete");
    expect(guard.accept({
      event: "receipt",
      task_id: "complete",
      status: "completed",
      steps: [],
      truncated: false,
    })).toBe(true);
    expect(guard.accept({
      event: "result",
      task_id: "complete",
      answer: "Done",
      model: "provider/model",
      tokens: 1,
      elapsed_ms: 1,
      tool_calls: 0,
      tool_errors: 0,
    })).toBe(true);
  });
});

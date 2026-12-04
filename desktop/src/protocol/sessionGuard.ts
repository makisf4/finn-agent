import type { EngineCommand, EngineEvent, PendingConfirmation } from "./types";

/** Correlates engine events and user decisions with exactly one active task. */
export class DesktopSessionGuard {
  private activeTask: string | null = null;
  private pending: PendingConfirmation | null = null;
  private cancellingTask: string | null = null;
  private terminalReceipt: "completed" | "failed" | "cancelled" | null = null;
  private protocolViolation: string | null = null;

  get activeTaskId(): string | null {
    return this.activeTask;
  }

  get pendingConfirmation(): PendingConfirmation | null {
    return this.pending;
  }

  get cancellationPending(): boolean {
    return this.activeTask !== null && this.cancellingTask === this.activeTask;
  }

  takeProtocolViolation(): string | null {
    const message = this.protocolViolation;
    this.protocolViolation = null;
    return message;
  }

  beginTask(taskId: string): void {
    this.activeTask = taskId;
    this.pending = null;
    this.cancellingTask = null;
    this.terminalReceipt = null;
    this.protocolViolation = null;
  }

  accept(event: EngineEvent): boolean {
    if ("task_id" in event && event.task_id !== undefined && event.task_id !== this.activeTask) {
      return false;
    }
    if (this.cancellationPending &&
        (isNonterminalTaskEvent(event) || (event.event === "step" && event.status === "running"))) {
      return false;
    }
    if (this.terminalReceipt && isTaskProgressEvent(event)) {
      this.protocolViolation = "Finn sent task activity after its final action receipt.";
      return false;
    }
    if (event.event === "receipt") {
      if (this.terminalReceipt) {
        this.protocolViolation = "Finn sent more than one final action receipt.";
        return false;
      }
      this.terminalReceipt = event.status;
    }
    const expectedReceipt = this.activeTask ? terminalReceiptFor(event) : null;
    if (expectedReceipt && this.terminalReceipt !== expectedReceipt) {
      this.protocolViolation = this.terminalReceipt
        ? `Finn's action receipt did not match the ${expectedReceipt} task outcome.`
        : "Finn ended a task without a final action receipt.";
      return false;
    }
    if (event.event === "confirmation") {
      if (event.task_id !== this.activeTask) return false;
      this.pending = event;
    }
    return true;
  }

  confirmationCommand(id: number, approved: boolean): EngineCommand | null {
    if (this.cancellationPending) return null;
    const pending = this.pending;
    if (!pending || pending.task_id !== this.activeTask || pending.id !== id) return null;
    this.pending = null;
    return {
      command: "confirm",
      task_id: pending.task_id,
      id: pending.id,
      approved,
    };
  }

  cancelCommand(): EngineCommand | null {
    if (!this.activeTask || this.cancellationPending) return null;
    const command: EngineCommand = { command: "cancel", id: this.activeTask };
    this.pending = null;
    this.cancellingTask = this.activeTask;
    return command;
  }

  finishTask(taskId: string): void {
    if (this.activeTask !== taskId) return;
    this.activeTask = null;
    this.pending = null;
    this.cancellingTask = null;
    this.terminalReceipt = null;
    this.protocolViolation = null;
  }

  reset(): void {
    this.activeTask = null;
    this.pending = null;
    this.cancellingTask = null;
    this.terminalReceipt = null;
    this.protocolViolation = null;
  }
}

function isNonterminalTaskEvent(event: EngineEvent): boolean {
  return event.event === "started" || event.event === "activity" || event.event === "delta" ||
    event.event === "confirmation" || event.event === "notice";
}

function isTaskProgressEvent(event: EngineEvent): boolean {
  return event.event === "started" || event.event === "activity" || event.event === "delta" ||
    event.event === "step" || event.event === "confirmation";
}

function terminalReceiptFor(event: EngineEvent): "completed" | "failed" | "cancelled" | null {
  switch (event.event) {
    case "result": return "completed";
    case "failed": return "failed";
    case "cancelled": return "cancelled";
    default: return null;
  }
}

import type { EngineTransport } from "./transport";
import { FRAME_PREFIX, PROTOCOL_VERSION, type EngineCommand } from "./types";

type PendingMockConfirmation = { taskId: string; id: number };

/**
 * UI-only transport. It never reads credentials, starts a process, opens a
 * socket, or calls a provider. Replace it with the private-pipe transport when
 * the portable engine bundle is available.
 */
export class MockEngineTransport implements EngineTransport {
  private onData: ((chunk: Uint8Array) => void) | null = null;
  private timers = new Set<ReturnType<typeof setTimeout>>();
  private activeTask: string | null = null;
  private pending: PendingMockConfirmation | null = null;
  private stopped = true;

  async start(onData: (chunk: Uint8Array) => void): Promise<void> {
    this.onData = onData;
    this.stopped = false;
    queueMicrotask(() => this.emit({
      event: "ready",
      protocol: PROTOCOL_VERSION,
      version: "windows-ui-prototype",
      providers: ["openrouter", "local"],
      assistant_models: [
        "moonshotai/kimi-k3",
        "openai/gpt-5.6-terra",
        "openai/gpt-5.5",
        "deepseek/deepseek-v4.1-flash",
        "z-ai/glm-5.3-flash",
      ],
    }));
  }

  async send(command: EngineCommand): Promise<void> {
    if (this.stopped) throw new Error("The prototype engine is stopped.");
    switch (command.command) {
      case "configure":
        this.emit({ event: "configuration_checking", provider: command.provider });
        this.emit(command.provider === "openrouter"
          ? {
              event: "configured",
              provider: "openrouter",
              model: command.model,
              reasoning: command.reasoning,
              privacy: "strict",
              tools: true,
              vision: "declared",
            }
          : {
              event: "configured",
              provider: "local",
              model: command.model,
              reasoning: "not_requested",
              privacy: "local_loopback",
              tools: true,
              vision: command.vision ? "declared" : "not_declared",
            });
        break;
      case "task":
        this.startTask(command.id, command.text);
        break;
      case "cancel":
        if (this.activeTask === command.id) {
          const taskId = command.id;
          this.clearWork();
          this.emit({
            event: "step",
            task_id: taskId,
            index: 1,
            kind: "other",
            title: "Previewing task flow",
            status: "cancelled",
          });
          this.emit({
            event: "receipt",
            task_id: taskId,
            status: "cancelled",
            steps: [{ index: 1, kind: "other", title: "Previewing task flow", status: "cancelled" }],
            truncated: false,
          });
          this.emit({
            event: "cancelled",
            task_id: taskId,
            message: "Prototype task stopped. No files were changed.",
          });
        }
        break;
      case "confirm":
        if (this.pending?.taskId === command.task_id && this.pending.id === command.id) {
          const taskId = command.task_id;
          this.pending = null;
          this.complete(taskId, command.approved
            ? "The prototype recorded your approval. No file was changed."
            : "Declined. The prototype left the existing file unchanged.");
        }
        break;
      case "reset":
        this.clearWork();
        this.emit({ event: "reset" });
        break;
      case "shutdown":
        await this.stop();
        break;
    }
  }

  async stop(): Promise<void> {
    this.clearWork();
    this.stopped = true;
    this.onData = null;
  }

  private startTask(taskId: string, text: string): void {
    if (this.activeTask) return;
    this.activeTask = taskId;
    this.emit({ event: "started", task_id: taskId });
    this.emit({
      event: "step",
      task_id: taskId,
      index: 1,
      kind: "other",
      title: "Previewing task flow",
      status: "running",
    });
    this.after(100, () => this.emit({
      event: "activity",
      task_id: taskId,
      text: "Previewing the desktop workflow…",
    }));

    if (/replace|overwrite/i.test(text)) {
      this.after(350, () => {
        if (this.activeTask !== taskId) return;
        this.pending = { taskId, id: 1 };
        this.emit({
          event: "confirmation",
          task_id: taskId,
          id: 1,
          question: "Replace the existing prototype report?",
        });
      });
      return;
    }

    const response = "This is a local UI preview. The native engine is not connected, so Finn did not access your files or contact a model provider.";
    const split = Math.ceil(response.length / 3);
    [response.slice(0, split), response.slice(split, split * 2), response.slice(split * 2)]
      .forEach((part, index) => this.after(250 + index * 180, () => this.emit({
        event: "delta",
        task_id: taskId,
        text: part,
      })));
    this.after(850, () => this.complete(taskId, response));
  }

  private complete(taskId: string, answer: string): void {
    if (this.activeTask !== taskId) return;
    this.clearTimers();
    this.activeTask = null;
    this.pending = null;
    const completedStep = {
      index: 1,
      kind: "other",
      title: "Previewing task flow",
      status: "completed",
    } as const;
    this.emit({ event: "step", task_id: taskId, ...completedStep });
    this.emit({
      event: "receipt",
      task_id: taskId,
      status: "completed",
      steps: [completedStep],
      truncated: false,
    });
    this.emit({
      event: "result",
      task_id: taskId,
      answer,
      model: "prototype/mock",
      tokens: 0,
      elapsed_ms: 850,
      tool_calls: 1,
      tool_errors: 0,
    });
  }

  private emit(event: object): void {
    if (this.stopped || !this.onData) return;
    const frame = new TextEncoder().encode(`${FRAME_PREFIX}${JSON.stringify(event)}\n`);
    this.onData(frame);
  }

  private after(delay: number, action: () => void): void {
    const timer = setTimeout(() => {
      this.timers.delete(timer);
      if (!this.stopped) action();
    }, delay);
    this.timers.add(timer);
  }

  private clearTimers(): void {
    for (const timer of this.timers) clearTimeout(timer);
    this.timers.clear();
  }

  private clearWork(): void {
    this.clearTimers();
    this.activeTask = null;
    this.pending = null;
  }
}

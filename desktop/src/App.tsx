import { useCallback, useEffect, useMemo, useReducer, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { pickTaskPaths, type PickerKind } from "./nativeTaskPaths";
import { FinnProtocolClient } from "./protocol/client";
import { createEngineTransport } from "./protocol/createTransport";
import { DesktopSessionGuard } from "./protocol/sessionGuard";
import { supportsSecureCredentials } from "./protocol/transport";
import type { ActionStep, EngineCommand, EngineEvent, PendingConfirmation } from "./protocol/types";
import {
  MAX_TASK_PATHS,
  addTaskPaths,
  composeTaskText,
  taskPathName,
  taskTextFitsLimit,
  type TaskPathKind,
  type TaskPathReference,
} from "./taskPaths";
import {
  createSettingsState,
  applyActionStep,
  actionStatusLabel,
  artifactEffectLabel,
  configurationMatches,
  formatDuration,
  phaseStatus,
  presentModel,
  providerLabel,
  receiptFromResult,
  reconcileActionReceipt,
  selectedModel,
  settleRunningSteps,
  settingsReducer,
  type ReasoningLevel,
  type TaskPhase,
  type TaskReceipt,
} from "./uiState";

type ChatMessage = {
  id: string;
  taskId?: string;
  role: "user" | "assistant";
  text: string;
  receipt?: TaskReceipt;
  paths?: TaskPathReference[];
  steps?: ActionStep[];
  actionReceiptStatus?: "completed" | "failed" | "cancelled";
  timelineTruncated?: boolean;
  service?: string;
};

const STARTERS = [
  ["Find a document", "Find PDF files in my Downloads folder."],
  ["Create a report", "Create a DOCX report in my Documents folder titled Weekly Review."],
  ["Inspect my PC", "Tell me this PC's CPU, memory, and available disk space."],
] as const;

const DEFAULT_MODEL = "moonshotai/kimi-k3";
const DEFAULT_LOCAL_BASE_URL = "http://127.0.0.1:11434/v1";

const REASONING_HELP = {
  low: "Fastest for simple, direct tasks.",
  medium: "A balanced default for everyday work.",
  high: "More analysis for multi-step tasks.",
  xhigh: "Extended analysis for difficult work.",
  max: "Maximum analysis; expect longer responses.",
} as const;

function TaskPathChips({
  references,
  onRemove,
}: {
  references: readonly TaskPathReference[];
  onRemove?: (path: string) => void;
}) {
  return (
    <ul className={`task-paths${onRemove ? " editable" : ""}`} aria-label="Selected local paths">
      {references.map((reference) => {
        const name = taskPathName(reference.path);
        const kind = reference.kind === "unknown" ? "file or folder" : reference.kind;
        return (
          <li key={reference.path} title={reference.path} aria-label={`${kind}: ${reference.path}`}>
            <span className="path-kind" aria-hidden="true">{reference.kind === "folder" ? "▰" : "▱"}</span>
            <span className="path-label">{onRemove ? name : reference.path}</span>
            {onRemove && (
              <button type="button" onClick={() => onRemove(reference.path)} aria-label={`Remove ${name}`}>×</button>
            )}
          </li>
        );
      })}
    </ul>
  );
}

function pointFallsWithin(element: HTMLElement | null, x: number, y: number): boolean {
  if (!element) return false;
  const scale = window.devicePixelRatio || 1;
  const pointX = x / scale;
  const pointY = y / scale;
  const bounds = element.getBoundingClientRect();
  return pointX >= bounds.left && pointX <= bounds.right && pointY >= bounds.top && pointY <= bounds.bottom;
}

function TaskReceiptView({ receipt, service }: { receipt: TaskReceipt; service: string }) {
  const model = receipt.model
    ? service === "Local OpenAI-compatible"
      ? { name: receipt.model, family: "Local model" }
      : presentModel(receipt.model)
    : null;
  const statusLabel = receipt.status === "finished"
    ? "Finished"
    : receipt.status === "finished_with_issues"
      ? "Finished with issues"
      : receipt.status === "stopped"
        ? "Stopped"
        : "Incomplete";

  return (
    <aside className={`task-receipt receipt-${receipt.status}`} aria-label="Task receipt">
      <div className="receipt-heading">
        <span aria-hidden="true">{receipt.status === "finished" ? "•" : receipt.status === "stopped" ? "■" : "!"}</span>
        <strong>{statusLabel}</strong>
      </div>
      {(model || receipt.elapsedMs !== undefined || receipt.toolCalls !== undefined || receipt.tokens !== undefined) && (
        <dl>
          {model && <><div><dt>Model</dt><dd>{model.name}</dd></div><div><dt>Model family</dt><dd>{model.family}</dd></div><div><dt>Service</dt><dd>{service}</dd></div></>}
          {receipt.elapsedMs !== undefined && <div><dt>Time</dt><dd>{formatDuration(receipt.elapsedMs)}</dd></div>}
          {receipt.toolCalls !== undefined && <div><dt>Actions</dt><dd>{receipt.toolCalls}</dd></div>}
          {receipt.tokens !== undefined && <div><dt>Tokens</dt><dd>{receipt.tokens.toLocaleString()}</dd></div>}
        </dl>
      )}
      {receipt.toolErrors !== undefined && receipt.toolErrors > 0 && (
        <p className="receipt-warning">{receipt.toolErrors} action {receipt.toolErrors === 1 ? "issue was" : "issues were"} reported.</p>
      )}
    </aside>
  );
}

const ACTION_KIND_ICONS: Record<ActionStep["kind"], string> = {
  read: "↳",
  write: "✎",
  mail: "✉",
  web: "◎",
  system: "◇",
  delegate: "⇢",
  other: "•",
};

function ActionTimeline({
  steps,
  receiptStatus,
  truncated = false,
}: {
  steps: readonly ActionStep[];
  receiptStatus?: "completed" | "failed" | "cancelled";
  truncated?: boolean;
}) {
  if (steps.length === 0 && !truncated) return null;
  return (
    <section className="action-timeline" aria-label="Action timeline">
      <div className="timeline-heading">
        <strong>{receiptStatus ? "Action receipt" : "Actions"}</strong>
        <span>{steps.length}{truncated ? "+" : ""}</span>
      </div>
      {steps.length > 0 && (
        <ol>
          {steps.map((step) => (
            <li key={step.index} className={`action-step step-${step.status}`}>
              <span className="step-icon" aria-hidden="true">{ACTION_KIND_ICONS[step.kind]}</span>
              <div className="step-body">
                <div className="step-summary">
                  <span>{step.title}</span>
                  <strong>{actionStatusLabel(step.status)}</strong>
                </div>
                {step.artifact && (
                  <div className="artifact" title={step.artifact.path}>
                    <span>{artifactEffectLabel(step.artifact.effect, step.status)}</span>
                    <code>{step.artifact.path}</code>
                  </div>
                )}
              </div>
            </li>
          ))}
        </ol>
      )}
      {truncated && (
        <p className="timeline-truncated">Additional actions were performed but omitted from this bounded receipt.</p>
      )}
      <p className="timeline-note">Statuses describe action execution. They do not by themselves confirm the overall task result.</p>
    </section>
  );
}

const FOCUSABLE = [
  "button:not([disabled])",
  "input:not([disabled])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "[href]",
  "[tabindex]:not([tabindex='-1'])",
].join(",");

function trapTabKey(event: globalThis.KeyboardEvent, container: HTMLElement): void {
  if (event.key !== "Tab") return;
  const focusable = Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE))
    .filter((element) => !element.hidden && element.getAttribute("aria-hidden") !== "true");
  if (focusable.length === 0) {
    event.preventDefault();
    container.focus();
    return;
  }
  const first = focusable[0];
  const last = focusable[focusable.length - 1];
  if (event.shiftKey && (document.activeElement === first || !container.contains(document.activeElement))) {
    event.preventDefault();
    last.focus();
  } else if (!event.shiftKey && (document.activeElement === last || !container.contains(document.activeElement))) {
    event.preventDefault();
    first.focus();
  }
}

function isReasoningLevel(value: string): value is ReasoningLevel {
  return value === "low" || value === "medium" || value === "high" || value === "xhigh" || value === "max";
}

function restoreFocus(preferred: HTMLElement | null, fallbacks: Array<HTMLElement | null>): void {
  window.setTimeout(() => {
    for (const element of [preferred, ...fallbacks]) {
      if (element?.isConnected && element.matches(FOCUSABLE) && !element.closest("[inert]") &&
          !("disabled" in element && element.disabled)) {
        element.focus();
        return;
      }
    }
  }, 0);
}

export function App() {
  const transport = useMemo(() => createEngineTransport(), []);
  const nativeTransport = supportsSecureCredentials(transport) ? transport : null;
  const nativeRuntime = nativeTransport !== null;
  const client = useMemo(() => new FinnProtocolClient(transport), [transport]);
  const guard = useMemo(() => new DesktopSessionGuard(), []);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [prompt, setPrompt] = useState("");
  const [activity, setActivity] = useState(
    nativeRuntime ? "Starting Finn…" : "Starting UI preview…",
  );
  const [connected, setConnected] = useState(false);
  const [busy, setBusy] = useState(false);
  const [taskPhase, setTaskPhase] = useState<TaskPhase>("idle");
  const [settingsOpen, setSettingsOpen] = useState(true);
  const [approval, setApproval] = useState<PendingConfirmation | null>(null);
  const [decisionPending, setDecisionPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [settings, dispatchSettings] = useReducer(
    settingsReducer,
    createSettingsState(DEFAULT_MODEL, "medium"),
  );
  const [assistantModels, setAssistantModels] = useState([DEFAULT_MODEL]);
  const [engineVersion, setEngineVersion] = useState("starting");
  const [apiKey, setApiKey] = useState("");
  const [hasSavedKey, setHasSavedKey] = useState(false);
  const [checkingCredentials, setCheckingCredentials] = useState(nativeRuntime);
  const [engineReady, setEngineReady] = useState(false);
  const [restartingEngine, setRestartingEngine] = useState(false);
  const [configurationChecking, setConfigurationChecking] = useState(false);
  const [taskPaths, setTaskPaths] = useState<TaskPathReference[]>([]);
  const [pathFeedback, setPathFeedback] = useState<{ tone: "status" | "error"; text: string } | null>(null);
  const [pickingPaths, setPickingPaths] = useState<PickerKind | null>(null);
  const [draggingPaths, setDraggingPaths] = useState(false);
  const transcriptRef = useRef<HTMLDivElement>(null);
  const declineRef = useRef<HTMLButtonElement>(null);
  const approvalDialogRef = useRef<HTMLElement>(null);
  const settingsDialogRef = useRef<HTMLFormElement>(null);
  const settingsTriggerRef = useRef<HTMLButtonElement>(null);
  const composerRef = useRef<HTMLTextAreaElement>(null);
  const composerDropRef = useRef<HTMLDivElement>(null);
  const stopRef = useRef<HTMLButtonElement>(null);
  const settingsReturnFocusRef = useRef<HTMLElement | null>(null);
  const approvalReturnFocusRef = useRef<HTMLElement | null>(null);
  const connectedRef = useRef(false);
  const taskPathsRef = useRef<TaskPathReference[]>([]);
  const activeTimelineRef = useRef<{ taskId: string; steps: ActionStep[] } | null>(null);
  const pendingConfigurationRef = useRef<Extract<EngineCommand, { command: "configure" }> | null>(null);
  const pendingOpenRouterKeyRef = useRef(false);
  const appliedModelId = selectedModel(settings.applied);
  const draftModelId = selectedModel(settings.draft);
  const selectedAppliedModel = useMemo(
    () => settings.applied.provider === "openrouter"
      ? presentModel(appliedModelId)
      : { family: "Local model", name: appliedModelId },
    [appliedModelId, settings.applied.provider],
  );
  const selectedDraftModel = useMemo(
    () => settings.draft.provider === "openrouter"
      ? presentModel(draftModelId)
      : { family: "Local model", name: draftModelId },
    [draftModelId, settings.draft.provider],
  );

  const addSelectedPaths = useCallback((paths: readonly string[], kind: TaskPathKind) => {
    const result = addTaskPaths(taskPathsRef.current, paths, kind);
    taskPathsRef.current = result.references;
    setTaskPaths(result.references);

    if (result.rejected > 0 || result.overflow > 0) {
      const reasons = [
        result.rejected > 0 ? `${result.rejected} invalid path${result.rejected === 1 ? " was" : "s were"} rejected` : null,
        result.overflow > 0 ? `only ${MAX_TASK_PATHS} paths can be selected` : null,
      ].filter(Boolean).join("; ");
      setPathFeedback({ tone: "error", text: `Some paths were not added: ${reasons}.` });
    } else if (result.duplicates > 0 && result.added === 0) {
      setPathFeedback({ tone: "status", text: "That path is already selected." });
    } else if (result.added > 0) {
      setPathFeedback({
        tone: "status",
        text: `${result.added} ${result.added === 1 ? "path" : "paths"} added.`,
      });
    }

    window.setTimeout(() => composerRef.current?.focus(), 0);
  }, []);

  const handleEngineClose = useCallback(() => {
    const interruptedTaskId = guard.activeTaskId;
    guard.reset();
    if (interruptedTaskId) {
      setMessages((current) => current.map((message) =>
        message.role === "assistant" && message.taskId === interruptedTaskId
          ? {
              ...message,
              text: "Finn's engine stopped before this task finished.",
              receipt: { status: "incomplete" },
              steps: settleRunningSteps(message.steps ?? []),
            }
          : message,
      ));
    }
    activeTimelineRef.current = null;
    setApproval(null);
    setBusy(false);
    setTaskPhase("idle");
    connectedRef.current = false;
    setConnected(false);
    setEngineReady(false);
    setConfigurationChecking(false);
    pendingConfigurationRef.current = null;
    pendingOpenRouterKeyRef.current = false;
    setActivity(nativeRuntime ? "Finn engine stopped" : "Prototype engine stopped");
    if (nativeRuntime) {
      setError("Finn's engine stopped. Restart it from setup to continue.");
      setSettingsOpen(true);
    }
  }, [guard, nativeRuntime]);

  useEffect(() => {
    let active = true;
    const unsubscribe = client.subscribe((event) => handleEvent(event));
    void client.start(handleEngineClose, handleProtocolFailure).catch((cause: unknown) => {
      if (!active) return;
      setError(cause instanceof Error ? cause.message : "Could not start Finn's engine.");
    });
    if (nativeTransport) {
      void nativeTransport.credentialStatus().then((status) => {
        if (active) setHasSavedKey(status.hasSavedKey);
      }).catch((cause: unknown) => {
        if (active) {
          setError(cause instanceof Error ? cause.message : "Could not check the saved API key.");
        }
      }).finally(() => {
        if (active) setCheckingCredentials(false);
      });
    } else {
      setCheckingCredentials(false);
    }
    return () => {
      active = false;
      unsubscribe();
      guard.reset();
      void client.stop();
    };
  }, [client, guard, handleEngineClose, nativeTransport]);

  useEffect(() => {
    if (!nativeRuntime || !connected || busy || settingsOpen || approval) {
      setDraggingPaths(false);
      return;
    }

    let disposed = false;
    let unlisten: (() => void | Promise<void>) | undefined;
    void getCurrentWebview().onDragDropEvent((event) => {
      if (disposed) return;
      const payload = event.payload;
      if (payload.type === "leave") {
        setDraggingPaths(false);
        return;
      }
      const overComposer = pointFallsWithin(
        composerDropRef.current,
        payload.position.x,
        payload.position.y,
      );
      if (payload.type === "enter" || payload.type === "over") {
        setDraggingPaths(overComposer);
        return;
      }
      setDraggingPaths(false);
      if (overComposer) addSelectedPaths(payload.paths, "unknown");
    }).then((cleanup) => {
      if (disposed) void cleanup();
      else unlisten = cleanup;
    }).catch((cause: unknown) => {
      if (!disposed) {
        setPathFeedback({
          tone: "error",
          text: cause instanceof Error ? cause.message : "File drag and drop is unavailable.",
        });
      }
    });

    return () => {
      disposed = true;
      if (unlisten) void unlisten();
    };
  }, [addSelectedPaths, approval, busy, connected, nativeRuntime, settingsOpen]);

  useEffect(() => {
    transcriptRef.current?.scrollTo({ top: transcriptRef.current.scrollHeight, behavior: "smooth" });
  }, [messages]);

  useEffect(() => {
    if (!settingsOpen || approval) return;
    const dialog = settingsDialogRef.current;
    if (!dialog) return;
    settingsReturnFocusRef.current ??= document.activeElement instanceof HTMLElement
      ? document.activeElement
      : null;
    window.queueMicrotask(() => {
      const first = dialog.querySelector<HTMLElement>(FOCUSABLE);
      (first ?? dialog).focus();
    });
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape" && connectedRef.current) {
        event.preventDefault();
        closeSettings();
        return;
      }
      trapTabKey(event, dialog);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      const previous = settingsReturnFocusRef.current;
      settingsReturnFocusRef.current = null;
      restoreFocus(previous, [composerRef.current, settingsTriggerRef.current]);
    };
  }, [approval, settingsOpen]);

  useEffect(() => {
    if (!approval) return;
    const dialog = approvalDialogRef.current;
    if (!dialog) return;
    approvalReturnFocusRef.current = document.activeElement instanceof HTMLElement
      ? document.activeElement
      : null;
    window.queueMicrotask(() => declineRef.current?.focus());
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape" && guard.pendingConfirmation?.id === approval.id) {
        event.preventDefault();
        void decide(approval.id, false);
        return;
      }
      trapTabKey(event, dialog);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      const previous = approvalReturnFocusRef.current;
      approvalReturnFocusRef.current = null;
      restoreFocus(previous, [stopRef.current, composerRef.current]);
    };
  }, [approval, guard]);

  function handleEvent(event: EngineEvent): void {
    if (!guard.accept(event)) {
      const violation = guard.takeProtocolViolation();
      if (violation) markEngineUnhealthy(violation, guard.activeTaskId ?? undefined);
      return;
    }
    switch (event.event) {
      case "ready":
        setEngineVersion(event.version);
        setAssistantModels(event.assistant_models);
        dispatchSettings({
          type: "providers_ready",
          models: event.assistant_models,
          providers: event.providers,
        });
        setEngineReady(true);
        setActivity(nativeRuntime ? "Engine ready" : "UI preview ready");
        break;
      case "configuration_checking":
        if (pendingConfigurationRef.current?.provider !== event.provider) {
          markEngineUnhealthy("Finn checked an unexpected provider configuration.");
          break;
        }
        setConfigurationChecking(true);
        setActivity(event.provider === "local"
          ? "Checking the local model…"
          : "Checking OpenRouter privacy routing…");
        break;
      case "configured":
        if (!pendingConfigurationRef.current ||
            !configurationMatches(pendingConfigurationRef.current, event)) {
          markEngineUnhealthy("Finn confirmed an unexpected provider configuration.");
          break;
        }
        if ((event.provider === "openrouter" && !isReasoningLevel(event.reasoning)) ||
            (event.provider === "local" && event.reasoning !== "not_requested")) {
          markEngineUnhealthy("Finn returned an invalid reasoning setting.");
          break;
        }
        pendingConfigurationRef.current = null;
        if (event.provider === "openrouter" && nativeTransport && pendingOpenRouterKeyRef.current) {
          pendingOpenRouterKeyRef.current = false;
          setActivity("Saving the verified OpenRouter key…");
          void nativeTransport.commitOpenRouterKey().then((status) => {
            if (!status.hasSavedKey) throw new Error("The verified OpenRouter key was not saved.");
            setHasSavedKey(true);
            finishConfiguration(event);
          }).catch((cause: unknown) => {
            markEngineUnhealthy(cause instanceof Error
              ? cause.message
              : "Could not save the verified OpenRouter key.");
          });
        } else {
          finishConfiguration(event);
        }
        break;
      case "started":
        setActivity("Thinking…");
        setTaskPhase("thinking");
        break;
      case "activity":
        setActivity(event.text);
        setTaskPhase("working");
        break;
      case "delta":
        updateAnswer(event.task_id, (current) => current + event.text);
        break;
      case "step":
        if (!updateActionStep(event.task_id, event)) {
          markEngineUnhealthy("Finn returned an inconsistent action update.", event.task_id);
          break;
        }
        setActivity(event.title);
        setTaskPhase("working");
        break;
      case "receipt":
        if (!updateActionReceipt(event.task_id, event.status, event.steps, event.truncated)) {
          markEngineUnhealthy("Finn returned an inconsistent action receipt.", event.task_id);
          break;
        }
        setActivity("Preparing the final response…");
        break;
      case "confirmation":
        setApproval(event);
        setActivity("Waiting for your decision");
        setTaskPhase("review");
        break;
      case "result":
        updateAnswer(event.task_id, () => event.answer, receiptFromResult(event), true);
        finishTask(event.task_id);
        break;
      case "cancelled":
        updateAnswer(event.task_id, () => event.message, {
          status: "stopped",
        }, true);
        finishTask(event.task_id);
        break;
      case "failed": {
        const taskId = event.task_id ?? guard.activeTaskId;
        if (taskId) updateAnswer(taskId, () => event.message, { status: "incomplete" }, true);
        setError(event.message);
        if (taskId) finishTask(taskId);
        break;
      }
      case "error":
        setConfigurationChecking(false);
        pendingConfigurationRef.current = null;
        if (pendingOpenRouterKeyRef.current && nativeTransport) {
          pendingOpenRouterKeyRef.current = false;
          void nativeTransport.discardOpenRouterKeyCandidate();
        }
        if (guard.activeTaskId) {
          updateAnswer(guard.activeTaskId, () => event.message, { status: "incomplete" }, true);
        }
        setError(event.message);
        if (guard.activeTaskId) finishTask(guard.activeTaskId);
        break;
      case "notice":
        setActivity(event.message);
        break;
      case "reset":
        setActivity(connectedRef.current
          ? (nativeRuntime ? "Ready" : "Ready — local prototype")
          : (nativeRuntime ? "Engine ready" : "UI preview ready"));
        break;
    }
  }

  function updateAnswer(
    taskId: string,
    update: (current: string) => string,
    receipt?: TaskReceipt,
    settleTimeline = false,
  ): void {
    if (settleTimeline && activeTimelineRef.current?.taskId === taskId) {
      activeTimelineRef.current = {
        taskId,
        steps: settleRunningSteps(activeTimelineRef.current.steps),
      };
    }
    setMessages((current) => current.map((message) =>
      message.role === "assistant" && message.taskId === taskId
        ? {
            ...message,
            text: update(message.text),
            ...(receipt ? { receipt } : {}),
            ...(settleTimeline ? { steps: settleRunningSteps(message.steps ?? []) } : {}),
          }
        : message,
    ));
  }

  function updateActionStep(taskId: string, step: ActionStep): boolean {
    const active = activeTimelineRef.current;
    if (!active || active.taskId !== taskId) return false;
    const steps = applyActionStep(active.steps, step);
    if (!steps) return false;
    activeTimelineRef.current = { taskId, steps };
    setMessages((current) => current.map((message) =>
      message.role === "assistant" && message.taskId === taskId
        ? { ...message, steps }
        : message,
    ));
    return true;
  }

  function updateActionReceipt(
    taskId: string,
    status: "completed" | "failed" | "cancelled",
    steps: ActionStep[],
    truncated: boolean,
  ): boolean {
    const active = activeTimelineRef.current;
    if (!active || active.taskId !== taskId) return false;
    const reconciled = reconcileActionReceipt(active.steps, steps);
    if (!reconciled) return false;
    activeTimelineRef.current = { taskId, steps: reconciled };
    setMessages((current) => current.map((message) =>
      message.role === "assistant" && message.taskId === taskId
        ? { ...message, steps: reconciled, actionReceiptStatus: status, timelineTruncated: truncated }
        : message,
    ));
    return true;
  }

  function finishTask(taskId: string): void {
    guard.finishTask(taskId);
    if (activeTimelineRef.current?.taskId === taskId) activeTimelineRef.current = null;
    setApproval(null);
    setDecisionPending(false);
    setBusy(false);
    setTaskPhase("idle");
    setActivity(connectedRef.current
      ? (nativeRuntime ? "Ready" : "Ready — local prototype")
      : "Disconnected");
  }

  function setConnection(value: boolean): void {
    connectedRef.current = value;
    setConnected(value);
  }

  function openSettings(): void {
    settingsReturnFocusRef.current = document.activeElement instanceof HTMLElement
      ? document.activeElement
      : null;
    dispatchSettings({ type: "cancel" });
    setSettingsOpen(true);
  }

  function closeSettings(): void {
    dispatchSettings({ type: "cancel" });
    setSettingsOpen(false);
  }

  function markEngineUnhealthy(message: string, taskId?: string): void {
    if (taskId) updateAnswer(taskId, () => message, { status: "incomplete" }, true);
    guard.reset();
    setApproval(null);
    setDecisionPending(false);
    setBusy(false);
    setTaskPhase("idle");
    setConnection(false);
    setEngineReady(false);
    setConfigurationChecking(false);
    pendingConfigurationRef.current = null;
    if (pendingOpenRouterKeyRef.current && nativeTransport) {
      pendingOpenRouterKeyRef.current = false;
      void nativeTransport.discardOpenRouterKeyCandidate();
    }
    setActivity("Finn engine needs a restart");
    setError(`${message} Restart Finn before continuing.`);
    setSettingsOpen(true);
  }

  function handleProtocolFailure(message: string): void {
    markEngineUnhealthy(message, guard.activeTaskId ?? undefined);
  }

  function finishConfiguration(event: Extract<EngineEvent, { event: "configured" }>): void {
    dispatchSettings({
      type: "configured",
      provider: event.provider,
      model: event.model,
      reasoning: event.reasoning,
    });
    setConfigurationChecking(false);
    setConnection(true);
    setSettingsOpen(false);
    setActivity(nativeRuntime ? "Ready" : "Ready — local prototype");
  }

  async function configureFinn(event: FormEvent): Promise<void> {
    event.preventDefault();
    setError(null);
    try {
      if (nativeTransport && settings.draft.provider === "openrouter") {
        const key = apiKey.trim();
        if (key) {
          await nativeTransport.stageOpenRouterKey(key);
          pendingOpenRouterKeyRef.current = true;
          setApiKey("");
        } else if (!hasSavedKey) {
          throw new Error("Paste your OpenRouter API key first.");
        }
      }
    } catch (cause) {
      pendingOpenRouterKeyRef.current = false;
      setError(cause instanceof Error ? cause.message : "Could not save Finn's credentials.");
      return;
    }
    try {
      setConfigurationChecking(true);
      if (settings.draft.provider === "local") {
        dispatchSettings({
          type: "edit_local_base_url",
          baseUrl: settings.draft.localBaseUrl.trim(),
        });
        dispatchSettings({
          type: "edit_local_model",
          model: settings.draft.localModel.trim(),
        });
      }
      const command: Extract<EngineCommand, { command: "configure" }> = settings.draft.provider === "openrouter"
        ? {
            command: "configure",
            provider: "openrouter",
            model: settings.draft.openRouterModel,
            reasoning: settings.draft.reasoning,
          }
        : {
            command: "configure",
            provider: "local",
            base_url: settings.draft.localBaseUrl.trim(),
            model: settings.draft.localModel.trim(),
            vision: settings.draft.localVision,
          };
      pendingConfigurationRef.current = command;
      await client.send(command);
    } catch (cause) {
      pendingConfigurationRef.current = null;
      if (pendingOpenRouterKeyRef.current && nativeTransport) {
        pendingOpenRouterKeyRef.current = false;
        await nativeTransport.discardOpenRouterKeyCandidate().catch(() => undefined);
      }
      setConfigurationChecking(false);
      markEngineUnhealthy(cause instanceof Error ? cause.message : "Could not configure Finn.");
    }
  }

  async function restartEngine(errorAfterRestart?: string): Promise<boolean> {
    if (!nativeTransport || restartingEngine) return false;
    setRestartingEngine(true);
    setEngineReady(false);
    setConnection(false);
    setActivity("Restarting Finn…");
    if (!errorAfterRestart) setError(null);
    try {
      await client.restart(handleEngineClose, handleProtocolFailure);
      if (errorAfterRestart) setError(errorAfterRestart);
      return true;
    } catch (cause) {
      const restartError = cause instanceof Error ? cause.message : "Finn's engine could not restart.";
      setError(errorAfterRestart ? `${errorAfterRestart} ${restartError}` : restartError);
      setActivity("Finn engine stopped");
      return false;
    } finally {
      setRestartingEngine(false);
    }
  }

  async function forgetKey(): Promise<void> {
    if (!nativeTransport || busy || restartingEngine) return;
    setError(null);
    setBusy(true);
    setConnection(false);
    setEngineReady(false);
    setActivity("Forgetting key…");
    try {
      await nativeTransport.deleteOpenRouterKey();
      setApiKey("");
      setHasSavedKey(false);
      await restartEngine();
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : "Could not forget the saved API key.";
      // The transport stops the engine before asking the native credential store to
      // delete the key. Restore the engine even when deletion is refused.
      await restartEngine(message);
    } finally {
      setBusy(false);
    }
  }

  async function chooseTaskPaths(kind: PickerKind): Promise<void> {
    if (!nativeRuntime || !connected || busy || pickingPaths) return;
    setPickingPaths(kind);
    setPathFeedback(null);
    try {
      const paths = await pickTaskPaths(kind);
      if (paths.length > 0) addSelectedPaths(paths, kind === "folder" ? "folder" : "file");
    } catch (cause) {
      setPathFeedback({
        tone: "error",
        text: cause instanceof Error ? cause.message : "Finn could not open the file picker.",
      });
    } finally {
      setPickingPaths(null);
    }
  }

  function removeTaskPath(path: string): void {
    const next = taskPathsRef.current.filter((reference) => reference.path !== path);
    taskPathsRef.current = next;
    setTaskPaths(next);
    setPathFeedback({ tone: "status", text: `${taskPathName(path)} removed.` });
    window.setTimeout(() => composerRef.current?.focus(), 0);
  }

  async function submit(): Promise<void> {
    const userPrompt = prompt.trim();
    const submittedPaths = [...taskPathsRef.current];
    if (!connected || busy || !userPrompt) return;
    const text = composeTaskText(userPrompt, submittedPaths);
    if (!taskTextFitsLimit(text)) {
      setPathFeedback({ tone: "error", text: "This task is larger than 64 KB. Shorten it or remove selected paths." });
      composerRef.current?.focus();
      return;
    }
    const taskId = crypto.randomUUID();
    guard.beginTask(taskId);
    activeTimelineRef.current = { taskId, steps: [] };
    setMessages((current) => [
      ...current,
      { id: crypto.randomUUID(), role: "user", text: userPrompt, paths: submittedPaths },
      {
        id: crypto.randomUUID(),
        taskId,
        role: "assistant",
        text: "",
        service: nativeRuntime ? providerLabel(settings.applied.provider) : "Local prototype",
      },
    ]);
    setPrompt("");
    setBusy(true);
    setError(null);
    setActivity("Thinking…");
    setTaskPhase("thinking");
    try {
      await client.send({ command: "task", id: taskId, text });
      taskPathsRef.current = [];
      setTaskPaths([]);
      setPathFeedback(null);
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : "The task could not start.";
      markEngineUnhealthy(message, taskId);
    }
  }

  async function cancel(): Promise<void> {
    const taskId = guard.activeTaskId;
    const command = guard.cancelCommand();
    if (!command || !taskId) return;
    setApproval(null);
    setActivity("Stopping…");
    setTaskPhase("stopping");
    try {
      await client.send(command);
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : "Finn could not stop the task cleanly.";
      markEngineUnhealthy(message, taskId);
    }
  }

  async function decide(id: number, approved: boolean): Promise<void> {
    const pending = approval;
    const command = guard.confirmationCommand(id, approved);
    if (!command) {
      setApproval(null);
      setActivity("That confirmation is no longer pending.");
      return;
    }
    setDecisionPending(true);
    setActivity(approved ? "Sending approval…" : "Declining action…");
    try {
      await client.send(command);
      setApproval(null);
      if (pending && guard.activeTaskId === pending.task_id) setTaskPhase("working");
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : "Finn could not record your decision.";
      markEngineUnhealthy(message, pending?.task_id);
    } finally {
      setDecisionPending(false);
    }
  }

  async function newConversation(): Promise<void> {
    if (busy) return;
    try {
      await client.send({ command: "reset" });
      guard.reset();
      activeTimelineRef.current = null;
      setMessages([]);
      setApproval(null);
      setError(null);
      setTaskPhase("idle");
      taskPathsRef.current = [];
      setTaskPaths([]);
      setPathFeedback(null);
    } catch (cause) {
      markEngineUnhealthy(cause instanceof Error ? cause.message : "Could not start a new conversation.");
    }
  }

  function composerKeyDown(event: KeyboardEvent<HTMLTextAreaElement>): void {
    if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
      event.preventDefault();
      void submit();
    }
  }

  return (
    <main className="app-shell">
      <aside
        className="sidebar"
        inert={settingsOpen || Boolean(approval)}
        aria-hidden={settingsOpen || Boolean(approval) ? true : undefined}
      >
        <div className="brand"><span className="spark" aria-hidden="true">✦</span><span>Finn</span></div>
        <p className="tagline">Your PC.<br />A little more capable.</p>
        <button className="secondary full" disabled={!connected || busy} onClick={() => void newConversation()}>
          ＋ New conversation
        </button>
        <section className="starters" aria-label="Starter tasks">
          <h2>START SOMETHING</h2>
          {STARTERS.map(([title, text]) => (
            <button key={title} disabled={busy} onClick={() => setPrompt(text)}>{title}</button>
          ))}
        </section>
        <div className="sidebar-footer">
          <div className="connection-summary">
            <div className={`status ${connected ? "online" : ""}`}>
              <span aria-hidden="true" />{connected
              ? (nativeRuntime ? "Ready" : "Prototype ready")
              : "Setup needed"}
            </div>
            <span className="privacy-chip" title={nativeRuntime
              ? (settings.applied.provider === "openrouter"
                  ? "Zero data retention required; provider data collection denied"
                  : "Requests go only to the configured loopback endpoint")
              : "No model provider is contacted"}>
              {nativeRuntime
                ? (settings.applied.provider === "openrouter" ? "Privacy: strict" : "Privacy: local loopback")
                : "Offline preview"}
            </span>
          </div>
          <div className="model-name" title={appliedModelId}>
            <strong>{selectedAppliedModel.name}</strong>
            <span>{selectedAppliedModel.family} · {nativeRuntime ? providerLabel(settings.applied.provider) : "Local prototype"}</span>
          </div>
          <button
            ref={settingsTriggerRef}
            className="link-button"
            disabled={busy}
            onClick={openSettings}
            aria-expanded={settingsOpen}
            aria-controls="settings-dialog"
          >⚙ Settings</button>
          <small>{engineVersion}</small>
        </div>
      </aside>

      <section
        className="workspace"
        inert={settingsOpen || Boolean(approval)}
        aria-hidden={settingsOpen || Boolean(approval) ? true : undefined}
      >
        <header>
          <h1>Conversation</h1>
          <span className="prototype-badge">{nativeRuntime ? "DESKTOP BETA" : "UI PROTOTYPE"}</span>
        </header>
        <div className="transcript" ref={transcriptRef} role="log" aria-live="polite" aria-relevant="additions text" aria-busy={busy}>
          {messages.length === 0 ? (
            <div className="welcome">
              <h2>What would you like<br />to get done?</h2>
              <p>{nativeRuntime
                ? "Ask Finn to help with a local task. You remain in control of approvals and can stop a task at any time."
                : "Preview the desktop conversation, task cancellation, and approval experience. This build performs no system actions."}</p>
              <div className="safety-note"><span aria-hidden="true">◈</span> Finn asks before replacing files or moving items to Trash or the Recycle Bin.</div>
              <div className="welcome-starters" aria-label="Example tasks">
                {STARTERS.map(([title, text]) => (
                  <button key={title} disabled={!connected || busy} onClick={() => setPrompt(text)}>
                    <strong>{title}</strong><span>{text}</span>
                  </button>
                ))}
              </div>
            </div>
          ) : messages.map((message) => (
            <article key={message.id} className={`message ${message.role}`}>
              <h2>{message.role === "user" ? "YOU" : "FINN"}</h2>
              <p>{message.text || "Working on your request…"}</p>
              {message.paths && message.paths.length > 0 && <TaskPathChips references={message.paths} />}
              {message.role === "assistant" && (
                <ActionTimeline
                  steps={message.steps ?? []}
                  receiptStatus={message.actionReceiptStatus}
                  truncated={message.timelineTruncated}
                />
              )}
              {message.receipt && (
                <TaskReceiptView
                  receipt={message.receipt}
                  service={message.service ?? (nativeRuntime ? providerLabel(settings.applied.provider) : "Local prototype")}
                />
              )}
            </article>
          ))}
        </div>
        {error && !settingsOpen && (
          <section className="error" role="alert" aria-labelledby="error-title">
            <div><strong id="error-title">Finn needs your attention</strong><span>{error}</span></div>
            <div className="error-actions">
              <button className="error-action" onClick={openSettings}>Review setup</button>
              {nativeRuntime && !engineReady && (
                <button className="error-action" disabled={restartingEngine} onClick={() => void restartEngine()}>
                  {restartingEngine ? "Restarting…" : "Restart engine"}
                </button>
              )}
              <button className="dismiss-error" onClick={() => setError(null)} aria-label="Dismiss error">×</button>
            </div>
          </section>
        )}
        <div className="composer-area">
          <div className="activity" role="status" aria-live="polite">
            <span>{busy && <i className="spinner" aria-hidden="true" />}{activity}</span>
            {busy && <button ref={stopRef} onClick={() => void cancel()} disabled={taskPhase === "stopping"}>{taskPhase === "stopping" ? "Stopping…" : "Stop"}</button>}
          </div>
          {busy && (
            <div
              className={`task-progress phase-${taskPhase}`}
              role="progressbar"
              aria-label="Task progress"
              aria-valuetext={phaseStatus(taskPhase)}
            ><span /></div>
          )}
          <div
            ref={composerDropRef}
            className={`composer-dropzone${draggingPaths ? " drag-active" : ""}`}
          >
            <div className="path-toolbar" role="group" aria-label="Add local context">
              <button
                type="button"
                disabled={!nativeRuntime || !connected || busy || Boolean(pickingPaths) || taskPaths.length >= MAX_TASK_PATHS}
                onClick={() => void chooseTaskPaths("files")}
                title={nativeRuntime ? "Choose one or more files" : "Available in the desktop app"}
              >
                <span aria-hidden="true">＋</span>{pickingPaths === "files" ? "Choosing…" : "Files"}
              </button>
              <button
                type="button"
                disabled={!nativeRuntime || !connected || busy || Boolean(pickingPaths) || taskPaths.length >= MAX_TASK_PATHS}
                onClick={() => void chooseTaskPaths("folder")}
                title={nativeRuntime ? "Choose a folder" : "Available in the desktop app"}
              >
                <span aria-hidden="true">＋</span>{pickingPaths === "folder" ? "Choosing…" : "Folder"}
              </button>
              <span>{taskPaths.length}/{MAX_TASK_PATHS}</span>
            </div>
            {taskPaths.length > 0 && <TaskPathChips references={taskPaths} onRemove={removeTaskPath} />}
            <div className="composer">
              <textarea
                ref={composerRef}
                value={prompt}
                onChange={(event) => {
                  setPrompt(event.target.value);
                  if (pathFeedback?.tone === "error") setPathFeedback(null);
                }}
                onKeyDown={composerKeyDown}
                placeholder={connected ? "Describe the result you need…" : "Complete setup to start"}
                aria-label="Task"
                disabled={!connected || busy}
              />
              <button className="send" aria-label="Send task" disabled={!connected || busy || !prompt.trim()} onClick={() => void submit()}>↑</button>
            </div>
            {draggingPaths && <div className="drop-prompt" aria-hidden="true">Drop to add files or folders</div>}
          </div>
          {pathFeedback && (
            <p className={`path-feedback ${pathFeedback.tone}`} role={pathFeedback.tone === "error" ? "alert" : "status"}>
              {pathFeedback.text}
            </p>
          )}
          <small>{nativeRuntime
            ? "Ctrl + Enter to send · Drop files into the composer · Finn asks before high-impact actions"
            : "Ctrl + Enter to send · Prototype makes no changes · No provider is contacted"}</small>
        </div>
      </section>

      {settingsOpen && (
        <div className="modal-backdrop">
          <form
            ref={settingsDialogRef}
            id="settings-dialog"
            className="modal settings"
            role="dialog"
            aria-modal="true"
            tabIndex={-1}
            onSubmit={(event) => void configureFinn(event)}
            aria-labelledby="settings-title"
            aria-describedby="settings-description"
            aria-busy={configurationChecking}
          >
            <div className="modal-heading">
              <div><span className="eyebrow">DESKTOP BETA</span><h2 id="settings-title">{connected ? "Finn settings" : "Welcome to Finn"}</h2></div>
              {connected && <button type="button" className="icon-button" disabled={configurationChecking} onClick={closeSettings} aria-label="Close settings">×</button>}
            </div>
            <p className="muted" id="settings-description">{nativeRuntime
              ? "Choose OpenRouter or a keyless model server running on this computer, then review the connection before using Finn."
              : "This browser preview exercises both provider setup paths with a local synthetic engine."}</p>
            {error && (
              <div className="settings-error" role="alert">
                <span>{error}</span>
                <button type="button" onClick={() => setError(null)} aria-label="Dismiss error">×</button>
              </div>
            )}
            <div className="setup-overview" aria-label="Connection overview">
              <div className="complete">
                <span aria-hidden="true">1</span><p><strong>Provider</strong><small>{providerLabel(settings.draft.provider)}</small></p>
              </div>
              <div className="complete">
                <span aria-hidden="true">2</span><p><strong>Model</strong><small>{selectedDraftModel.name} · {selectedDraftModel.family}</small></p>
              </div>
              <div className={settings.draft.provider === "local" || hasSavedKey || !nativeRuntime ? "complete" : ""}>
                <span aria-hidden="true">3</span><p><strong>Readiness</strong><small>{settings.draft.provider === "local"
                  ? "Keyless loopback"
                  : nativeRuntime
                    ? (hasSavedKey ? "Key saved securely" : "OpenRouter key required")
                    : "Synthetic preview"}</small></p>
              </div>
            </div>
            <fieldset className="provider-picker">
              <legend>Model provider</legend>
              <div className="provider-options">
                {(["openrouter", "local"] as const).map((provider) => (
                  <label key={provider} className={settings.draft.provider === provider ? "selected" : ""}>
                    <input
                      type="radio"
                      name="provider"
                      value={provider}
                      checked={settings.draft.provider === provider}
                      disabled={configurationChecking || !settings.availableProviders.includes(provider)}
                      onChange={() => dispatchSettings({ type: "edit_provider", provider })}
                    />
                    <span><strong>{providerLabel(provider)}</strong><small>{provider === "openrouter"
                      ? "Cloud models with enforced strict routing"
                      : "A keyless OpenAI-compatible server on this PC"}</small></span>
                  </label>
                ))}
              </div>
            </fieldset>
            <label>
              OpenRouter API key
              <input
                type="password"
                disabled={configurationChecking || !nativeRuntime || checkingCredentials || settings.draft.provider !== "openrouter"}
                value={apiKey}
                onChange={(event) => setApiKey(event.target.value)}
                placeholder={nativeRuntime
                  ? (settings.draft.provider === "local"
                      ? "Not used for local models"
                      : hasSavedKey ? "Saved securely — leave blank to keep it" : "Paste your OpenRouter key")
                  : "Disabled in this browser preview"}
                autoComplete="new-password"
                spellCheck={false}
                maxLength={4096}
              />
            </label>
            <p className="field-help">{settings.draft.provider === "local"
              ? "Local connections are keyless. Finn never loads or sends your saved OpenRouter key for this provider."
              : nativeRuntime
              ? "Saved in this operating system's credential store. The interface can check whether a key exists, but cannot read it back."
              : "Do not paste a real key. The browser preview has no credential or native engine access."}</p>
            {settings.draft.provider === "local" && <label>
              Local endpoint
              <input
                type="url"
                value={settings.draft.localBaseUrl}
                onChange={(event) => dispatchSettings({ type: "edit_local_base_url", baseUrl: event.target.value })}
                placeholder={DEFAULT_LOCAL_BASE_URL}
                spellCheck={false}
                maxLength={2048}
                disabled={configurationChecking}
                required
              />
            </label>}
            {settings.draft.provider === "openrouter" ? <label>
              Assistant model
              <select
                value={settings.draft.openRouterModel}
                onChange={(event) => dispatchSettings({ type: "edit_openrouter_model", model: event.target.value })}
                required
                disabled={configurationChecking}
              >
                {assistantModels.map((availableModel) => (
                  <option key={availableModel} value={availableModel}>{availableModel}</option>
                ))}
              </select>
            </label> : <label>
              Local model identifier
              <input
                type="text"
                value={settings.draft.localModel}
                onChange={(event) => dispatchSettings({ type: "edit_local_model", model: event.target.value })}
                placeholder="qwen3:8b"
                spellCheck={false}
                maxLength={200}
                disabled={configurationChecking}
                required
              />
            </label>}
            <p className="field-help">
              {settings.draft.provider === "local" ? (
                <>Finn connects only to a loopback HTTP endpoint such as Ollama at <code>{DEFAULT_LOCAL_BASE_URL}</code>. The model must support chat, streaming, and tool calls.</>
              ) : nativeRuntime ? (
                <><strong>{selectedDraftModel.name}</strong> belongs to the {selectedDraftModel.family} model family and is accessed through OpenRouter. Availability depends on a compatible private endpoint.</>
              ) : (
                <>This preview simulates selecting <strong>{selectedDraftModel.name}</strong>. It does not contact OpenRouter or a model provider.</>
              )}
            </p>
            <div className="privacy-callout">
              <span className="privacy-mark" aria-hidden="true">✓</span>
              <div><strong>{settings.draft.provider === "local"
                ? "Local loopback is enforced"
                : nativeRuntime ? "Strict privacy is enforced" : "No provider connection in this preview"}</strong>
                <p>{settings.draft.provider === "local"
                  ? "Requests go directly from Finn's native engine to the loopback endpoint shown above. Public, LAN, authenticated, and remote endpoints are rejected."
                  : nativeRuntime
                  ? "Task content goes from this device to OpenRouter using your account. Finn requires a zero-data-retention endpoint and denies provider data collection. If none is available, the request fails without relaxing the policy."
                  : "The browser preview uses synthetic responses in memory. It does not send task content or credentials to OpenRouter."}</p>
              </div>
            </div>
            <fieldset>
              <legend>Reasoning</legend>
              <div className="segments">
                {(["low", "medium", "high", "xhigh", "max"] as const).map((value) => (
                  <button
                    type="button"
                    className={settings.draft.reasoning === value ? "selected" : ""}
                    key={value}
                    aria-pressed={settings.draft.reasoning === value}
                    disabled={configurationChecking || settings.draft.provider === "local"}
                    onClick={() => dispatchSettings({ type: "edit_reasoning", reasoning: value })}
                  >{value}</button>
                ))}
              </div>
              <p className="field-help reasoning-help">{settings.draft.provider === "local"
                ? "Reasoning controls are not sent to local OpenAI-compatible endpoints."
                : REASONING_HELP[settings.draft.reasoning]}</p>
            </fieldset>
            <label className="check-row">
              <input
                type="checkbox"
                checked={settings.draft.localVision}
                disabled={configurationChecking || settings.draft.provider !== "local"}
                onChange={(event) => dispatchSettings({ type: "edit_local_vision", vision: event.target.checked })}
              />
              <span><strong>Declare this local model as vision-capable</strong><small>Enable only when the selected model accepts OpenAI-compatible image input.</small></span>
            </label>
            <div className="prototype-callout">{nativeRuntime
              ? (configurationChecking
                ? `Checking ${providerLabel(settings.draft.provider)} configuration…`
                : settings.draft.provider === "local"
                  ? "Finn will verify the loopback endpoint, model, streaming, and tool support before it becomes ready."
                  : checkingCredentials
                ? "Checking for a saved key…"
                : hasSavedKey
                  ? "A key is saved securely. Test & connect sends a small model request that may use OpenRouter credits. Enter a replacement only when you want to change it."
                  : "No key is saved yet. Test & connect sends a small model request that may use OpenRouter credits.")
              : "No credential is accepted, stored, logged, or sent. Continue uses a public synthetic value in memory."}</div>
            <div className="modal-actions">
              {nativeRuntime && settings.draft.provider === "openrouter" && hasSavedKey && (
                <button type="button" className="secondary" disabled={busy || restartingEngine} onClick={() => void forgetKey()}>
                  Forget key
                </button>
              )}
              {nativeRuntime && !engineReady && (
                <button
                  type="button"
                  className="secondary"
                  disabled={restartingEngine}
                  onClick={() => void restartEngine()}
                >
                  {restartingEngine ? "Restarting…" : "Restart engine"}
                </button>
              )}
              {connected && <button type="button" className="secondary" disabled={configurationChecking} onClick={closeSettings}>Cancel</button>}
              <button
                className="primary"
                type="submit"
                disabled={!engineReady || restartingEngine || configurationChecking ||
                  (settings.draft.provider === "openrouter" && checkingCredentials) ||
                  (settings.draft.provider === "openrouter" && nativeRuntime && !hasSavedKey && !apiKey.trim()) ||
                  (settings.draft.provider === "local" &&
                    (!settings.draft.localBaseUrl.trim() || !settings.draft.localModel.trim()))}
              >
                {configurationChecking
                  ? "Checking…"
                  : nativeRuntime ? "Check and connect" : "Continue with local prototype"}
              </button>
            </div>
          </form>
        </div>
      )}

      {approval && (
        <div className="modal-backdrop approval-backdrop">
          <section
            ref={approvalDialogRef}
            className="modal approval"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="approval-title"
            aria-describedby="approval-description"
            tabIndex={-1}
          >
            <span className="approval-icon" aria-hidden="true">✋</span>
            <span className="eyebrow">CONFIRMATION REQUIRED</span>
            <h2 id="approval-title">Review this action</h2>
            <p className="approval-question">{approval.question}</p>
            <p className="muted" id="approval-description">Check the action and destination carefully. Declining stops this action; it does not undo work Finn already completed.</p>
            <div className="modal-actions split">
              <button ref={declineRef} className="secondary" disabled={decisionPending} onClick={() => void decide(approval.id, false)}>
                {decisionPending ? "Recording…" : "Decline"}
              </button>
              <button className="primary" disabled={decisionPending} onClick={() => void decide(approval.id, true)}>Approve action</button>
            </div>
            <p className="keyboard-hint">Press Escape to decline</p>
          </section>
        </div>
      )}
    </main>
  );
}

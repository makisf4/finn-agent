import type { ActionStatus, ActionStep, EngineCommand, EngineEvent, ProviderId } from "./protocol/types";

export type ReasoningLevel = import("./protocol/types").ReasoningLevel;

export type TaskPhase = "idle" | "thinking" | "working" | "review" | "stopping";

export type AssistantSettings = {
  provider: ProviderId;
  openRouterModel: string;
  reasoning: ReasoningLevel;
  localBaseUrl: string;
  localModel: string;
  localVision: boolean;
};

export type SettingsState = {
  applied: AssistantSettings;
  draft: AssistantSettings;
  availableModels: string[];
  availableProviders: ProviderId[];
};

export type SettingsAction =
  | { type: "providers_ready"; models: string[]; providers: ProviderId[] }
  | { type: "edit_provider"; provider: ProviderId }
  | { type: "edit_openrouter_model"; model: string }
  | { type: "edit_local_base_url"; baseUrl: string }
  | { type: "edit_local_model"; model: string }
  | { type: "edit_local_vision"; vision: boolean }
  | { type: "edit_reasoning"; reasoning: ReasoningLevel }
  | { type: "cancel" }
  | { type: "configured"; provider: ProviderId; model: string; reasoning: ReasoningLevel | "not_requested" };

export type TaskReceipt = {
  status: "finished" | "finished_with_issues" | "stopped" | "incomplete";
  model?: string;
  elapsedMs?: number;
  toolCalls?: number;
  toolErrors?: number;
  tokens?: number;
};

function sameArtifact(left: ActionStep["artifact"], right: ActionStep["artifact"]): boolean {
  if (!left || !right) return left === right;
  return left.effect === right.effect && left.path === right.path && left.name === right.name;
}

/** Applies only a new running step or a consistent terminal update. */
export function applyActionStep(current: readonly ActionStep[], step: ActionStep): ActionStep[] | null {
  if (step.index === current.length + 1) {
    return step.status === "running" ? [...current, step] : null;
  }
  const existing = current[step.index - 1];
  if (!existing || existing.index !== step.index || existing.kind !== step.kind ||
      existing.title !== step.title || !sameArtifact(existing.artifact, step.artifact)) {
    return null;
  }
  if (existing.status === step.status) return [...current];
  if (existing.status !== "running" || step.status === "running") return null;
  const next = [...current];
  next[step.index - 1] = step;
  return next;
}

/** Accepts a final receipt only when it is a terminal snapshot of the streamed steps. */
export function reconcileActionReceipt(
  current: readonly ActionStep[],
  receipt: readonly ActionStep[],
): ActionStep[] | null {
  if (current.length !== receipt.length) return null;
  for (let index = 0; index < current.length; index += 1) {
    const live = current[index];
    const final = receipt[index];
    if (!live || !final || live.index !== final.index || live.kind !== final.kind ||
        live.title !== final.title || !sameArtifact(live.artifact, final.artifact) ||
        (live.status !== "running" && live.status !== final.status) || final.status === "running") {
      return null;
    }
  }
  return [...receipt];
}

export function settleRunningSteps(
  current: readonly ActionStep[],
  status: Extract<ActionStatus, "uncertain" | "cancelled"> = "uncertain",
): ActionStep[] {
  return current.map((step) => step.status === "running" ? { ...step, status } : step);
}

export function actionStatusLabel(status: ActionStatus): string {
  switch (status) {
    case "running": return "Running";
    case "completed": return "Completed";
    case "failed": return "Failed";
    case "denied": return "Denied";
    case "uncertain": return "Outcome uncertain";
    case "cancelled": return "Cancelled";
  }
}

export function artifactEffectLabel(
  effect: NonNullable<ActionStep["artifact"]>["effect"],
  status: ActionStatus = "completed",
): string {
  if (status === "running" || status === "failed" || status === "denied" || status === "cancelled") return "Target";
  if (status === "uncertain") {
    switch (effect) {
      case "created": return "Possibly created";
      case "changed": return "Possibly changed";
      case "created_or_changed": return "Possibly created or changed";
      case "trashed": return "Possibly moved to Trash or Recycle Bin";
      case "saved": return "Possibly saved";
    }
  }
  switch (effect) {
    case "created": return "Created";
    case "changed": return "Changed";
    case "created_or_changed": return "Created or changed";
    case "trashed": return "Moved to Trash or Recycle Bin";
    case "saved": return "Saved";
  }
}

const PROVIDER_NAMES: Record<string, string> = {
  deepseek: "DeepSeek",
  moonshotai: "Moonshot AI",
  openai: "OpenAI",
  "z-ai": "Z.ai",
};

const MODEL_WORDS: Record<string, string> = {
  deepseek: "DeepSeek",
  glm: "GLM",
  gpt: "GPT",
  kimi: "Kimi",
};

function titleCase(value: string): string {
  return value
    .split(/[-_]/u)
    .filter(Boolean)
    .map((part) => /^v?\d+(?:\.\d+)*$/u.test(part)
      ? part.toUpperCase()
      : MODEL_WORDS[part.toLowerCase()] ?? `${part.charAt(0).toUpperCase()}${part.slice(1)}`)
    .join(" ");
}

export function presentModel(model: string): { family: string; name: string } {
  const [providerId, ...modelParts] = model.split("/");
  return {
    family: PROVIDER_NAMES[providerId] ?? titleCase(providerId),
    name: titleCase(modelParts.join("/") || providerId),
  };
}

export function selectedModel(settings: AssistantSettings): string {
  return settings.provider === "openrouter" ? settings.openRouterModel : settings.localModel;
}

export function providerLabel(provider: ProviderId): string {
  return provider === "openrouter" ? "OpenRouter" : "Local OpenAI-compatible";
}

export function configurationMatches(
  command: Extract<EngineCommand, { command: "configure" }>,
  event: Extract<EngineEvent, { event: "configured" }>,
): boolean {
  if (command.provider !== event.provider || command.model !== event.model) return false;
  if (command.provider === "openrouter") {
    return event.reasoning === command.reasoning && event.privacy === "strict" &&
      event.tools === true && event.vision === "declared";
  }
  return event.reasoning === "not_requested" && event.privacy === "local_loopback" &&
    event.tools === true && event.vision === (command.vision ? "declared" : "not_declared");
}

export function phaseStatus(phase: TaskPhase): string {
  switch (phase) {
    case "thinking": return "Thinking";
    case "working": return "Working";
    case "review": return "Waiting for your decision";
    case "stopping": return "Stopping";
    case "idle": return "Idle";
  }
}

export function createSettingsState(model: string, reasoning: ReasoningLevel): SettingsState {
  const settings: AssistantSettings = {
    provider: "openrouter",
    openRouterModel: model,
    reasoning,
    localBaseUrl: "http://127.0.0.1:11434/v1",
    localModel: "qwen3:8b",
    localVision: false,
  };
  return {
    applied: settings,
    draft: settings,
    availableModels: [model],
    availableProviders: ["openrouter"],
  };
}

export function settingsReducer(state: SettingsState, action: SettingsAction): SettingsState {
  switch (action.type) {
    case "providers_ready": {
      const first = action.models[0];
      if (!first) return state;
      const openRouterModel = action.models.includes(state.draft.openRouterModel)
        ? state.draft.openRouterModel
        : first;
      const provider = action.providers.includes(state.draft.provider)
        ? state.draft.provider
        : action.providers[0] ?? "openrouter";
      return {
        draft: { ...state.draft, provider, openRouterModel },
        applied: state.applied,
        availableModels: action.models,
        availableProviders: action.providers,
      };
    }
    case "edit_provider":
      return { ...state, draft: { ...state.draft, provider: action.provider } };
    case "edit_openrouter_model":
      return { ...state, draft: { ...state.draft, openRouterModel: action.model } };
    case "edit_local_base_url":
      return { ...state, draft: { ...state.draft, localBaseUrl: action.baseUrl } };
    case "edit_local_model":
      return { ...state, draft: { ...state.draft, localModel: action.model } };
    case "edit_local_vision":
      return { ...state, draft: { ...state.draft, localVision: action.vision } };
    case "edit_reasoning":
      return { ...state, draft: { ...state.draft, reasoning: action.reasoning } };
    case "cancel":
      return {
        ...state,
        draft: {
          ...state.applied,
          openRouterModel: state.availableModels.includes(state.applied.openRouterModel)
            ? state.applied.openRouterModel
            : state.availableModels[0] ?? state.applied.openRouterModel,
        },
      };
    case "configured": {
      const configured: AssistantSettings = action.provider === "openrouter"
        ? {
            ...state.draft,
            provider: "openrouter",
            openRouterModel: action.model,
            reasoning: action.reasoning === "not_requested" ? state.draft.reasoning : action.reasoning,
          }
        : { ...state.draft, provider: "local", localModel: action.model };
      return { ...state, applied: configured, draft: configured };
    }
  }
}

export function receiptFromResult(
  event: Extract<EngineEvent, { event: "result" }>,
): TaskReceipt {
  return {
    status: event.tool_errors > 0 ? "finished_with_issues" : "finished",
    model: event.model,
    elapsedMs: event.elapsed_ms,
    toolCalls: event.tool_calls,
    toolErrors: event.tool_errors,
    tokens: event.tokens,
  };
}

export function formatDuration(elapsedMs: number): string {
  if (elapsedMs < 1000) return `${Math.max(0, Math.round(elapsedMs))} ms`;
  if (elapsedMs < 60_000) return `${(elapsedMs / 1000).toFixed(1)} s`;
  const minutes = Math.floor(elapsedMs / 60_000);
  const seconds = Math.round((elapsedMs % 60_000) / 1000);
  return seconds === 60 ? `${minutes + 1} min` : `${minutes} min ${seconds} s`;
}

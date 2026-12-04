export const FRAME_PREFIX = "FINN_EVENT ";
export const PROTOCOL_VERSION = 6;

export const MAX_RECEIPT_STEPS = 64;
const MAX_STEP_TITLE_BYTES = 160;
const MAX_ARTIFACT_PATH_BYTES = 4096;
const MAX_ARTIFACT_NAME_BYTES = 255;

type TaskScope = { task_id: string };

export type ProviderId = "openrouter" | "local";
export type ProviderPrivacy = "strict" | "local_loopback";
export type VisionDeclaration = "declared" | "not_declared";
export type ReasoningLevel = "low" | "medium" | "high" | "xhigh" | "max";

export type ActionKind = "read" | "write" | "mail" | "web" | "system" | "delegate" | "other";
export type ActionStatus = "running" | "completed" | "failed" | "denied" | "uncertain" | "cancelled";
export type ArtifactEffect = "created" | "changed" | "created_or_changed" | "trashed" | "saved";

export type ActionArtifact = {
  effect: ArtifactEffect;
  path: string;
  name?: string;
};

export type ActionStep = {
  index: number;
  kind: ActionKind;
  title: string;
  status: ActionStatus;
  artifact?: ActionArtifact;
};

export type EngineEvent =
  | {
      event: "ready";
      protocol: number;
      version: string;
      assistant_models: string[];
      providers: ProviderId[];
    }
  | { event: "configuration_checking"; provider: ProviderId }
  | {
      event: "configured";
      provider: ProviderId;
      model: string;
      reasoning: ReasoningLevel | "not_requested";
      privacy: ProviderPrivacy;
      tools: true;
      vision: VisionDeclaration;
    }
  | ({ event: "started" } & TaskScope)
  | ({ event: "activity"; text: string } & TaskScope)
  | ({ event: "delta"; text: string } & TaskScope)
  | ({ event: "step" } & ActionStep & TaskScope)
  | ({
      event: "receipt";
      status: "completed" | "failed" | "cancelled";
      steps: ActionStep[];
      truncated: boolean;
    } & TaskScope)
  | ({ event: "confirmation"; id: number; question: string } & TaskScope)
  | ({
      event: "result";
      answer: string;
      model: string;
      tokens: number;
      elapsed_ms: number;
      tool_calls: number;
      tool_errors: number;
    } & TaskScope)
  | ({ event: "failed"; message: string } & Partial<TaskScope>)
  | ({ event: "cancelled"; message: string } & TaskScope)
  | ({ event: "notice"; message: string } & Partial<TaskScope>)
  | ({ event: "error"; message: string } & Partial<TaskScope>)
  | ({ event: "fatal"; message: string } & Partial<TaskScope>)
  | { event: "reset" };

export type EngineCommand =
  | {
      command: "configure";
      provider: "openrouter";
      model: string;
      reasoning: ReasoningLevel;
    }
  | {
      command: "configure";
      provider: "local";
      base_url: string;
      model: string;
      vision: boolean;
    }
  | { command: "task"; id: string; text: string }
  | { command: "cancel"; id: string }
  | { command: "confirm"; task_id: string; id: number; approved: boolean }
  | { command: "reset" }
  | { command: "shutdown" };

export type PendingConfirmation = Extract<EngineEvent, { event: "confirmation" }>;

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const isString = (value: unknown): value is string => typeof value === "string";
const isNumber = (value: unknown): value is number =>
  typeof value === "number" && Number.isFinite(value);
const utf8Length = (value: string): number => new TextEncoder().encode(value).length;
const isBoundedText = (value: unknown, maxBytes: number): value is string =>
  isString(value) && value.length > 0 && utf8Length(value) <= maxBytes &&
  !/[\u0000-\u001f\u007f-\u009f]/u.test(value);
const isOpenRouterModelId = (value: unknown): value is string =>
  isString(value) && value.length > 0 && value.length <= 200 && value.includes("/") &&
  !/[\s\u0000-\u001f\u007f]/u.test(value);
const isAssistantModelList = (value: unknown): value is string[] =>
  Array.isArray(value) && value.length > 0 && value.length <= 100 &&
  value.every(isOpenRouterModelId) && new Set(value).size === value.length;
const isProviderId = (value: unknown): value is ProviderId =>
  value === "openrouter" || value === "local";
const isProviderList = (value: unknown): value is ProviderId[] =>
  Array.isArray(value) && value.length === 2 && value[0] === "openrouter" && value[1] === "local";
const isReasoning = (value: unknown): value is ReasoningLevel | "not_requested" =>
  value === "low" || value === "medium" || value === "high" || value === "xhigh" ||
  value === "max" || value === "not_requested";
const hasTask = (value: Record<string, unknown>): value is Record<string, unknown> & TaskScope =>
  isString(value.task_id) && value.task_id.length > 0;

const ACTION_KINDS = new Set<ActionKind>(["read", "write", "mail", "web", "system", "delegate", "other"]);
const ACTION_STATUSES = new Set<ActionStatus>(["running", "completed", "failed", "denied", "uncertain", "cancelled"]);
const ARTIFACT_EFFECTS = new Set<ArtifactEffect>(["created", "changed", "created_or_changed", "trashed", "saved"]);

function parseArtifact(value: unknown): ActionArtifact | null {
  if (!isRecord(value) || !isString(value.effect) || !ARTIFACT_EFFECTS.has(value.effect as ArtifactEffect) ||
      !isBoundedText(value.path, MAX_ARTIFACT_PATH_BYTES) ||
      (value.name !== undefined && !isBoundedText(value.name, MAX_ARTIFACT_NAME_BYTES))) {
    return null;
  }
  return {
    effect: value.effect as ArtifactEffect,
    path: value.path,
    ...(isString(value.name) ? { name: value.name } : {}),
  };
}

function parseActionStep(value: unknown, terminalOnly = false): ActionStep | null {
  if (!isRecord(value) || !Number.isSafeInteger(value.index) || !isNumber(value.index) ||
      value.index < 1 || value.index > MAX_RECEIPT_STEPS ||
      !isString(value.kind) || !ACTION_KINDS.has(value.kind as ActionKind) ||
      !isBoundedText(value.title, MAX_STEP_TITLE_BYTES) ||
      !isString(value.status) || !ACTION_STATUSES.has(value.status as ActionStatus) ||
      (terminalOnly && value.status === "running")) {
    return null;
  }
  const artifact = value.artifact === undefined ? undefined : parseArtifact(value.artifact);
  if (value.artifact !== undefined && !artifact) return null;
  return {
    index: value.index,
    kind: value.kind as ActionKind,
    title: value.title,
    status: value.status as ActionStatus,
    ...(artifact ? { artifact } : {}),
  };
}

function parseReceiptSteps(value: unknown): ActionStep[] | null {
  if (!Array.isArray(value) || value.length > MAX_RECEIPT_STEPS) return null;
  const steps: ActionStep[] = [];
  for (let index = 0; index < value.length; index += 1) {
    const candidate = value[index];
    const step = parseActionStep(candidate, true);
    if (!step || step.index !== index + 1) return null;
    steps.push(step);
  }
  return steps;
}

/** Reject malformed or unknown frames at the trust boundary. */
export function parseEngineEvent(value: unknown): EngineEvent | null {
  if (!isRecord(value) || !isString(value.event)) return null;

  switch (value.event) {
    case "ready":
      return isNumber(value.protocol) && isString(value.version) &&
        isAssistantModelList(value.assistant_models) && isProviderList(value.providers)
        ? {
            event: "ready",
            protocol: value.protocol,
            version: value.version,
            assistant_models: value.assistant_models,
            providers: value.providers,
          }
        : null;
    case "configuration_checking":
      return isProviderId(value.provider)
        ? { event: "configuration_checking", provider: value.provider }
        : null;
    case "configured":
      if (!isProviderId(value.provider) || !isBoundedText(value.model, 200) ||
          !isReasoning(value.reasoning) || value.tools !== true ||
          (value.vision !== "declared" && value.vision !== "not_declared")) return null;
      if ((value.provider === "openrouter" &&
           (value.privacy !== "strict" || value.reasoning === "not_requested" || !isOpenRouterModelId(value.model))) ||
          (value.provider === "local" &&
           (value.privacy !== "local_loopback" || value.reasoning !== "not_requested"))) return null;
      return {
        event: "configured",
        provider: value.provider,
        model: value.model,
        reasoning: value.reasoning,
        privacy: value.privacy as ProviderPrivacy,
        tools: true,
        vision: value.vision,
      };
    case "started":
      return hasTask(value) ? { event: "started", task_id: value.task_id } : null;
    case "activity":
    case "delta":
      return hasTask(value) && isString(value.text)
        ? { event: value.event, task_id: value.task_id, text: value.text }
        : null;
    case "step": {
      const step = parseActionStep(value);
      return hasTask(value) && step
        ? { event: "step", task_id: value.task_id, ...step }
        : null;
    }
    case "receipt": {
      const steps = parseReceiptSteps(value.steps);
      return hasTask(value) &&
        (value.status === "completed" || value.status === "failed" || value.status === "cancelled") &&
        typeof value.truncated === "boolean" && (!value.truncated || steps?.length === MAX_RECEIPT_STEPS) && steps
        ? { event: "receipt", task_id: value.task_id, status: value.status, steps, truncated: value.truncated }
        : null;
    }
    case "confirmation":
      return hasTask(value) && Number.isSafeInteger(value.id) && isNumber(value.id) && isString(value.question)
        ? { event: "confirmation", task_id: value.task_id, id: value.id, question: value.question }
        : null;
    case "result":
      return hasTask(value) && isString(value.answer) && isString(value.model) &&
        isNumber(value.tokens) && isNumber(value.elapsed_ms) && isNumber(value.tool_calls) &&
        isNumber(value.tool_errors)
        ? {
            event: "result",
            task_id: value.task_id,
            answer: value.answer,
            model: value.model,
            tokens: value.tokens,
            elapsed_ms: value.elapsed_ms,
            tool_calls: value.tool_calls,
            tool_errors: value.tool_errors,
          }
        : null;
    case "cancelled":
      return hasTask(value) && isString(value.message)
        ? { event: "cancelled", task_id: value.task_id, message: value.message }
        : null;
    case "failed":
    case "notice":
    case "error":
    case "fatal":
      if (!isString(value.message) || (value.task_id !== undefined && !isString(value.task_id))) return null;
      return {
        event: value.event,
        message: value.message,
        ...(isString(value.task_id) ? { task_id: value.task_id } : {}),
      };
    case "reset":
      return { event: "reset" };
    default:
      return null;
  }
}

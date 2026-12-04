import { describe, expect, it } from "vitest";
import {
  applyActionStep,
  actionStatusLabel,
  artifactEffectLabel,
  configurationMatches,
  createSettingsState,
  formatDuration,
  phaseStatus,
  presentModel,
  providerLabel,
  reconcileActionReceipt,
  receiptFromResult,
  settleRunningSteps,
  selectedModel,
  settingsReducer,
} from "./uiState";

describe("desktop presentation state", () => {
  it("turns model namespaces into readable family information", () => {
    expect(presentModel("moonshotai/kimi-k3")).toEqual({
      family: "Moonshot AI",
      name: "Kimi K3",
    });
    expect(presentModel("new-provider/model_v2.1")).toEqual({
      family: "New Provider",
      name: "Model V2.1",
    });
    expect(presentModel("openai/gpt-5.6-terra").name).toBe("GPT 5.6 Terra");
  });

  it("describes phases without inventing completion percentages", () => {
    expect(phaseStatus("thinking")).toBe("Thinking");
    expect(phaseStatus("working")).toBe("Working");
    expect(phaseStatus("review")).toBe("Waiting for your decision");
    expect(phaseStatus("stopping")).toBe("Stopping");
  });

  it("marks a protocol result as finished without claiming semantic completion", () => {
    const receipt = receiptFromResult({
      event: "result",
      task_id: "task-1",
      answer: "Saved the report.",
      model: "openai/gpt-5.6-terra",
      tokens: 1840,
      elapsed_ms: 62_400,
      tool_calls: 3,
      tool_errors: 1,
    });

    expect(receipt).toEqual({
      status: "finished_with_issues",
      model: "openai/gpt-5.6-terra",
      tokens: 1840,
      elapsedMs: 62_400,
      toolCalls: 3,
      toolErrors: 1,
    });
    expect(formatDuration(receipt.elapsedMs!)).toBe("1 min 2 s");
    expect(receiptFromResult({
      event: "result",
      task_id: "task-2",
      answer: "Done",
      model: "openai/gpt-5.6-terra",
      tokens: 8,
      elapsed_ms: 500,
      tool_calls: 1,
      tool_errors: 0,
    }).status).toBe("finished");
  });

  it("keeps settings edits as drafts until the engine confirms configuration", () => {
    const initial = createSettingsState("provider/first", "medium");
    const edited = settingsReducer(
      settingsReducer(initial, { type: "edit_openrouter_model", model: "provider/second" }),
      { type: "edit_reasoning", reasoning: "high" },
    );

    expect(selectedModel(edited.applied)).toBe("provider/first");
    expect(selectedModel(edited.draft)).toBe("provider/second");
    expect(settingsReducer(edited, { type: "cancel" }).draft).toEqual(initial.applied);

    expect(settingsReducer(edited, {
      type: "configured",
      provider: "openrouter",
      model: "provider/second",
      reasoning: "high",
    }).applied).toMatchObject({
      provider: "openrouter",
      openRouterModel: "provider/second",
      reasoning: "high",
    });

    const catalogChanged = settingsReducer(edited, {
      type: "providers_ready",
      models: ["provider/fallback"],
      providers: ["openrouter", "local"],
    });
    expect(catalogChanged.draft.openRouterModel).toBe("provider/fallback");
    expect(catalogChanged.availableProviders).toEqual(["openrouter", "local"]);
    expect(settingsReducer(catalogChanged, { type: "cancel" }).draft.openRouterModel)
      .toBe("provider/fallback");
  });

  it("preserves provider-specific drafts and accepts opaque local model ids", () => {
    let state = createSettingsState("provider/first", "medium");
    state = settingsReducer(state, {
      type: "providers_ready",
      models: ["provider/first"],
      providers: ["openrouter", "local"],
    });
    state = settingsReducer(state, { type: "edit_provider", provider: "local" });
    state = settingsReducer(state, { type: "edit_local_base_url", baseUrl: "http://127.0.0.1:1234/v1" });
    state = settingsReducer(state, { type: "edit_local_model", model: "llama3.2:latest" });
    state = settingsReducer(state, { type: "edit_local_vision", vision: true });

    expect(selectedModel(state.draft)).toBe("llama3.2:latest");
    expect(providerLabel(state.draft.provider)).toBe("Local OpenAI-compatible");
    expect(settingsReducer(state, {
      type: "configured",
      provider: "local",
      model: "llama3.2:latest",
      reasoning: "not_requested",
    }).applied).toMatchObject({
      provider: "local",
      localBaseUrl: "http://127.0.0.1:1234/v1",
      localModel: "llama3.2:latest",
      localVision: true,
    });
  });

  it("accepts only configuration acknowledgements for the submitted provider profile", () => {
    expect(configurationMatches({
      command: "configure",
      provider: "openrouter",
      model: "provider/model",
      reasoning: "high",
    }, {
      event: "configured",
      provider: "openrouter",
      model: "provider/model",
      reasoning: "high",
      privacy: "strict",
      tools: true,
      vision: "declared",
    })).toBe(true);

    expect(configurationMatches({
      command: "configure",
      provider: "local",
      base_url: "http://127.0.0.1:1234/v1",
      model: "local/model",
      vision: false,
    }, {
      event: "configured",
      provider: "local",
      model: "local/model",
      reasoning: "not_requested",
      privacy: "local_loopback",
      tools: true,
      vision: "not_declared",
    })).toBe(true);

    expect(configurationMatches({
      command: "configure",
      provider: "local",
      base_url: "http://127.0.0.1:1234/v1",
      model: "local/model",
      vision: true,
    }, {
      event: "configured",
      provider: "local",
      model: "local/model",
      reasoning: "not_requested",
      privacy: "local_loopback",
      tools: true,
      vision: "not_declared",
    })).toBe(false);

    expect(configurationMatches({
      command: "configure",
      provider: "openrouter",
      model: "provider/model",
      reasoning: "high",
    }, {
      event: "configured",
      provider: "local",
      model: "provider/model",
      reasoning: "not_requested",
      privacy: "local_loopback",
      tools: true,
      vision: "declared",
    })).toBe(false);
  });

  it("formats sub-second and rounding-boundary durations clearly", () => {
    expect(formatDuration(420)).toBe("420 ms");
    expect(formatDuration(59_950)).toBe("60.0 s");
    expect(formatDuration(119_700)).toBe("2 min");
  });

  it("accepts only sequential running steps and consistent terminal updates", () => {
    const second = {
      index: 2,
      kind: "write" as const,
      title: "Save report",
      status: "running" as const,
    };
    const firstRunning = {
      index: 1,
      kind: "read" as const,
      title: "Inspect source",
      status: "running" as const,
    };
    const first = { ...firstRunning, status: "completed" as const };
    const updatedSecond = { ...second, status: "completed" as const };

    const afterFirst = applyActionStep([], firstRunning)!;
    const afterFirstUpdate = applyActionStep(afterFirst, first)!;
    const afterSecond = applyActionStep(afterFirstUpdate, second)!;
    expect(applyActionStep(afterSecond, updatedSecond)).toEqual([
      first,
      updatedSecond,
    ]);
    expect(applyActionStep([], first)).toBeNull();
    expect(applyActionStep(afterSecond, { ...second, title: "Different action" })).toBeNull();
    expect(applyActionStep([first], firstRunning)).toBeNull();
  });

  it("marks only unresolved actions uncertain when the task ends unexpectedly", () => {
    const steps = [
      { index: 1, kind: "read" as const, title: "Inspect source", status: "completed" as const },
      { index: 2, kind: "write" as const, title: "Save report", status: "running" as const },
      { index: 3, kind: "mail" as const, title: "Send report", status: "denied" as const },
    ];

    expect(settleRunningSteps(steps)).toEqual([
      steps[0],
      { ...steps[1], status: "uncertain" },
      steps[2],
    ]);
    expect(actionStatusLabel("uncertain")).toBe("Outcome uncertain");
    expect(actionStatusLabel("cancelled")).toBe("Cancelled");
    expect(artifactEffectLabel("created_or_changed")).toBe("Created or changed");
    expect(artifactEffectLabel("created", "running")).toBe("Target");
    expect(artifactEffectLabel("created", "failed")).toBe("Target");
    expect(artifactEffectLabel("created", "uncertain")).toBe("Possibly created");
  });

  it("accepts only terminal receipts that match every streamed action", () => {
    const running = [
      { index: 1, kind: "read" as const, title: "Inspect source", status: "completed" as const },
      { index: 2, kind: "write" as const, title: "Save report", status: "running" as const,
        artifact: { effect: "created" as const, path: "C:\\Reports\\weekly.docx" } },
    ];
    const terminal = [running[0], { ...running[1], status: "completed" as const }];

    expect(reconcileActionReceipt(running, terminal)).toEqual(terminal);
    expect(reconcileActionReceipt(running, terminal.slice(0, 1))).toBeNull();
    expect(reconcileActionReceipt(running, [
      running[0],
      { ...terminal[1], title: "Different action" },
    ])).toBeNull();
    expect(reconcileActionReceipt(terminal, [
      running[0],
      { ...terminal[1], status: "failed" },
    ])).toBeNull();
  });
});

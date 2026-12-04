import { describe, expect, it, vi } from "vitest";
import { parsePickedTaskPaths, pickTaskPaths, type NativePathBridge } from "./nativeTaskPaths";

describe("native task path picker", () => {
  it("uses the narrow native picker contract", async () => {
    const bridge: NativePathBridge = {
      invoke: vi.fn().mockResolvedValue(["/tmp/report.pdf"]),
    };

    await expect(pickTaskPaths("files", bridge)).resolves.toEqual(["/tmp/report.pdf"]);
    expect(bridge.invoke).toHaveBeenCalledWith("pick_task_paths", { kind: "files" });
  });

  it("rejects malformed native responses", () => {
    expect(() => parsePickedTaskPaths("/tmp/report.pdf")).toThrow("invalid file selection");
    expect(() => parsePickedTaskPaths(["/tmp/report.pdf", 2])).toThrow("invalid file selection");
  });
});

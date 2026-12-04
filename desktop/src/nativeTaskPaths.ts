import { invoke } from "@tauri-apps/api/core";
export type PickerKind = "files" | "folder";

export type NativePathBridge = {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
};

const defaultBridge: NativePathBridge = { invoke: (command, args) => invoke(command, args) };

export function parsePickedTaskPaths(value: unknown): string[] {
  if (!Array.isArray(value) || value.some((path) => typeof path !== "string")) {
    throw new Error("Finn returned an invalid file selection.");
  }
  return value;
}

export async function pickTaskPaths(
  kind: PickerKind,
  bridge: NativePathBridge = defaultBridge,
): Promise<string[]> {
  const value = await bridge.invoke<unknown>("pick_task_paths", { kind });
  return parsePickedTaskPaths(value);
}

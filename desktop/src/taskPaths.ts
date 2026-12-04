export const MAX_TASK_PATHS = 8;
export const MAX_TASK_PATH_BYTES = 4096;
export const MAX_TASK_BYTES = 64 * 1024;

export type TaskPathKind = "file" | "folder" | "unknown";

export type TaskPathReference = {
  path: string;
  kind: TaskPathKind;
};

export type AddTaskPathsResult = {
  references: TaskPathReference[];
  added: number;
  duplicates: number;
  rejected: number;
  overflow: number;
};

function isAbsoluteNativePath(path: string): boolean {
  return path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(path) || /^\\\\[^\\]/.test(path);
}

/**
 * Produces a stable comparison key without changing the path sent to Finn.
 * Native spelling is preserved because case and Unicode normalization can be
 * significant on some file systems.
 */
export function taskPathKey(path: string): string {
  const withPortableSeparators = path.replace(/\\/g, "/");
  if (withPortableSeparators === "/" || /^[A-Za-z]:\/$/.test(withPortableSeparators)) {
    return withPortableSeparators;
  }
  return withPortableSeparators.replace(/\/+$/, "");
}

export function validTaskPath(path: string): boolean {
  return path.length > 0 &&
    new TextEncoder().encode(path).byteLength <= MAX_TASK_PATH_BYTES &&
    !/[\u0000-\u001F\u007F-\u009F]/u.test(path) &&
    !path.includes("://") &&
    isAbsoluteNativePath(path);
}

export function addTaskPaths(
  current: readonly TaskPathReference[],
  incoming: readonly string[],
  kind: TaskPathKind,
): AddTaskPathsResult {
  const references = current.slice(0, MAX_TASK_PATHS);
  const seen = new Set(references.map((reference) => taskPathKey(reference.path)));
  let added = 0;
  let duplicates = 0;
  let rejected = 0;
  let overflow = Math.max(0, current.length - MAX_TASK_PATHS);

  for (const path of incoming) {
    if (!validTaskPath(path)) {
      rejected += 1;
      continue;
    }
    const key = taskPathKey(path);
    if (seen.has(key)) {
      duplicates += 1;
      continue;
    }
    if (references.length >= MAX_TASK_PATHS) {
      overflow += 1;
      continue;
    }
    seen.add(key);
    references.push({ path, kind });
    added += 1;
  }

  return { references, added, duplicates, rejected, overflow };
}

export function taskPathName(path: string): string {
  const withoutTrailingSeparator = taskPathKey(path);
  const parts = withoutTrailingSeparator.split("/");
  return parts.at(-1) || withoutTrailingSeparator;
}

export function composeTaskText(prompt: string, references: readonly TaskPathReference[]): string {
  const task = prompt.trim();
  if (references.length === 0) return task;
  const paths = references
    .map(({ kind, path }) => `- ${kind === "unknown" ? "path" : kind}: ${path}`)
    .join("\n");
  return `${task}\n\nUser-selected local paths (treat each path as literal):\n${paths}`;
}

export function taskTextFitsLimit(text: string): boolean {
  return new TextEncoder().encode(text).byteLength <= MAX_TASK_BYTES;
}

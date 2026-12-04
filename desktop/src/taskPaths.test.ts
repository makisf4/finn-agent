import { describe, expect, it } from "vitest";
import {
  MAX_TASK_PATH_BYTES,
  MAX_TASK_PATHS,
  MAX_TASK_BYTES,
  addTaskPaths,
  composeTaskText,
  taskPathKey,
  taskPathName,
  taskTextFitsLimit,
  validTaskPath,
} from "./taskPaths";

describe("task path references", () => {
  it("accepts absolute Unix, drive, and UNC paths without changing their spelling", () => {
    const paths = ["/Users/A/My File.pdf", "C:\\Work\\Report.docx", "\\\\server\\share\\data.csv"];
    const result = addTaskPaths([], paths, "file");

    expect(result.references.map((reference) => reference.path)).toEqual(paths);
    expect(result.added).toBe(3);
    expect(result.rejected).toBe(0);
  });

  it("rejects relative, multiline, NUL, empty, and overlong values", () => {
    const paths = [
      "relative.txt",
      "/tmp/a\nb.txt",
      "/tmp/a\tb.txt",
      "/tmp/a\0b.txt",
      "",
      `/${"é".repeat(MAX_TASK_PATH_BYTES / 2)}`,
      "C://host/path.txt",
    ];

    expect(paths.map(validTaskPath)).toEqual([false, false, false, false, false, false, false]);
    expect(addTaskPaths([], paths, "unknown").rejected).toBe(paths.length);
  });

  it("deduplicates separator variants and keeps at most eight references", () => {
    const initial = [{ path: "C:\\Work\\one.txt", kind: "file" as const }];
    const incoming = ["C:/Work/one.txt", ...Array.from({ length: 10 }, (_, index) => `/tmp/${index}.txt`)];
    const result = addTaskPaths(initial, incoming, "file");

    expect(result.references).toHaveLength(MAX_TASK_PATHS);
    expect(result.duplicates).toBe(1);
    expect(result.overflow).toBe(3);
  });

  it("uses portable display names and preserves exact paths in submitted text", () => {
    expect(taskPathKey("C:\\Work\\Draft\\")).toBe("C:/Work/Draft");
    expect(taskPathName("C:\\Work\\Draft\\report.pdf")).toBe("report.pdf");
    expect(composeTaskText("Summarize these", [
      { path: "/Users/A/My Report.pdf", kind: "file" },
      { path: "/Users/A/Research", kind: "folder" },
      { path: "/Users/A/Dropped item", kind: "unknown" },
    ])).toBe(
      "Summarize these\n\nUser-selected local paths (treat each path as literal):\n" +
      "- file: /Users/A/My Report.pdf\n- folder: /Users/A/Research\n- path: /Users/A/Dropped item",
    );
  });

  it("enforces the 64 KB task bound on the composed UTF-8 payload", () => {
    expect(taskTextFitsLimit("a".repeat(MAX_TASK_BYTES))).toBe(true);
    expect(taskTextFitsLimit("a".repeat(MAX_TASK_BYTES + 1))).toBe(false);
    expect(taskTextFitsLimit("é".repeat(MAX_TASK_BYTES / 2))).toBe(true);
    expect(taskTextFitsLimit(`é${"a".repeat(MAX_TASK_BYTES - 1)}`)).toBe(false);

    const composed = composeTaskText("a".repeat(MAX_TASK_BYTES), [
      { path: "/tmp/report.pdf", kind: "file" },
    ]);
    expect(taskTextFitsLimit(composed)).toBe(false);
  });
});

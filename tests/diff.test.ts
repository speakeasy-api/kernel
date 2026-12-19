import { expect, test } from "bun:test";
import { diffLines, diffStats, patchDiffs } from "../src/lib/diff";

test("reports a changed line as a deletion followed by an addition", () => {
  const lines = diffLines("a\nb\nc\n", "a\nB\nc\n");
  expect(lines).toEqual([
    { type: "ctx", text: "a", line: 1 },
    { type: "del", text: "b", line: 2 },
    { type: "add", text: "B", line: 2 },
    { type: "ctx", text: "c", line: 3 },
  ]);
  expect(diffStats(lines)).toEqual({ added: 1, removed: 1 });
});

test("treats a missing old text as a new file", () => {
  const lines = diffLines(null, "one\ntwo");
  expect(diffStats(lines)).toEqual({ added: 2, removed: 0 });
  expect(lines.every((line) => line.type === "add")).toBe(true);
});

test("collapses unchanged runs outside the context window", () => {
  const before = Array.from({ length: 20 }, (_, i) => `line ${i + 1}`);
  const after = [...before];
  after[9] = "changed";
  const lines = diffLines(before.join("\n"), after.join("\n"), 2);
  expect(lines[0]).toEqual({ type: "gap", hidden: 7 });
  expect(lines[lines.length - 1]).toEqual({ type: "gap", hidden: 8 });
  expect(lines.filter((line) => line.type === "ctx")).toHaveLength(4);
});

test("returns nothing for identical text", () => {
  expect(diffLines("same\n", "same\n")).toEqual([]);
});

test("reads a git patch into per-file lines", () => {
  const files = patchDiffs(
    [
      "diff --git a/x.ts b/x.ts",
      "--- a/x.ts",
      "+++ b/x.ts",
      "@@ -4,2 +4,2 @@ context",
      " same",
      "-old",
      "+new",
      "diff --git a/y.ts b/y.ts",
      "@@ -0,0 +1 @@",
      "+added",
    ].join("\n"),
  );
  expect(files.map((f) => f.path)).toEqual(["x.ts", "y.ts"]);
  expect(files[0].lines).toEqual([
    { type: "ctx", text: "same", line: 4 },
    { type: "del", text: "old", line: 5 },
    { type: "add", text: "new", line: 5 },
  ]);
  expect(files[1].lines).toEqual([{ type: "add", text: "added", line: 1 }]);
});

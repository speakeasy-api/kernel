export type DiffLine =
  | { type: "add" | "del" | "ctx"; text: string; line: number }
  | { type: "gap"; hidden: number };

// Beyond this many cells the LCS table gets too large to build on every render.
const maxCells = 4_000_000;

function split(text: string | null | undefined) {
  if (!text) return [];
  const lines = text.split("\n");
  if (lines[lines.length - 1] === "") lines.pop();
  return lines;
}

/** Line-level diff of a tool's old and new text, with unchanged runs collapsed. */
export function diffLines(
  oldText: string | null | undefined,
  newText: string | null | undefined,
  context = 3,
): DiffLine[] {
  const a = split(oldText);
  const b = split(newText);
  const full: Exclude<DiffLine, { type: "gap" }>[] = [];

  if (a.length * b.length > maxCells) {
    a.forEach((text, i) => full.push({ type: "del", text, line: i + 1 }));
    b.forEach((text, i) => full.push({ type: "add", text, line: i + 1 }));
  } else {
    const width = b.length + 1;
    const lcs = new Uint32Array((a.length + 1) * width);
    for (let i = a.length - 1; i >= 0; i--)
      for (let j = b.length - 1; j >= 0; j--)
        lcs[i * width + j] =
          a[i] === b[j]
            ? lcs[(i + 1) * width + j + 1] + 1
            : Math.max(lcs[(i + 1) * width + j], lcs[i * width + j + 1]);
    let i = 0;
    let j = 0;
    while (i < a.length || j < b.length) {
      if (i < a.length && j < b.length && a[i] === b[j]) {
        full.push({ type: "ctx", text: b[j], line: j + 1 });
        i++;
        j++;
      } else if (
        j < b.length &&
        (i >= a.length || lcs[i * width + j + 1] > lcs[(i + 1) * width + j])
      ) {
        full.push({ type: "add", text: b[j], line: j + 1 });
        j++;
      } else {
        full.push({ type: "del", text: a[i], line: i + 1 });
        i++;
      }
    }
  }

  const keep = full.map(() => false);
  full.forEach((entry, index) => {
    if (entry.type === "ctx") return;
    for (
      let k = Math.max(0, index - context);
      k <= Math.min(full.length - 1, index + context);
      k++
    )
      keep[k] = true;
  });

  const result: DiffLine[] = [];
  let hidden = 0;
  full.forEach((entry, index) => {
    if (keep[index]) {
      if (hidden) result.push({ type: "gap", hidden });
      hidden = 0;
      result.push(entry);
    } else hidden++;
  });
  if (hidden && result.length) result.push({ type: "gap", hidden });
  return result;
}

export function diffStats(lines: DiffLine[]) {
  let added = 0;
  let removed = 0;
  for (const line of lines) {
    if (line.type === "add") added++;
    else if (line.type === "del") removed++;
  }
  return { added, removed };
}

/** Reads the `diff --git` sections of a Git patch into per-file line lists. */
export function patchDiffs(patch: string) {
  const files: { path?: string; lines: DiffLine[] }[] = [];
  let current: { path?: string; lines: DiffLine[] } | null = null;
  let oldLine = 0;
  let newLine = 0;
  for (const raw of patch.split("\n")) {
    if (raw.startsWith("diff --git ")) {
      current = { path: raw.split(" b/").pop() || undefined, lines: [] };
      files.push(current);
      continue;
    }
    const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw);
    if (hunk) {
      current ??= (files.push({ lines: [] }), files[files.length - 1]);
      oldLine = Number(hunk[1]);
      newLine = Number(hunk[2]);
      continue;
    }
    if (!current || oldLine + newLine === 0) continue;
    if (raw.startsWith("+++ ")) {
      const path = raw.slice(4).replace(/^b\//, "");
      if (path !== "/dev/null") current.path = path;
    } else if (raw.startsWith("--- ")) continue;
    else if (raw.startsWith("+"))
      current.lines.push({ type: "add", text: raw.slice(1), line: newLine++ });
    else if (raw.startsWith("-"))
      current.lines.push({ type: "del", text: raw.slice(1), line: oldLine++ });
    else if (raw.startsWith(" ")) {
      current.lines.push({ type: "ctx", text: raw.slice(1), line: newLine });
      oldLine++;
      newLine++;
    }
  }
  return files;
}

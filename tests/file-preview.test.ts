import { expect, test } from "bun:test";
import { highlightFile, isHtml, isMarkdown, lineRange, linkedPath } from "../src/lib/filePreview";

test("preview links resolve relative to the document, preserving escaped paths and line references", () => {
  const href = "../src/My%20Module.rs#L234-L249";
  expect(linkedPath(href, "/work/a#b/docs")).toBe("/work/a#b/src/My Module.rs");
  expect(lineRange(href)).toEqual({ start: 234, end: 249 });
  expect(lineRange("src/main.py#L18")).toEqual({ start: 18, end: 18 });
  expect(linkedPath("Dockerfile", "/work")).toBe("/work/Dockerfile");
  expect(linkedPath("./lib.rs", "C:\\project")).toBe("C:/project/lib.rs");
  expect(linkedPath("file:///tmp/a%23b.md#L1")).toBe("/tmp/a#b.md");
  for (const href of ["https://example.org/code.rs", "file://other/home/test", "//other/test", "x%2Fy", "%00", "#section"])
    expect(linkedPath(href, "/work")).toBeUndefined();
  expect(isHtml("demo.html")).toBe(true);
  expect(isHtml("/work/index.HTM")).toBe(true);
  expect(isHtml("demo.html.txt")).toBe(false);
  expect(isMarkdown("SKILL.MD")).toBe(true);
  expect(isMarkdown("README.markdown")).toBe(true);
});

test("source preview loads Highlight.js languages, escapes HTML, and falls back to unformatted text", async () => {
  for (const [name, source] of [
    ["main.rs", "fn run() {}"], ["view.tsx", "const value = 42"], ["script.py", "def run(): pass"],
    ["Main.kt", "fun main() {}"], ["Dockerfile", "FROM scratch"], ["example.rnlt", "return true"],
  ]) expect(await highlightFile(name, source)).toContain("hljs-");
  expect(await highlightFile("demo.html", "<script>alert(1)</script>")).not.toContain("<script>");
  expect(await highlightFile("example.unknown", "<script>bad()</script>")).toBeUndefined();
  expect(await highlightFile("big.js", "a".repeat(200001))).toBeUndefined();
});

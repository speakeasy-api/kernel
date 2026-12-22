import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { MarkdownMessage } from "../src/components/prompt/MarkdownMessage";

function render(url: string) {
  return renderToStaticMarkup(
    createElement(MarkdownMessage, { role: "assistant", content: `[Open](${url})` }),
  );
}

test("local links retain the URL and expose the decoded path for copying", () => {
  for (const url of ["file:///Users/me/My%20Demo.html", "/Users/me/My%20Demo.html"]) {
    const html = render(url);
    expect(html).toContain(`href="${url}"`);
    expect(html).toContain('title="/Users/me/My Demo.html"');
    expect(html).toContain("Copy path");
  }
});

test("web links stay external and invalid or nonlocal file links stay inert", () => {
  expect(render("https://example.org")).toContain('href="https://example.org"');
  for (const url of ["javascript:alert(1)", "file://server/share", "file:///bad%xx", "//host/share"]) {
    expect(render(url)).not.toContain("href=");
  }
});

test("Mermaid fences retain escaped source before the diagram loads", () => {
  const content = "```mermaid\nflowchart LR\nA --> B\n```";
  const html = renderToStaticMarkup(createElement(MarkdownMessage, { role: "assistant", content }));
  expect(html).toContain('<pre><code class="language-mermaid">flowchart LR\nA --&gt; B');
});

test("local files use type icons until image thumbnails are available", () => {
  for (const [url, kind] of [
    ["file:///tmp/demo.HTML", "html"],
    ["/tmp/report.pdf#page=2", "pdf"],
    ["/tmp/plot.svg", "image"],
    ["/tmp/screenshot.png", "image"],
    ["/tmp/notes.md", "file"],
  ]) {
    const html = render(url);
    expect(html).toContain(`class="file-link file-${kind}"`);
    expect(html).toContain('<svg aria-hidden="true"');
    expect(html).toContain("Open");
  }
  expect(render("https://example.org/image.png")).not.toContain("file-link");
});

test("relative file links use the session directory and keep their label", () => {
  const html = renderToStaticMarkup(createElement(MarkdownMessage, {
    role: "assistant",
    cwd: "/work/project",
    content: "[Final report](./exports/My%20Report.pdf)",
  }));
  expect(html).toContain('title="/work/project/exports/My Report.pdf"');
  expect(html).toContain("Final report");
});

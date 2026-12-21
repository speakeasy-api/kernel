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

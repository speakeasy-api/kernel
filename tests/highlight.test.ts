import { expect, test } from "bun:test";
import { highlight } from "../src/lib/highlight";

test("runlet colours keywords, calls, strings, and comments, and escapes markup", () => {
  const html = highlight('# note\nrows = tools.read("<a>")\nif (rows) { return { ok: true } }', "runlet") ?? "";
  expect(html).toContain('<span class="hljs-comment"># note</span>');
  expect(html).toContain('<span class="hljs-title function_">tools.read</span>');
  expect(html).toContain("&lt;a&gt;");
  expect(html).toContain('<span class="hljs-keyword">if</span>');
  expect(html).toContain('<span class="hljs-keyword">return</span>');
  expect(html).toContain('<span class="hljs-attr">ok</span>');
  expect(html).toContain('<span class="hljs-literal">true</span>');
});

test("json is coloured", () => {
  expect(highlight('{"a": 1}', "json")).toContain('<span class="hljs-attr">&quot;a&quot;</span>');
});

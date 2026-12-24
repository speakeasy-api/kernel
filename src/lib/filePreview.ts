import { maxHighlighted, runlet } from "./highlight";

export function linkedPath(href: string, cwd?: string) {
  if (!href || /^(?:#|\?|\/\/)/.test(href)) return;
  try {
    if (!/^file:\/\/|^\//i.test(href)) {
      if (!cwd || /^[\w+.-]+:/.test(href)) return;
      const base = cwd.replace(/\\/g, "/").replace(/\/$/, "");
      href = `file://${base.startsWith("/") ? "" : "/"}${encodeURI(base).replace(/#/g, "%23").replace(/\?/g, "%3F")}/${href}`;
    }
    const url = new URL(href, "file:///");
    if (url.hostname || /%2f|%5c/i.test(url.pathname)) return;
    const path = decodeURIComponent(url.pathname);
    if (path.includes("\\") || path.includes("\0") || path.startsWith("//")) return;
    return path.replace(/^\/([a-z]:\/)/i, "$1");
  } catch {
    return;
  }
}

export function lineRange(href: string) {
  const match = /#L(\d+)(?:-L?(\d+))?$/i.exec(href);
  if (!match || !Number(match[1])) return;
  const start = Number(match[1]);
  return { start, end: Math.max(start, Number(match[2] ?? start)) };
}

export function isHtml(path: string) {
  return /\.html?$/i.test(path);
}

export function isMarkdown(path: string) {
  return /\.(md|mdx|markdown|mdown|mkd|mkdn)$/i.test(path);
}

const aliases: Record<string, string> = {
  vue: "xml", svelte: "xml", astro: "xml", svg: "xml", asm: "x86asm", zsh: "bash", bashrc: "bash",
  zshrc: "bash", env: "bash", mts: "typescript", cts: "typescript", cjs: "javascript", jsonc: "json",
  jsonl: "json", h: "cpp", mm: "objectivec", m: "objectivec", gradle: "groovy", rb: "ruby",
  gemfile: "ruby", rakefile: "ruby", cmakelists: "cmake", gnumakefile: "makefile", containerfile: "dockerfile",
};

export async function highlightFile(path: string, text: string) {
  if (!text || text.length > maxHighlighted) return;
  const name = path.split("/").pop()!.toLowerCase();
  const key = name === "cmakelists.txt" || name.startsWith("dockerfile.") ? name.split(".")[0] : name.split(".").pop()!;
  const language = isMarkdown(path) ? "markdown" : aliases[key] ?? key;
  if (language === "txt") return;
  // Load the full language catalog only when a source file is opened.
  const { default: hljs } = await import("highlight.js");
  if (!hljs.getLanguage("runlet")) hljs.registerLanguage("runlet", runlet);
  if (!hljs.getLanguage(language)) return;
  return hljs.highlight(text, { language, ignoreIllegals: true }).value;
}

import hljs from "highlight.js/lib/core";
import json from "highlight.js/lib/languages/json";
import type { HLJSApi, Language } from "highlight.js";

const runletKeywords = "return for in after boundary retry catch if else fold skip break assert fail and or not";

/**
 * Runlet, the language of Kit's `compose` scripts. Ported from the grammar the
 * Runlet repository ships for editors (`editors/vscode/syntaxes`, `editors/vim`).
 */
export function runlet(api: HLJSApi): Language {
  const name = /[A-Za-z_\u0080-￿][\w\u0080-￿]*/.source;
  const string = (quote: string) => ({
    className: "string",
    begin: quote,
    end: quote,
    contains: [api.BACKSLASH_ESCAPE],
  });
  return {
    name: "Runlet",
    aliases: ["rnlt"],
    keywords: { keyword: runletKeywords, literal: "true false null" },
    contains: [
      api.COMMENT("#", "$"),
      api.C_LINE_COMMENT_MODE,
      string('"'),
      string("'"),
      string("`"),
      { className: "number", match: /\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b/ },
      {
        // A call: `name(` or `tools.read(`, but not `if (`.
        className: "title.function",
        match: new RegExp(`\\b(?!(?:${runletKeywords.split(" ").join("|")})\\b)${name}(?:\\.${name})*(?=\\s*\\()`),
      },
      { className: "attr", match: new RegExp(`${name}(?=\\s*:)`) },
      { className: "variable", match: new RegExp(`^\\s*${name}(?=\\s*=(?!=))`, "m") },
    ],
  };
}

hljs.registerLanguage("json", json);
hljs.registerLanguage("runlet", runlet);

// Beyond this, colouring costs more than it helps and the text is shown plain.
export const maxHighlighted = 200_000;

/** Escaped, coloured HTML for a block of code, or null to render it as plain text. */
export function highlight(code: string, language: "json" | "runlet") {
  if (code.length > maxHighlighted) return null;
  try {
    return hljs.highlight(code, { language, ignoreIllegals: true }).value;
  } catch {
    return null;
  }
}

//! Shared background lexer for fenced code and virtualized source previews.
use super::{HighlightStyle, Highlights};
use crate::{
    BG, GREEN, HOVER, PANEL, RED, TX, diff,
    settings::{self, themed},
};
use gpui_kit::{Hsla, Rgba};
use std::{collections::HashMap, sync::LazyLock};
use two_face::{
    re_exports::syntect::{easy::HighlightLines, parsing::SyntaxSet},
    theme::{EmbeddedLazyThemeSet, EmbeddedThemeName},
};

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
static THEMES: LazyLock<EmbeddedLazyThemeSet> = LazyLock::new(two_face::theme::extra);

// rustdoc flags, pandoc classes and language-* are often pasted into chats.
pub(super) fn fence_language(info: &str) -> &str {
    let token = info
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(['{', '}'])
        .trim_start_matches('.');
    let token = token.strip_prefix("language-").unwrap_or(token);
    token.split([',', ':']).next().unwrap_or("")
}

fn alias(language: &str) -> &str {
    match language {
        "rs" => "rust",
        "shell" | "shellscript" | "sh" | "zsh" | "console" => "bash",
        "typescriptreact" | "jsx" | "javascriptreact" => "tsx",
        "mts" | "cts" => "ts",
        "mjs" | "cjs" | "node" => "js",
        "jsonc" | "jsonl" | "ndjson" => "json",
        "py3" | "python3" => "python",
        "golang" => "go",
        "csharp" => "cs",
        "cpp" => "c++",
        "objective-c" | "objc" => "m",
        "objective-c++" | "objcpp" => "mm",
        "kotlin" | "kts" => "kt",
        "docker" => "dockerfile",
        "postgresql" | "postgres" | "mysql" | "sqlite" => "sql",
        "protobuf" => "proto",
        "gql" => "graphql",
        _ => language,
    }
}

pub(crate) struct Highlighter {
    state: HighlightLines<'static>,
    offset: usize,
    light: bool,
    // The ground that leaves text the least contrast, as a luminance.
    ground: f32,
    // A theme has a few dozen colors, and each is adjusted once.
    inks: HashMap<u32, Hsla>,
}

/// The least favorable ground that code is drawn on: the page, a panel, or a
/// changed or picked line. Lexing has no window thread to ask for the theme.
fn ground(light: bool) -> f32 {
    let page = themed(BG, light);
    let tints = [
        (GREEN, diff::PICKED),
        (RED, diff::PICKED),
        (TX, diff::PICKED),
    ]
    .map(|(color, amount)| page.blend(themed(color, light).opacity(amount)));
    let grounds = [BG, PANEL, HOVER].map(|c| themed(c, light));
    let all = grounds.into_iter().chain(tints).map(settings::luminance);
    if light {
        all.fold(1., f32::min)
    } else {
        all.fold(0., f32::max)
    }
}

/// The closest color to the theme's own that can be read on every ground.
/// Themes set comments too faint to read.
fn ink(color: u32, light: bool, ground: f32) -> Rgba {
    let from = gpui_kit::rgb(color);
    let end = if light { 0. } else { 1. };
    let mix = |amount: f32| {
        let part = |c: f32| c + (end - c) * amount;
        Rgba {
            r: part(from.r),
            g: part(from.g),
            b: part(from.b),
            a: 1.,
        }
    };
    (0..20)
        .map(|step| mix(step as f32 / 20.))
        .find(|c| settings::contrast(settings::luminance(*c), ground) >= settings::READABLE)
        .unwrap_or_else(|| mix(1.))
}

impl Highlighter {
    pub(crate) fn new(language: &str, light: bool) -> Option<Self> {
        let language = language.to_ascii_lowercase();
        let syntax = SYNTAXES.find_syntax_by_token(alias(&language))?;
        let theme = THEMES.get(if light {
            EmbeddedThemeName::Github
        } else {
            EmbeddedThemeName::OneHalfDark
        });
        Some(Self {
            state: HighlightLines::new(syntax, theme),
            offset: 0,
            light,
            ground: ground(light),
            inks: HashMap::new(),
        })
    }

    /// Colors of one line that follows the lines before it. A diff shows pieces
    /// of a file, so there is no complete source to batch.
    pub(crate) fn line(&mut self, line: &str) -> Highlights {
        self.offset = 0;
        self.batch(line, 1).0
    }

    // Keep parser state across batches (e.g. Rust block comments). Offsets are
    // bytes in the complete displayed source, not line-local character counts.
    pub(crate) fn batch(&mut self, source: &str, lines: usize) -> (Highlights, bool) {
        let mut spans: Highlights = Vec::new();
        for line in source[self.offset..].split_inclusive('\n').take(lines) {
            let mut start = self.offset;
            self.offset += line.len();
            // Don't let a single minified line monopolize the regex engine.
            if line.len() > 8192 {
                continue;
            }
            let Ok(tokens) = self.state.highlight_line(line, &SYNTAXES) else {
                continue;
            };
            for (style, token) in tokens {
                let end = start + token.len();
                let c = style.foreground;
                let c = u32::from_be_bytes([0, c.r, c.g, c.b]);
                let (light, ground) = (self.light, self.ground);
                let ink = self
                    .inks
                    .entry(c)
                    .or_insert_with(|| ink(c, light, ground).into());
                let color = Some(*ink);
                if let Some((range, prev)) = spans.last_mut()
                    && range.end == start
                    && prev.color == color
                {
                    range.end = end;
                } else if end > start {
                    spans.push((
                        start..end,
                        HighlightStyle {
                            color,
                            ..Default::default()
                        },
                    ));
                }
                start = end;
            }
        }
        (spans, self.offset < source.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_fence_and_file_resolve_to_the_same_grammar() {
        let code = "pub fn greeting() -> &'static str { \"💡\" } // note";
        for light in [false, true] {
            let (file, _) = Highlighter::new("rs", light).unwrap().batch(code, 1);
            assert!(file.len() >= 5);
            for label in [
                "Rust",
                "rust,no_run",
                "{.rust #test}",
                "language-rust",
                "rs title=demo",
            ] {
                let (fence, _) = Highlighter::new(fence_language(label), light)
                    .unwrap()
                    .batch(code, 1);
                assert_eq!(file, fence);
            }
        }
    }

    #[test]
    fn every_token_can_be_read_on_every_ground() {
        let code = "// note\n/* more */\n#[derive(Debug)]\npub struct A<'a> { b: &'a str }\nfn f() -> u8 { let s = \"x\\n\"; 42 + CONST }\n";
        for light in [false, true] {
            let ground = super::ground(light);
            let mut lexer = Highlighter::new("rs", light).unwrap();
            let (spans, _) = lexer.batch(code, 9);
            assert!(spans.len() > 10);
            for (range, style) in &spans {
                let ink = settings::luminance(Rgba::from(style.color.unwrap()));
                let ratio = settings::contrast(ink, ground);
                // Converting between color models can lose a little.
                assert!(
                    ratio >= 4.48,
                    "{} light={light}: {ratio:.2}",
                    &code[range.clone()]
                );
            }
            // A theme can hold colors that this sample never shows.
            for color in [0x5c6370, 0x969896, 0x000000, 0xffffff, 0x61afef] {
                let ratio = settings::contrast(
                    settings::luminance(super::ink(color, light, ground)),
                    ground,
                );
                assert!(ratio >= settings::READABLE, "{color:06x} light={light}");
            }
        }
    }

    #[test]
    fn large_previews_keep_multiline_state_and_byte_offsets() {
        let prefix =
            "// Rust preview of a file beyond the old 200KB preview cutoff.\n".repeat(3500);
        let source = format!("{prefix}/* comment\ncontinued */ let β = 42;");
        let mut lexer = Highlighter::new("rs", false).unwrap();
        let (first, more) = lexer.batch(&source, 3501);
        assert!(more);
        let (last, more) = lexer.batch(&source, 1);
        assert!(!more);
        assert_eq!(last[0].0.start, prefix.len() + "/* comment\n".len());
        assert_eq!(first.last().unwrap().1.color, last[0].1.color);
        assert_eq!(last.last().unwrap().0.end, source.len());
        assert!(
            last.iter()
                .all(|(range, _)| source.get(range.clone()).is_some())
        );
    }

    #[test]
    fn expanded_grammars_produce_distinct_token_colors() {
        for (lang, code) in [
            ("toml", "name = \"Kernel\""),
            ("ts", "const a: number = 5;"),
            ("tsx", "const x = <div>Welcome</div>;"),
            ("swift", "let name: String = \"Kernel\""),
            ("kt", "fun main() { println(42) }"),
            ("zig", "const x: usize = 5;"),
        ] {
            let (tokens, _) = Highlighter::new(lang, false).unwrap().batch(code, 1);
            assert!(tokens.len() > 1, "{lang}");
        }
    }

    #[test]
    fn extended_languages_resolve() {
        for language in [
            "rust",
            "rs",
            "swift",
            "kt",
            "toml",
            "ts",
            "tsx",
            "jsx",
            "dockerfile",
            "vue",
            "svelte",
            "graphql",
            "bash",
            "zsh",
            "zig",
            "go",
            "python",
            "cpp",
            "csharp",
            "objective-c",
            "yml",
            "sql",
            "proto",
            "dart",
            "terraform",
            "dotenv",
        ] {
            assert!(Highlighter::new(language, false).is_some(), "{language}");
        }
        assert!(Highlighter::new("unknown-language", false).is_none());
    }
}

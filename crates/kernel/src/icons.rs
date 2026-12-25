//! Kernel icon geometry. Unlike the bundled GPUI icons,
//! these use a 16-point grid with butt caps and miter joins.
pub(super) fn svg(name: &str) -> Option<&'static [u8]> {
    macro_rules! glyph {
        ($body:literal) => {
            concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.25">"#,
                $body,
                "</svg>"
            ).as_bytes()
        };
    }
    Some(match name {
        "monitor" => glyph!(r#"<path d="M1.5 2.5h13v9h-13zM8 11.5v2.5M5 14h6"/>"#),
        "phone" => glyph!(r#"<path d="M4 1.5h8v13H4zM7 12h2"/>"#),
        "grid" => glyph!(
            r#"<path d="M2 2h4.5v4.5H2zM9.5 2H14v4.5H9.5zM2 9.5h4.5V14H2zM9.5 9.5H14V14H9.5z"/>"#
        ),
        "qr" => {
            glyph!(r#"<path d="M2 2h4v4H2zM10 2h4v4h-4zM2 10h4v4H2zM10 9v2h2v3h2M14 9v2M9 14h1"/>"#)
        }
        "refresh" => glyph!(r#"<path d="M14 6a6 6 0 1 0 0 4M14 2v4h-4"/>"#),
        "warning" => {
            glyph!(r#"<path d="M8 1.75 15 14H1Z M8 6v3.5m0 1.5v1" stroke-linejoin="round"/>"#)
        }
        "info" => glyph!(r#"<circle cx="8" cy="8" r="6.25"/><path d="M8 7v4.5M8 4.25v1.5"/>"#),
        "error" => glyph!(r#"<circle cx="8" cy="8" r="6.25"/><path d="m5.5 5.5 5 5m0-5-5 5"/>"#),
        "sliders" => glyph!(r#"<path d="M2 5h3m3 0h6M2 11h6m3 0h3M5 3.5h3v3H5zM8 9.5h3v3H8z"/>"#),
        "plus" => glyph!(r#"<path d="M8 3v10M3 8h10"/>"#),
        "search" => glyph!(r#"<circle cx="7" cy="7" r="4.5"/><path d="M10.5 10.5 14 14"/>"#),
        "sidebar" | "panel-left" | "panel-left-open" => {
            glyph!(r#"<rect x="2" y="3" width="12" height="10"/><path d="M6 3v10"/>"#)
        }
        "panel" | "panel-right" => {
            glyph!(r#"<rect x="2" y="3" width="12" height="10"/><path d="M10 3v10"/>"#)
        }
        "changes" => glyph!(r#"<path d="M3 1.5h10v13H3zM8 4v4M6 6h4M6 11h4"/>"#),
        "pencil" => glyph!(r#"<path d="m3 13 1-3.5L10.5 3 13 5.5 6.5 12z"/>"#),
        "fork" => glyph!(
            r#"<circle cx="4.5" cy="4" r="1.5"/><circle cx="11.5" cy="4" r="1.5"/><circle cx="8" cy="12.5" r="1.5"/><path d="M4.5 5.5V7c0 1 .8 1.5 1.5 1.5h4c.7 0 1.5-.5 1.5-1.5V5.5M8 8.5V11"/>"#
        ),
        "pin" => glyph!(r#"<path d="M5 2h6M6 2v5l-2.5 3h9L10 7V2M8 10v4.5"/>"#),
        "archive" => glyph!(r#"<path d="M2 2.5h12v3H2zM3 5.5V13h10V5.5M6.5 8h3"/>"#),
        "trash" => glyph!(r#"<path d="M3 4.5h10M6 4.5V3h4v1.5M4.5 4.5 5 13h6l.5-8.5"/>"#),
        "eye-off" => glyph!(
            r#"<path d="M1.5 8S4 3.75 8 3.75 14.5 8 14.5 8 12 12.25 8 12.25 1.5 8 1.5 8zM2.5 13.5l11-11"/><circle cx="8" cy="8" r="1.75"/>"#
        ),
        "external" => glyph!(r#"<path d="M4 12 12 4M6 4h6v6"/>"#),
        "more" => glyph!(
            r#"<path d="M2.5 7h2v2h-2zM7 7h2v2H7zM11.5 7h2v2h-2z" fill="currentColor" stroke="none"/>"#
        ),
        "x" => glyph!(r#"<path d="m4 4 8 8M12 4l-8 8"/>"#),
        "up" | "arrow-up" => glyph!(r#"<path d="M8 13V3M4 7l4-4 4 4"/>"#),
        "down" | "arrow-down" => glyph!(r#"<path d="M8 3v10M4 9l4 4 4-4"/>"#),
        "stop" => glyph!(r#"<rect x="4.5" y="4.5" width="7" height="7" fill="currentColor"/>"#),
        "check" => glyph!(r#"<path d="m3 8.5 3.5 3.5L13 5"/>"#),
        "chevron" | "chevron-right" => glyph!(r#"<path d="m6 4 4 4-4 4"/>"#),
        "chevron-left" => glyph!(r#"<path d="m10 4-4 4 4 4"/>"#),
        "copy" => {
            glyph!(r#"<rect x="5.5" y="5.5" width="8" height="8"/><path d="M10.5 5.5v-3h-8v8h3"/>"#)
        }
        "folder" => glyph!(r#"<path d="M2 4.5h4L7.5 6H14v7H2z"/>"#),
        "chevron-down" => glyph!(r#"<path d="m4 6 4 4 4-4"/>"#),
        // Save profile has a heavier outline than the shared icons.
        "bookmark" => glyph!(
            r#"<path d="M3.5 2h9v12L8 11l-4.5 3z" stroke-width="1.4" stroke-linejoin="round"/>"#
        ),
        _ => return None,
    })
}

//! Finds sessions by what was said in them. Kernel stores no transcripts, so this
//! reads the history that harnesses keep on this machine, and only for sessions
//! the caller names. Extracted text stays in memory and is never written to disk.
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

#[cfg(desktop)]
mod store;
#[cfg(desktop)]
pub(crate) use store::search;

/// Bytes of the message kept before and after a match.
const AROUND: usize = 160;

/// A literal, case-insensitive search. Any run of spaces matches any other, so
/// a phrase is found across a line break.
pub fn pattern(query: &str) -> Option<Regex> {
    let words: Vec<_> = query.split_whitespace().map(regex::escape).collect();
    if words.is_empty() {
        return None;
    }
    RegexBuilder::new(&words.join(r"\s+"))
        .case_insensitive(true)
        .build()
        .ok()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Found {
    /// Said by the user, rather than the agent.
    pub mine: bool,
    /// An exact piece of the message, so a viewer can find it again.
    pub text: String,
    /// How many messages match, including this one.
    pub count: usize,
}

/// The latest message that matches, with the text around the match. Messages
/// are pairs of whether the user said it, and what was said.
pub fn latest<'a>(
    messages: impl Iterator<Item = (bool, &'a str)>,
    pattern: &Regex,
) -> Option<Found> {
    let mut last = None;
    let mut count = 0;
    for (mine, text) in messages {
        if let Some(hit) = pattern.find(text) {
            count += 1;
            last = Some((mine, text, hit.range()));
        }
    }
    let (mine, text, range) = last?;
    let mut start = range.start.saturating_sub(AROUND);
    let mut end = (range.end + AROUND).min(text.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Some(Found {
        mine,
        text: text[start..end].to_owned(),
        count,
    })
}

/// What a search learned about one session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Found(Found),
    /// Its messages were searched and none match.
    Nothing,
    /// Its history is too large to read in full. The latest part has no match.
    Partial,
    /// The harness has no saved conversation with this ID here.
    Missing,
    /// Kernel does not know how this harness saves conversations.
    Unsupported,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_an_exact_piece_of_the_latest_match() {
        let pattern = pattern("seat  LOCK").unwrap();
        let long = format!("{}é seat\nlock é{}", "é".repeat(200), "é".repeat(200));
        let messages = [
            (true, "Why does the seat lock expire?"),
            (false, long.as_str()),
            (true, "Thanks"),
        ];
        let found = latest(messages.into_iter(), &pattern).unwrap();
        assert!(!found.mine);
        assert_eq!(found.count, 2);
        assert!(long.contains(&found.text) && pattern.is_match(&found.text));
        assert!(found.text.len() < 2 * AROUND + 20);
        assert_eq!(latest([(true, "seat")].into_iter(), &pattern), None);
        assert!(super::pattern("  ").is_none());
        assert!(!super::pattern("a.c").unwrap().is_match("abc"));
    }
}

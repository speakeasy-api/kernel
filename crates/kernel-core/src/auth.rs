//! Recognizing when an agent wants the user to sign in.
//!
//! ACP reserves JSON-RPC code -32000 for "Authentication required". Kit, Codex
//! and Claude Code use it that way, but JSON-RPC also leaves it to servers as a
//! generic error, and Claude Code uses it for accounts that signing in cannot
//! fix. Telling the user to sign in when that is not the problem hides the real
//! one, so the wording has to agree with the code.
#[cfg(desktop)]
use serde_json::Value;

/// Starts every sign-in failure. The agent's own error follows on a new line.
pub const REQUIRED: &str = "Agent authentication is required or failed.";

fn normalized(text: &str) -> String {
    // Pad with spaces so that phrases match whole words: "author" is not "auth".
    let words = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    format!(" {} ", words.join(" "))
}

fn mentions(text: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|p| text.contains(&format!(" {p} ")))
}

/// Text that asks for a sign-in on its own, whatever the error code.
pub fn asks_to_sign_in(text: &str) -> bool {
    let text = normalized(text);
    // Those belong to a tool server or a nested agent, not to this agent.
    !mentions(&text, &["mcp", "child authentication"])
        && (mentions(
            &text,
            &[
                "auth required",
                "authentication required",
                "authentication is required",
                "authentication error",
                "not logged in",
                "not signed in",
                "not authenticated",
                "login required",
                "login expired",
                "run login",
                "please log in",
                "please sign in",
                "invalid api key",
                "invalid x api key",
            ],
        ))
}

#[cfg(desktop)]
fn detail(error: &Value) -> String {
    let data = &error["data"];
    [
        &error["message"],
        data,
        &data["message"],
        &data["details"],
        &data["error"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .collect::<Vec<_>>()
    .join("\n")
}

#[cfg(desktop)]
pub(crate) fn required(error: &Value) -> bool {
    let text = detail(error);
    if asks_to_sign_in(&text) {
        return true;
    }
    let words = normalized(&text);
    error["code"] == -32000
        && !mentions(&words, &["mcp"])
        && (text.trim().is_empty()
            || error["data"]["methodId"].is_string()
            || mentions(
                &words,
                &[
                    "authentication",
                    "authenticate",
                    "credential",
                    "credentials",
                    "login",
                    "log in",
                    "sign in",
                ],
            ))
}

#[cfg(desktop)]
/// The error string for a failed agent request. It always has the original.
pub(crate) fn describe(error: &Value) -> String {
    let original = format!("Agent error: {error}");
    if required(error) {
        format!(
            "{REQUIRED} Sign in using the agent CLI outside Kernel (for Kit: kit auth login), then reconnect.\n{original}"
        )
    } else {
        original
    }
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recognizes_the_sign_in_errors_of_supported_agents() {
        for error in [
            json!({"code":-32000,"message":"Authentication required"}),
            json!({"code":-32000,"message":"Authentication required","data":{"methodId":"x"}}),
            json!({"code":-32000,"message":"opaque","data":{"methodId":"openai"}}),
            json!({"code":-32000}),
            // Claude Code
            json!({"code":-32000,"message":"Sign in with an API key or a Console account to use this integration."}),
            json!({"code":-32000,"message":"Not logged in · Please run /login"}),
            json!({"code":-32603,"message":"Login expired · Run /login to sign in again"}),
            // Kit
            json!({"code":-32603,"message":"Internal error","data":"openai_auth_required: run `kit auth login openai`"}),
            json!({"code":-32603,"message":"Internal error","data":{"details":"authentication_error: invalid x-api-key"}}),
        ] {
            assert!(required(&error), "{error}");
            let text = describe(&error);
            assert!(text.starts_with(REQUIRED));
            assert!(text.ends_with(&format!("\nAgent error: {error}")));
        }
    }

    #[test]
    fn other_errors_keep_their_own_message() {
        for error in [
            json!({"code":-32603,"message":"The author field is missing"}),
            json!({"code":-32603,"message":"Unauthorized file write outside the workspace"}),
            json!({"code":-32000,"message":"Unauthorized file write outside the workspace"}),
            json!({"code":-32603,"message":"Could not read credentials.json"}),
            json!({"code":-32603,"message":"fatal: Authentication failed for 'https://github.com/a/b.git'"}),
            // Generic JSON-RPC server errors
            json!({"code":-32000,"message":"Connection closed"}),
            json!({"code":-32000,"message":"Server error"}),
            // Signing in does not change what the account is allowed to use.
            json!({"code":-32000,"message":"This integration does not support using claude.ai subscriptions.","data":{"reason":"x"}}),
            // Somebody else's sign-in
            json!({"code":-32603,"data":"authentication required for MCP server linear"}),
            json!({"code":-32000,"message":"MCP authentication required"}),
            json!({"code":-32603,"data":"child authentication required (auth_required; codex); log in to the configured ACP harness"}),
        ] {
            assert!(!required(&error), "{error}");
            assert_eq!(describe(&error), format!("Agent error: {error}"));
        }
    }
}

//! Host-side invocation surface shared with the desktop ACP implementation.
use crate::{acp, discovery};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::broadcast;

/// Subscribe before dispatching: replay can arrive before `acp_connect` returns.
pub fn events(state: &acp::Backend) -> broadcast::Receiver<Value> {
    state.events()
}

struct Args(Value);

impl Args {
    // Move large prompt/media payloads out of the invocation rather than copying.
    fn take<T: DeserializeOwned>(&mut self, key: &str) -> Result<T, String> {
        let value = self
            .0
            .get_mut(key)
            .ok_or_else(|| format!("Missing argument: {key}"))?;
        serde_json::from_value(value.take()).map_err(|e| format!("Invalid argument {key}: {e}"))
    }

    fn optional<T: DeserializeOwned>(&mut self, key: &str) -> Result<Option<T>, String> {
        if self.0.get(key).is_none() {
            return Ok(None);
        }
        self.take(key)
    }
}

/// One backend per authenticated client. Only the named ACP operations cross
/// this boundary; machine-management commands stay local.
pub async fn dispatch(state: &acp::Backend, command: &str, args: Value) -> Result<Value, String> {
    let mut args = Args(args);
    match command {
        "discover_harnesses" => {
            let refresh = args.0["refresh"] == true;
            let found = discovery::discover_harnesses(args.take("names")?, refresh).await?;
            return serde_json::to_value(found).map_err(|e| e.to_string());
        }
        "acp_connect" => {
            return acp::connect(
                state,
                args.take("executable")?,
                args.take("args")?,
                args.take("cwd")?,
                args.take("attach")?,
                args.optional("sessionId")?,
                args.take("additionalDirectories")?,
                args.take("connectionId")?,
                serde_json::from_value(args.0["management"].take()).map_err(|e| e.to_string())?,
            )
            .await
        }
        "acp_management_notify" => state.management_notify(
            &args.take::<String>("connectionId")?,
            args.take::<Option<String>>("uri")?.as_deref(),
        )?,
        "acp_management_reply" => state.management_reply(
            &args.take::<String>("connectionId")?,
            &args.take::<String>("requestId")?,
            args.0["result"].take(),
            args.optional("error")?,
        )?,
        "acp_request" => {
            return acp::request(
                state,
                args.take("connectionId")?,
                args.take("method")?,
                args.take("params")?,
            )
            .await
        }
        "acp_cancel" => {
            acp::cancel(state, args.take("connectionId")?, args.take("sessionId")?).await?
        }
        "acp_disconnect" => acp::disconnect(state, args.take("connectionId")?).await?,
        "acp_approvals" => return state.approvals(args.optional("connectionId")?),
        "acp_set_approval" => state.set_approval(
            args.take("scope")?,
            args.take("enabled")?,
            args.optional("connectionId")?,
            args.optional("harnessKey")?,
            args.optional("minutes")?,
        )?,
        "acp_permission" => {
            acp::permission(
                state,
                args.take("connectionId")?,
                args.take("requestId")?,
                args.optional("optionId")?,
                args.optional("forceScope")?,
                args.optional("forceMinutes")?,
            )
            .await?
        }
        "acp_elicitation" => {
            acp::elicitation(
                state,
                args.take("connectionId")?,
                args.take("requestId")?,
                args.take("response")?,
            )
            .await?
        }
        "acp_list_sessions" => {
            return acp::acp_list_sessions(
                args.take("executable")?,
                args.take("args")?,
                args.take("cwd")?,
            )
            .await
            .map(Value::Array)
        }
        "acp_delete_session" => {
            acp::acp_delete_session(
                args.take("executable")?,
                args.take("args")?,
                args.take("cwd")?,
                args.take("sessionId")?,
            )
            .await?
        }
        "acp_read_text" => {
            return acp::acp_read_text(args.take("path")?)
                .await
                .map(Value::String)
        }
        "acp_preview_image" => {
            return acp::preview_image(args.take("root")?, args.take("path")?).await
        }
        "acp_read_media" => return acp::acp_read_media(args.take("path")?).await,
        "kit_cli" => {
            return acp::kit_cli(args.take("executable")?, args.take("args")?)
                .await
                .map(Value::String)
        }
        _ => return Err(format!("Unsupported host command: {command}")),
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[tokio::test]
    async fn preview_image_checks_the_real_workspace_path() {
        let state = acp::Backend::default();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("session");
        std::fs::create_dir(&root).unwrap();
        let preview = |name: &str| {
            dispatch(
                &state,
                "acp_preview_image",
                json!({"root":root,"path":root.join(name)}),
            )
        };
        std::fs::write(root.join("art.svg"), "<svg/>").unwrap();
        let media = preview("art.svg").await.unwrap();
        assert_eq!(media["mimeType"], "image/svg+xml");
        assert_eq!(media["data"], "PHN2Zy8+");
        std::fs::write(root.join("audio.wav"), "audio").unwrap();
        assert!(preview("audio.wav").await.is_err());
        std::fs::write(tmp.path().join("outside.png"), "outside").unwrap();
        assert!(preview("../outside.png").await.is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../outside.png", root.join("link.png")).unwrap();
            assert!(preview("link.png").await.is_err());
        }
    }

    #[tokio::test]
    async fn only_dispatches_known_commands_with_matching_arguments() {
        let state = acp::Backend::default();
        assert!(dispatch(&state, "plugin:dialog|open", json!({}))
            .await
            .is_err());
        assert!(
            dispatch(&state, "acp_disconnect", json!({"connection_id": "x"}))
                .await
                .unwrap_err()
                .contains("connectionId")
        );
        assert_eq!(
            dispatch(&state, "discover_harnesses", json!({"names": []}))
                .await
                .unwrap(),
            json!({})
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connections_and_batched_events_are_scoped_to_the_client() {
        let owner = acp::Backend::default();
        let other = acp::Backend::default();
        let mut updates = events(&owner);
        let mut unrelated = events(&other);
        let script = r#"read line
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,"info":{"name":"fake"},"capabilities":{}}}'
read line
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s"}}'
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"state_update","state":"running"}}}'
while read line; do echo '{"jsonrpc":"2.0","id":3,"result":{}}'; done
"#;
        let reply = dispatch(
            &owner,
            "acp_connect",
            json!({
                "connectionId":"c", "cwd":"/tmp", "additionalDirectories":[], "attach":"new",
                "executable":"/bin/sh", "args":["-c",script]
            }),
        )
        .await
        .unwrap();
        assert_eq!(reply["sessionId"], "s");
        let batch = tokio::time::timeout(std::time::Duration::from_secs(2), updates.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch[0]["connectionId"], "c");
        assert!(unrelated.try_recv().is_err());
        let args = json!({"connectionId":"c"});
        assert!(dispatch(&other, "acp_disconnect", args.clone())
            .await
            .is_err());
        assert_eq!(
            dispatch(&owner, "acp_disconnect", args).await.unwrap(),
            Value::Null
        );
        owner.shutdown().await;
    }
}

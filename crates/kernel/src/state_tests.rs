//! Whether every surface tells the same, true story about an agent.
use super::*;
use ::core::prelude::v1::test;
use gpui_kit::TestAppContext;
use lifecycle::tests::{add, event, held, message, open, work_on};
use runtime::Job;
use sidebar::Activity;
use tokio::sync::mpsc::UnboundedReceiver;

pub(super) type Jobs = UnboundedReceiver<Job>;

pub(super) fn serve(app: &mut Kernel) -> Jobs {
    let (service, jobs) = Runtime::fake();
    app.service = Some(service);
    jobs
}

/// The requests made so far, by method or command.
fn calls(jobs: &mut Jobs) -> Vec<(String, Value, runtime::Callback)> {
    let mut calls = Vec::new();
    while let Ok(job) = jobs.try_recv() {
        if let Job::Call(_, command, args, done) = job {
            let name = args["method"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or(command);
            calls.push((name, args, done));
        }
    }
    calls
}

pub(super) fn take(jobs: &mut Jobs, name: &str) -> Vec<(Value, runtime::Callback)> {
    calls(jobs)
        .into_iter()
        .filter(|(n, ..)| n == name)
        .map(|(_, args, done)| (args, done))
        .collect()
}

/// Kit takes messages into a running turn and can give them back.
pub(super) fn kit(app: &mut Kernel, key: &str) {
    let s = app.sessions.get_mut(key).unwrap();
    s.wire["info"] = json!({"name":"kit"});
    s.wire["capabilities"]["session"]["prompt"] = json!({"delivery":{"steer":{}}});
    let wire = s.wire.clone();
    app.dock_connected(key, &wire);
}

fn say(app: &mut Kernel, key: &str, text: &str, cx: &mut Context<Kernel>) {
    let (text, blocks) = message(text);
    app.send(key, text, blocks, cx);
}

fn update(app: &mut Kernel, id: &str, u: Value, w: &mut Window, cx: &mut Context<Kernel>) {
    event(app, id, "update", json!({"sessionId":id,"update":u}), w, cx);
}

fn idle(app: &mut Kernel, id: &str, reason: &str, w: &mut Window, cx: &mut Context<Kernel>) {
    let mut u = json!({"sessionUpdate":"state_update","state":"idle","stopReason":reason});
    if reason == "error" {
        u["error"] = json!({"message":"The provider is overloaded"});
    }
    update(app, id, u, w, cx);
}

fn activity(app: &Kernel, key: &str) -> Activity {
    app.activity(app.catalog.get(key).unwrap())
}

/// Every place that can call for attention, which must agree.
fn asks(app: &mut Kernel, key: &str, w: &mut Window, cx: &mut Context<Kernel>) -> bool {
    let entry = app.catalog.get(key).unwrap();
    let asks = app.asks(entry);
    let waiting: Vec<_> = app.needs_you().iter().map(|e| e.key.clone()).collect();
    assert_eq!(waiting.iter().any(|k| k == key), asks, "next session");
    let count = waiting.len();
    app.attention_tick(w, cx);
    assert_eq!(app.badge_count(), Some(count), "badge");
    asks
}

fn open_session(app: &mut Kernel, id: &str, w: &mut Window, cx: &mut Context<Kernel>) -> String {
    let key = add(app, id, true, w, cx);
    app.catalog.active = Some(key.clone());
    app.sync(w, cx);
    key
}

#[gpui_kit::test]
fn inline_image_loads_once_from_the_session_host(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    let mut jobs = app.update_in(cx, |app, w, cx| {
        let jobs = serve(app);
        let key = open_session(app, "art", w, cx);
        app.catalog.get_mut(&key).unwrap().host = "studio".into();
        work_on(app, &key);
        update(
            app,
            "art",
            json!({"sessionUpdate":"agent_message_chunk","messageId":"m",
            "content":{"type":"text","text":"![Sigils](images/first%20draft.png)"}}),
            w,
            cx,
        );
        app.sync(w, cx);
        jobs
    });
    cx.run_until_parked();
    let mut images = std::iter::from_fn(|| jobs.try_recv().ok()).filter_map(|job| {
        if let Job::Call(host, command, args, done) = job
            && command == "acp_preview_image"
        {
            assert_eq!(host, "studio");
            assert_eq!(
                args,
                json!({"root":"/work/art", "path":"/work/art/images/first draft.png"})
            );
            return Some(done);
        }
        None
    });
    let done = images.next().expect("render requested the image");
    assert!(images.next().is_none());
    app.update_in(cx, |app, w, cx| {
        let media = json!({"mimeType":"image/png", "data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="});
        done(app, Ok(media), w, cx);
    });
    cx.run_until_parked();
    assert!(take(&mut jobs, "acp_preview_image").is_empty());
}

#[gpui_kit::test]
fn host_loss_resumes_without_replaying_queued_work(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        app.catalog.get_mut(&key).unwrap().resume_after_crash = Some("a".into());
        work_on(app, &key);
        app.sessions
            .get_mut(&key)
            .unwrap()
            .queued
            .push_back(message("next"));
        event(app, "a", "exit", json!({"hostDisconnected":true}), w, cx);
        let (args, done) = take(&mut jobs, "acp_connect").remove(0);
        assert_eq!(args["attach"], "resume");
        assert_eq!(args["sessionId"], "a");
        assert_eq!(args["reattachOnly"], false);
        done(
            app,
            Ok(json!({"sessionId":"a", "capabilities":{"session":{"resume":{}}}})),
            w,
            cx,
        );
        assert!(app.sessions[&key].connected());
        assert_eq!(
            app.catalog.get(&key).unwrap().resume_after_crash.as_deref(),
            Some("a")
        );
        assert_eq!(held(app, &key), ["next"]);
        assert!(take(&mut jobs, "session/prompt").is_empty());
        app.drop_session(&key, cx);
        assert!(app.catalog.get(&key).unwrap().resume_after_crash.is_none());
    });
}

#[gpui_kit::test]
fn host_loss_does_not_include_an_agent_that_exited_or_was_closing(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        for id in ["a", "b"] {
            let key = open_session(app, id, w, cx);
            app.catalog.get_mut(&key).unwrap().resume_after_crash = Some(id.into());
            app.sessions.get_mut(&key).unwrap().closing = id == "b";
            event(
                app,
                id,
                "exit",
                json!({"message":"Kernel session host disconnected", "hostDisconnected":id == "b"}),
                w,
                cx,
            );
            assert!(app.catalog.get(&key).unwrap().resume_after_crash.is_none());
            assert!(take(&mut jobs, "acp_connect").is_empty());
        }
    });
}

#[cfg(desktop)]
#[gpui_kit::test]
fn host_loss_at_startup_resumes_only_previously_attached_local_sessions(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        for id in [
            "old",
            "remote",
            "archived",
            "draft",
            "other",
            "unsupported",
            "live",
            "lost",
        ] {
            let key = add(app, id, id != "unsupported", w, cx);
            let e = app.catalog.get_mut(&key).unwrap();
            e.resume_after_crash = match id {
                "old" => None,
                "other" => Some("unrelated".into()),
                _ => Some(id.into()),
            };
            e.archived = id == "archived";
            e.workspace_draft = id == "draft";
            if id == "remote" {
                e.host = "peer".into();
            }
            if id == "lost" {
                app.catalog.active = Some(key);
            }
        }
        app.catalog = serde_json::from_value(json!(app.catalog)).unwrap();
        app.sessions.clear();
        app.aliases.clear();
        app.recover();
        let (_, running) = take(&mut jobs, "acp_running").remove(0);
        running(
            app,
            Ok(json!([{"sessionId":"live", "cwd":"/work/live","executable":"agent","args":[]}])),
            w,
            cx,
        );
        let mut tries = take(&mut jobs, "acp_connect");
        assert_eq!(tries.len(), 1);
        let (args, done) = tries.remove(0);
        assert_eq!(args["sessionId"], "lost");
        assert_eq!(args["reattachOnly"], false);
        done(app, Err("not found".into()), w, cx);
        let (args, done) = take(&mut jobs, "acp_connect").remove(0);
        assert_eq!(args["sessionId"], "live");
        assert_eq!(args["reattachOnly"], true);
        done(
            app,
            Ok(json!({"sessionId":"live", "capabilities":{"session":{"resume":{}}}})),
            w,
            cx,
        );
        assert!(take(&mut jobs, "acp_connect").is_empty());
        assert!(app.may_quit(w, cx));
        assert!(
            app.catalog
                .sessions
                .iter()
                .all(|e| e.resume_after_crash.is_none())
        );
    });
}

#[gpui_kit::test]
fn stopped_host_resumes_the_same_conversation_and_retries_twice(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        kit(app, &key);
        say(app, &key, "next", cx);
        for _ in 0..2 {
            let (_, done) = take(&mut jobs, "session/prompt").remove(0);
            done(app, Err("Kernel session host stopped".into()), w, cx);
            assert!(app.sessions[&key].state.turns.is_empty());
            let (args, connect) = take(&mut jobs, "acp_connect").remove(0);
            assert_eq!(args["sessionId"], "a");
            assert_eq!(args["attach"], "resume");
            assert_ne!(args["connectionId"], "alias-a");
            connect(app, Ok(json!({"sessionId":"a"})), w, cx);
            assert_eq!(app.sessions[&key].state.turns.len(), 1);
        }
        let (args, done) = take(&mut jobs, "session/prompt").remove(0);
        assert_eq!(args["params"]["prompt"], json!(message("next").1));
        done(app, Err("Kernel session host stopped".into()), w, cx);
        assert!(take(&mut jobs, "acp_connect").is_empty());
        assert_eq!(app.catalog.get(&key).unwrap().draft, "next");
        assert!(!app.sessions[&key].connected());
        assert!(app.sessions[&key].state.turns.is_empty());
    });
}

#[gpui_kit::test]
fn stopped_host_only_replaces_a_missing_empty_session(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        for id in ["empty", "existing"] {
            let key = open_session(app, id, w, cx);
            if id == "existing" {
                say(app, &key, "earlier", cx);
                let (_, done) = take(&mut jobs, "session/prompt").remove(0);
                done(app, Ok(json!({"stopReason":"end_turn"})), w, cx);
            }
            say(app, &key, "next", cx);
            let (_, done) = take(&mut jobs, "session/prompt").remove(0);
            done(
                app,
                Err("Session is not attached on this device".into()),
                w,
                cx,
            );
            let (_, connect) = take(&mut jobs, "acp_connect").remove(0);
            let error = json!({"code":-32002,"data":{"sessionId":id}});
            connect(app, Err(format!("Agent error: {error}")), w, cx);
            let mut attempts = take(&mut jobs, "acp_connect");
            if id == "existing" {
                assert!(attempts.is_empty());
                assert_eq!(app.sessions[&key].state.turns[0].prompt, "earlier");
            } else {
                let (args, new) = attempts.remove(0);
                assert_eq!(args["attach"], "new");
                new(app, Ok(json!({"sessionId":"replacement"})), w, cx);
                let prompts = take(&mut jobs, "session/prompt");
                assert_eq!(prompts.len(), 1);
                assert_eq!(prompts[0].0["params"]["sessionId"], "replacement");
            }
        }
    });
}

#[gpui_kit::test]
fn stopped_host_can_be_closed_but_a_lost_reply_is_not_replayed(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        say(app, &key, "next", cx);
        let (_, done) = take(&mut jobs, "session/prompt").remove(0);
        done(app, Err("Kernel session host disconnected".into()), w, cx);
        assert!(take(&mut jobs, "acp_connect").is_empty());
        app.close_session(&key, w, cx);
        let (_, close) = take(&mut jobs, "acp_disconnect").remove(0);
        close(app, Err("Kernel session host stopped".into()), w, cx);
        assert!(!app.sessions.contains_key(&key));
        assert_eq!(app.catalog.get(&key).unwrap().draft, "next");
    });
}

#[gpui_kit::test]
fn stopped_host_settles_a_stale_tool_and_exposes_reconnect(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        update(
            app,
            "a",
            json!({"sessionUpdate":"tool_call","toolCallId":"t","status":"in_progress"}),
            w,
            cx,
        );
        assert!(app.sessions[&key].state.turns[0].tools[0].active());
        app.cancel(&key, cx);
        let (_, cancel) = take(&mut jobs, "acp_cancel").remove(0);
        cancel(app, Err("Kernel session host stopped".into()), w, cx);
        let s = &app.sessions[&key];
        assert!(!s.connected() && !s.state.running);
        assert!(!s.state.turns[0].tools[0].active());
        assert!(app.connection_bar(cx).is_some());
    });
}

#[gpui_kit::test]
fn stopped_host_retries_a_new_launch_before_the_first_prompt(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        app.new_session(
            String::new(),
            json!({"executable":"agy","cwd":"/work"}),
            String::new(),
            w,
            cx,
        );
        let key = app.active().unwrap().to_owned();
        app.first_message(&key, "start".into(), cx);
        for _ in 0..2 {
            let (_, connect) = take(&mut jobs, "acp_connect").remove(0);
            connect(app, Err("Kernel session host stopped".into()), w, cx);
        }
        let (args, connect) = take(&mut jobs, "acp_connect").remove(0);
        assert_eq!(args["attach"], "new");
        connect(app, Ok(json!({"sessionId":"new"})), w, cx);
        assert_eq!(take(&mut jobs, "session/prompt").len(), 1);
    });
}

// Stop

#[gpui_kit::test]
fn stop_keeps_the_session_stopped_and_its_queue_visible(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        say(app, &key, "next", cx);
        assert_eq!(app.sessions[&key].queued.len(), 1);

        app.cancel(&key, cx);
        assert_eq!(held(app, &key), ["next"]);
        assert_eq!(activity(app, &key), Activity::Stopping);
        assert_eq!(take(&mut jobs, "acp_cancel").len(), 1);

        idle(app, "a", "cancelled", w, cx);
        assert_eq!(activity(app, &key), Activity::Ready);
        assert!(!app.sessions[&key].state.running);
        assert_eq!(held(app, &key), ["next"], "nothing was sent");
        assert!(take(&mut jobs, "session/prompt").is_empty());

        // The user chooses to send it.
        let (text, blocks) = app.unsent.take(&key, 0, "next").unwrap();
        app.send(&key, text, blocks, cx);
        assert_eq!(take(&mut jobs, "session/prompt").len(), 1);
        assert_eq!(
            activity(app, &key),
            Activity::Working,
            "not stopping any more"
        );
    });
}

#[gpui_kit::test]
fn escape_and_the_stop_button_share_one_path(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    let key = app.update_in(cx, |app, w, cx| {
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        say(app, &key, "next", cx);
        app.sync(w, cx);
        app.focus(w, cx);
        key
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    app.update_in(cx, |app, w, cx| {
        assert_eq!(held(app, &key), ["next"]);
        assert_eq!(activity(app, &key), Activity::Stopping);
        idle(app, "a", "cancelled", w, cx);
        assert_eq!(held(app, &key), ["next"]);
    });
}

#[gpui_kit::test]
fn a_turn_that_ends_as_stop_is_pressed_starts_nothing(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        say(app, &key, "next", cx);
        app.cancel(&key, cx);
        // The agent had already finished.
        idle(app, "a", "end_turn", w, cx);
        assert_eq!(held(app, &key), ["next"]);
        assert!(take(&mut jobs, "session/prompt").is_empty());
        assert!(app.sessions[&key].stopping.is_none());
        // The next turn is not stopping.
        say(app, &key, "again", cx);
        assert_eq!(activity(app, &key), Activity::Working);
    });
}

#[gpui_kit::test]
fn a_stop_from_another_device_holds_the_queue_too(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        say(app, &key, "next", cx);
        idle(app, "a", "cancelled", w, cx);
        assert_eq!(held(app, &key), ["next"]);
        assert!(take(&mut jobs, "session/prompt").is_empty());
    });
}

#[gpui_kit::test]
fn a_finished_turn_still_sends_the_next_message(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        say(app, &key, "next", cx);
        idle(app, "a", "end_turn", w, cx);
        assert_eq!(take(&mut jobs, "session/prompt").len(), 1);
        assert!(held(app, &key).is_empty());
    });
}

#[gpui_kit::test]
fn a_message_written_after_stop_is_sent_once_the_agent_stops(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        kit(app, &key);
        work_on(app, &key);
        app.cancel(&key, cx);
        say(app, &key, "do this instead", cx);
        let names: Vec<_> = calls(&mut jobs).into_iter().map(|c| c.0).collect();
        assert!(
            !names
                .iter()
                .any(|n| n == "kernel/steer" || n == "session/prompt")
        );
        idle(app, "a", "cancelled", w, cx);
        let sent = take(&mut jobs, "session/prompt");
        assert_eq!(sent[0].0["params"]["prompt"][0]["text"], "do this instead");
    });
}

#[gpui_kit::test]
fn stop_takes_back_messages_the_agent_has_not_read(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        kit(app, &key);
        work_on(app, &key);
        for text in ["one", "two"] {
            say(app, &key, text, cx);
        }
        let steers = take(&mut jobs, "kernel/steer");
        assert_eq!(steers.len(), 2);

        app.cancel(&key, cx);
        let mut withdrawals = Vec::new();
        for (name, _, done) in calls(&mut jobs) {
            assert_eq!(name, "kernel/withdraw_steer", "the stop follows these");
            withdrawals.push(done);
        }
        for done in withdrawals {
            done(app, Ok(json!({})), w, cx);
        }
        assert_eq!(take(&mut jobs, "acp_cancel").len(), 1);
        // The answers can arrive in any order.
        for (_, done) in steers.into_iter().rev() {
            done(app, Err("Agent error: {\"code\":-32800}".into()), w, cx);
        }
        idle(app, "a", "cancelled", w, cx);
        let mut kept = held(app, &key);
        kept.sort();
        assert_eq!(kept, ["one", "two"]);
        assert!(take(&mut jobs, "session/prompt").is_empty());
    });
}

#[gpui_kit::test]
fn stop_does_not_wait_for_an_agent_that_keeps_its_messages(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    let (key, mut jobs, steer, withdrawal) = app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        kit(app, &key);
        work_on(app, &key);
        say(app, &key, "unread", cx);
        let (_, steer) = take(&mut jobs, "kernel/steer").remove(0);
        app.cancel(&key, cx);
        let (_, withdrawal) = take(&mut jobs, "kernel/withdraw_steer").remove(0);
        (key, jobs, steer, withdrawal)
    });
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    app.update_in(cx, |app, w, cx| {
        assert_eq!(take(&mut jobs, "acp_cancel").len(), 1);
        // The message comes back late, and stays with the user.
        withdrawal(app, Ok(json!({})), w, cx);
        steer(app, Err("Agent error: {\"code\":-32800}".into()), w, cx);
        idle(app, "a", "cancelled", w, cx);
        assert_eq!(held(app, &key), ["unread"]);
        assert!(calls(&mut jobs).is_empty(), "nothing is sent twice");

        // A turn that starts within the delay is not the one to stop.
        work_on(app, &key);
        say(app, &key, "another", cx);
        app.cancel(&key, cx);
        idle(app, "a", "cancelled", w, cx);
        work_on(app, &key);
        calls(&mut jobs);
    });
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(take(&mut jobs, "acp_cancel").is_empty());
}

#[gpui_kit::test]
fn a_failed_stop_says_so_and_the_turn_goes_on(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        app.cancel(&key, cx);
        let (_, done) = take(&mut jobs, "acp_cancel").remove(0);
        done(app, Err("host disconnected".into()), w, cx);
        assert_eq!(activity(app, &key), Activity::Working);
        assert!(app.has_notices());
    });
}

#[gpui_kit::test]
fn other_agents_cannot_restart_a_stopped_session(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        app.management.enabled = true;
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        app.cancel(&key, cx);
        idle(app, "a", "cancelled", w, cx);
        app.send_managed(&key, "wake up".into(), cx);
        app.sync(w, cx);
        assert!(take(&mut jobs, "session/prompt").is_empty());
        assert_eq!(app.dispatch.waiting("alias-a"), 1);
        // The user starts it again, and the message follows.
        say(app, &key, "go on", cx);
        idle(app, "a", "end_turn", w, cx);
        let sent = take(&mut jobs, "session/prompt");
        assert_eq!(sent.len(), 2);
        assert_eq!(app.dispatch.waiting("alias-a"), 0);
    });
}

// Failures

#[gpui_kit::test]
fn a_background_failure_never_looks_finished(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = add(app, "a", true, w, cx);
        let other = open_session(app, "b", w, cx);
        work_on(app, &key);
        // A subagent that finishes does not end the turn.
        let child =
            json!({"sessionId":"child","update":{"sessionUpdate":"state_update","state":"idle"}});
        event(app, "a", "update", child, w, cx);
        assert_eq!(activity(app, &key), Activity::Working);
        idle(app, "a", "error", w, cx);
        assert_eq!(activity(app, &key), Activity::Failed);
        assert!(asks(app, &key, w, cx));

        // It is still there after a restart, when nothing is attached.
        let saved = serde_json::to_value(app.catalog.get(&key).unwrap()).unwrap();
        assert_eq!(saved["unseen"], "failed");
        let session = app.sessions.remove(&key).unwrap();
        assert_eq!(activity(app, &key), Activity::Failed);
        assert!(asks(app, &key, w, cx));
        app.sessions.insert(key.clone(), session);

        // Looking at it answers the call, but it has still failed.
        app.select(&key, w, cx);
        app.select(&other, w, cx);
        assert!(!asks(app, &key, w, cx));
        assert_eq!(activity(app, &key), Activity::Failed);
        let label = app.session_status(app.catalog.get(&key).unwrap()).0;
        assert_eq!(label, "Failed");

        // The next turn replaces it.
        work_on(app, &key);
        assert_eq!(activity(app, &key), Activity::Working);
        idle(app, "a", "end_turn", w, cx);
        assert_eq!(activity(app, &key), Activity::Unread);
        assert!(!asks(app, &key, w, cx), "a reply holds up nothing");
        assert_eq!(app.unread_rows(), [key]);
    });
}

#[gpui_kit::test]
fn a_prompt_that_fails_by_its_reply_counts_as_failed(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        say(app, &key, "do it", cx);
        say(app, &key, "next", cx);
        let (_, done) = take(&mut jobs, "session/prompt").remove(0);
        app.catalog.active = None;
        update(
            app,
            "a",
            json!({"sessionUpdate":"agent_message","messageId":"m","content":[{"text":"Half"}]}),
            w,
            cx,
        );
        done(app, Err("network error".into()), w, cx);
        assert_eq!(activity(app, &key), Activity::Failed);
        assert!(asks(app, &key, w, cx));
        assert_eq!(held(app, &key), ["next"], "the prompt itself was begun");
        let state = &app.sessions[&key].state;
        assert!(state.progressed() && !state.returned);
        assert_eq!(state.resend().unwrap().text, "do it");
    });
}

#[gpui_kit::test]
fn a_crash_is_not_a_failure_and_waits_to_be_seen(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = add(app, "a", true, w, cx);
        let other = open_session(app, "b", w, cx);
        work_on(app, &key);
        idle(app, "a", "end_turn", w, cx);
        event(
            app,
            "a",
            "exit",
            json!({"message":"Agent exited: 9"}),
            w,
            cx,
        );
        assert_eq!(activity(app, &key), Activity::Disconnected);
        assert!(asks(app, &key, w, cx));
        let turn = app.sessions[&key].state.turns.last().unwrap();
        assert_eq!(turn.status, "Done", "the finished turn did not fail");

        // Opening it shows the conversation and the reason first.
        app.select(&key, w, cx);
        assert!(take(&mut jobs, "acp_connect").is_empty());
        assert_eq!(activity(app, &key), Activity::Disconnected);
        app.select(&other, w, cx);
        assert_eq!(activity(app, &key), Activity::Disconnected);
        assert!(!asks(app, &key, w, cx));
        // Reconnect does the same as opening it again.
        app.select(&key, w, cx);
        assert_eq!(activity(app, &key), Activity::Connecting);
        assert_eq!(take(&mut jobs, "acp_connect").len(), 1);
    });
}

#[gpui_kit::test]
fn stopping_in_the_background_asks_for_nothing(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = add(app, "a", true, w, cx);
        open_session(app, "b", w, cx);
        work_on(app, &key);
        idle(app, "a", "cancelled", w, cx);
        assert_eq!(activity(app, &key), Activity::Ready);
        assert!(!asks(app, &key, w, cx));
        // Neither does closing it.
        app.close_now(&key, false, false);
        event(app, "a", "exit", json!({"message":"closed"}), w, cx);
        assert!(!asks(app, &key, w, cx));
    });
}

// Recovery and history

#[gpui_kit::test]
fn an_existing_conversation_is_never_greeted_as_new(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = open_session(app, "a", w, cx);
        let missing = |app: &Kernel| {
            let entry = app.catalog.get(&key).unwrap();
            app.missing_history(entry, &app.sessions[&key])
        };
        assert!(missing(app).unwrap().reason.contains("continue here"));
        app.sessions.get_mut(&key).unwrap().alias.clear();
        assert!(
            missing(app)
                .unwrap()
                .reason
                .contains("no copy on this device")
        );
        app.catalog.get_mut(&key).unwrap().host = "desk".into();
        assert!(missing(app).unwrap().reason.contains("offline"));
        assert_eq!(activity(app, &key), Activity::Offline);
        // What this window still has stays readable.
        work_on(app, &key);
        assert!(missing(app).is_none());
        // A session that has not begun is new.
        app.sessions.get_mut(&key).unwrap().state = Transcript::default();
        app.catalog.get_mut(&key).unwrap().workspace_draft = true;
        assert!(missing(app).is_none());
    });
}

#[gpui_kit::test]
fn continue_and_send_again_say_what_they_send(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        let blocks = vec![
            json!({"type":"text","text":"Fix this"}),
            json!({"type":"image","mimeType":"image/png","data":"AQID"}),
        ];
        app.send(&key, "Fix this".into(), blocks.clone(), cx);
        idle(app, "a", "error", w, cx);
        jobs.try_recv().ok();
        let _ = calls(&mut jobs);
        app.timeline_event(&key, &TimelineEvent::Resend, w, cx);
        let sent = take(&mut jobs, "session/prompt");
        assert_eq!(
            sent[0].0["params"]["prompt"],
            json!(blocks),
            "with its image"
        );
        idle(app, "a", "error", w, cx);
        app.timeline_event(&key, &TimelineEvent::Continue, w, cx);
        let sent = take(&mut jobs, "session/prompt");
        let text = sent[0].0["params"]["prompt"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("Continue"));
    });
}

#[gpui_kit::test]
fn an_offline_message_waits_until_the_user_sends_it(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        say(app, &key, "Before", cx);
        idle(app, "a", "end_turn", w, cx);
        let turns = app.sessions[&key].state.turns.len();
        let alias = std::mem::take(&mut app.sessions.get_mut(&key).unwrap().alias);
        app.catalog.get_mut(&key).unwrap().host = "desk".into();
        app.sync(w, cx);
        let _ = calls(&mut jobs);

        let (text, blocks) = message("Later");
        app.edit(&key, &EditorEvent::Hold { text, blocks }, w, cx);
        app.sync(w, cx);
        assert_eq!(held(app, &key), ["Later"]);
        assert_eq!(app.sessions[&key].state.turns.len(), turns, "still shown");
        assert!(turns > 0);
        let says = app.waits_for(app.catalog.get(&key).unwrap(), &app.sessions[&key]);
        assert!(says.contains("Nothing is sent until you choose"), "{says}");

        // Coming back sends nothing by itself.
        app.catalog.get_mut(&key).unwrap().host.clear();
        app.sessions.get_mut(&key).unwrap().alias = alias;
        app.sync(w, cx);
        idle(app, "a", "end_turn", w, cx);
        assert_eq!(held(app, &key), ["Later"]);
        assert!(take(&mut jobs, "session/prompt").is_empty());
    });
}

#[gpui_kit::test]
fn the_keyboard_moves_between_the_parts_of_the_window(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        open_session(app, "a", w, cx);
        app.panel = Panel::None;
        app.sidebar = true;
        app.focus(w, cx);
        cx.notify();
    });
    cx.run_until_parked();
    let at = |app: &Kernel, w: &Window, cx: &App| {
        if app.regions.sidebar.contains_focused(w, cx) {
            "sidebar"
        } else if app.regions.conversation.contains_focused(w, cx) {
            "conversation"
        } else if app.questions.read(cx).focused(w, cx) {
            "request"
        } else {
            "composer"
        }
    };
    let mut step = |forward: bool| {
        app.update_in(cx, |app, w, cx| app.step_region(forward, w, cx));
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| at(app, w, cx))
    };
    let there = [step(true), step(true), step(true)];
    assert_eq!(there, ["sidebar", "conversation", "composer"]);
    let back = [step(false), step(false), step(false)];
    assert_eq!(back, ["conversation", "sidebar", "composer"]);

    // A question that takes text leaves the keyboard with the draft.
    app.update_in(cx, |app, w, cx| {
        let question = json!({"requestId":"q","sessionId":"a","message":"Which port?",
            "requestedSchema":{"properties":{"port":{"type":"string"}}}});
        event(app, "a", "elicitation", question, w, cx);
    });
    cx.run_until_parked();
    assert_eq!(app.update_in(cx, |app, w, cx| at(app, w, cx)), "composer");
    cx.simulate_keystrokes("shift-f6");
    cx.simulate_keystrokes("8 0");
    cx.run_until_parked();
    app.update_in(cx, |app, w, cx| {
        assert_eq!(at(app, w, cx), "request");
        assert_eq!(app.questions.read(cx).filled().1, json!({"port":"80"}));
    });
    // The way on works from inside the text field, too.
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    assert_eq!(app.update_in(cx, |app, w, cx| at(app, w, cx)), "composer");
    cx.simulate_keystrokes("shift-f6 shift-f6");
    cx.run_until_parked();
    assert_eq!(
        app.update_in(cx, |app, w, cx| at(app, w, cx)),
        "conversation"
    );
}

#[test]
fn an_unseen_outcome_is_optional_in_saved_sessions() {
    let old: Entry = serde_json::from_value(json!({"key":"a","title":"Old"})).unwrap();
    assert!(old.unseen.is_none());
    assert!(serde_json::to_value(&old).unwrap().get("unseen").is_none());
}

// Overview

fn permission(app: &mut Kernel, id: &str, w: &mut Window, cx: &mut Context<Kernel>) {
    let data = json!({"requestId":format!("ask-{id}")});
    event(app, id, "permission", data, w, cx);
}

fn answered(app: &mut Kernel, id: &str, w: &mut Window, cx: &mut Context<Kernel>) {
    let data = json!({"requestId":format!("ask-{id}")});
    event(app, id, "action-resolved", data, w, cx);
}

#[gpui_kit::test]
fn nothing_hides_a_session_that_waits(cx: &mut TestAppContext) {
    type Hide = fn(&mut Kernel, &str);
    let ways: [(&str, Hide); 9] = [
        ("nothing", |_, _| ()),
        ("hidden workspace", |app, _| {
            let hidden = &mut app.catalog.settings.hidden_workspaces;
            hidden.insert("/work/a".into());
        }),
        ("folded workspace", |app, _| {
            let folded = &mut app.catalog.settings.folded_workspaces;
            folded.insert("/work/a".into());
        }),
        ("another machine chosen", |app, _| {
            app.show_machine(Some("desk"))
        }),
        ("archived", |app, key| app.set_archived(key, true)),
        ("no name", |app, key| {
            app.catalog.get_mut(key).unwrap().title.clear();
        }),
        ("not started yet", |app, key| {
            app.catalog.get_mut(key).unwrap().workspace_draft = true;
        }),
        ("a child the list leaves out", |app, key| {
            app.catalog.get_mut(key).unwrap().listed_child = true;
        }),
        ("behind Show more", |app, key| {
            app.catalog.get_mut(key).unwrap().saved_at = "2001-01-01T00:00:00Z".into();
            for i in 0..8 {
                let harness = json!({"executable":"agent","args":[],"cwd":"/work/a"});
                let key = app.catalog.create(String::new(), harness);
                let entry = app.catalog.get_mut(&key).unwrap();
                entry.title = format!("Newer {i}");
                entry.session_id = Some(format!("newer-{i}"));
                entry.saved_at = "2030-01-01T00:00:00Z".into();
            }
        }),
    ];
    let (app, cx) = open(cx);
    for (how, hide) in ways {
        app.update_in(cx, |app, w, cx| {
            app.catalog.active = None;
            app.catalog.sessions.clear();
            app.sessions.clear();
            app.catalog.settings = Default::default();
            app.show_machine(None);
            let key = add(app, "a", true, w, cx);
            open_session(app, "b", w, cx);
            hide(app, &key);
            let event = json!({"kind":"permission","data":{"requestId":"ask"}});
            let session = app.sessions.get_mut(&key).unwrap();
            session.state.event(&event);
            app.attend(&key, &event, w, cx);
            app.sync(w, cx);
            assert!(asks(app, &key, w, cx), "{how}: counted");
            assert_eq!(app.badge_count(), Some(1), "{how}: badge");
            assert_eq!(app.waiting_rows(), [key.clone()], "{how}: listed");
            assert_eq!(app.sidebar_order()[0], key, "{how}: first");
            assert!(app.has_alert(&key), "{how}: announced");
            app.execute(palette::Command::Waiting, w, cx);
            assert_eq!(app.active(), Some(key.as_str()), "{how}: shortcut");
        });
    }
}

#[gpui_kit::test]
fn an_unread_reply_stays_in_view_and_apart_from_what_needs_the_user(cx: &mut TestAppContext) {
    type Hide = fn(&mut Kernel);
    let ways: [(&str, Hide); 4] = [
        ("nothing", |_| ()),
        ("hidden workspace", |app| {
            let hidden = &mut app.catalog.settings.hidden_workspaces;
            hidden.insert("/work/a".into());
        }),
        ("folded workspace", |app| {
            let folded = &mut app.catalog.settings.folded_workspaces;
            folded.insert("/work/a".into());
        }),
        ("another machine chosen", |app| {
            app.show_machine(Some("desk"))
        }),
    ];
    let (app, cx) = open(cx);
    for (how, hide) in ways {
        app.update_in(cx, |app, w, cx| {
            app.catalog.active = None;
            app.catalog.sessions.clear();
            app.sessions.clear();
            app.held = None;
            app.catalog.settings = Default::default();
            app.show_machine(None);
            let read = add(app, "a", true, w, cx);
            let blocked = add(app, "c", true, w, cx);
            open_session(app, "b", w, cx);
            work_on(app, &read);
            idle(app, "a", "end_turn", w, cx);
            permission(app, "c", w, cx);
            hide(app);
            app.sync(w, cx);
            assert_eq!(app.unread_rows(), [read.clone()], "{how}: listed");
            assert_eq!(app.waiting_rows(), [blocked.clone()], "{how}");
            assert!(!asks(app, &read, w, cx));
            assert_eq!(app.badge_count(), Some(1), "{how}: only the blocked one");
            // What holds up an agent comes first, however old it is.
            app.execute(palette::Command::Waiting, w, cx);
            assert_eq!(app.active(), Some(blocked.as_str()), "{how}: first");
            answered(app, "c", w, cx);
            app.execute(palette::Command::Waiting, w, cx);
            assert_eq!(app.active(), Some(read.as_str()), "{how}: then this");
            assert_eq!(app.unread_rows(), [read.clone()], "{how}: in its place");
            assert!(app.unread().is_empty(), "{how}: read");
        });
    }
}

#[gpui_kit::test]
fn a_child_that_needs_the_user_is_not_below_an_unread_parent(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let parent = add(app, "parent", true, w, cx);
        let child = add(app, "child", true, w, cx);
        app.catalog.get_mut(&child).unwrap().harness["parentKey"] =
            json!("agent\n/work/parent\nparent");
        work_on(app, &parent);
        idle(app, "parent", "end_turn", w, cx);
        permission(app, "child", w, cx);
        assert_eq!(app.waiting_rows(), [child]);
        assert_eq!(app.unread_rows(), [parent]);
    });
}

// Work that goes on beside the main agent

fn linked(app: &mut Kernel, key: &str) {
    let wire = app.sessions[key].wire.clone();
    app.dock_connected(key, &wire);
}

fn child(app: &mut Kernel, id: &str, state: &str, w: &mut Window, cx: &mut Context<Kernel>) {
    let u = json!({"sessionUpdate":"subagent_update","sessionId":id,"title":id,"state":{"state":state}});
    update(app, "a", u, w, cx);
}

#[gpui_kit::test]
fn an_idle_agent_with_others_at_work_is_never_ready(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = open_session(app, "a", w, cx);
        linked(app, &key);
        work_on(app, &key);
        child(app, "one", "running", w, cx);
        child(app, "two", "running", w, cx);
        assert_eq!(activity(app, &key), Activity::Working, "all of them work");
        app.cancel(&key, cx);
        assert_eq!(activity(app, &key), Activity::Stopping);
        idle(app, "a", "cancelled", w, cx);

        // The header, rows, palette and dialogs count the same work.
        assert_eq!(activity(app, &key), Activity::Background);
        let label = |app: &Kernel| app.state_label(app.catalog.get(&key).unwrap()).0;
        assert_eq!(label(app), "2 agents working");
        let row = app.session_status(app.catalog.get(&key).unwrap()).0;
        assert_eq!(row, "2 agents working");
        assert_eq!(app.background(&key).count(), "2 agents");
        assert!(!asks(app, &key, w, cx), "nothing is wanted of the user");

        child(app, "one", "idle", w, cx);
        assert_eq!(label(app), "1 agent working");
        child(app, "two", "idle", w, cx);
        assert_eq!(activity(app, &key), Activity::Ready);
        assert_eq!(label(app), "Ready");
    });
}

#[gpui_kit::test]
fn a_reply_is_not_announced_as_the_end_while_others_work(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    app.update_in(cx, |app, w, cx| {
        let key = add(app, "a", true, w, cx);
        open_session(app, "b", w, cx);
        linked(app, &key);
        work_on(app, &key);
        child(app, "one", "running", w, cx);
        idle(app, "a", "end_turn", w, cx);
        app.attention_tick(w, cx);
        assert_eq!(app.alert_labels(), ["Replied · 1 agent working"]);
        assert_eq!(app.unread_rows(), [key.clone()], "there is a reply to read");

        // The agent may go on once the last helper is done, so wait a little.
        child(app, "one", "idle", w, cx);
        app.attention_tick(w, cx);
        assert_eq!(app.alert_labels(), ["Replied · 1 agent working"]);
        app.rested(&key);
        app.attention_tick(w, cx);
        assert_eq!(app.alert_labels(), ["Finished"]);

        // A new turn speaks for itself.
        work_on(app, &key);
        child(app, "one", "running", w, cx);
        idle(app, "a", "end_turn", w, cx);
        child(app, "one", "idle", w, cx);
        work_on(app, &key);
        app.rested(&key);
        app.attention_tick(w, cx);
        assert_eq!(app.alert_labels(), ["Replied · 1 agent working"]);
    });
}

// The session list

#[gpui_kit::test]
fn the_session_list_is_one_stop_for_the_keyboard(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    cx.simulate_resize(size(px(1000.), px(600.)));
    let keys = app.update_in(cx, |app, w, cx| {
        app.panel = Panel::None;
        app.sidebar = true;
        let keys: Vec<_> = (0..30)
            .map(|i| add(app, &format!("s{i:02}"), true, w, cx))
            .collect();
        app.catalog.active = Some(keys[2].clone());
        app.sync(w, cx);
        app.focus(w, cx);
        cx.notify();
        keys
    });
    cx.run_until_parked();
    let at = |cx: &mut gpui_kit::VisualTestContext| {
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| app.focused_row(w, cx))
    };
    let bounds = |id: &str, cx: &mut gpui_kit::VisualTestContext| {
        cx.run_until_parked();
        app.read_with(cx, |app, _| app.row_bounds(id))
    };
    let on = |id: &str| Some((id.to_owned(), true));
    let project = |i: usize| format!("workspace /work/s{i:02}");
    let before = bounds(&keys[2], cx).expect("the open session is in view");

    // F6 leads to the open session, and nothing changes its height.
    cx.simulate_keystrokes("f6");
    assert_eq!(at(cx), on(&keys[2]));
    assert_eq!(bounds(&keys[2], cx), Some(before));

    // Tab goes on to the actions of this row, and then out of the list.
    cx.simulate_keystrokes("tab");
    assert_eq!(at(cx), Some((keys[2].clone(), false)));
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(at(cx), on(&keys[2]));
    let mut inside = 0;
    loop {
        cx.simulate_keystrokes("tab");
        if at(cx).is_none() {
            break;
        }
        inside += 1;
        assert!(inside < 9, "the other rows are no stops");
    }
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(at(cx), on(&keys[2]));

    // Arrows move between the rows and take the view with them.
    cx.simulate_keystrokes("down");
    assert_eq!(at(cx), on(&project(3)));
    cx.simulate_keystrokes("up up");
    assert_eq!(at(cx), on(&project(2)));
    cx.simulate_keystrokes("end");
    assert_eq!(at(cx), on(&keys[29]));
    assert!(bounds(&keys[29], cx).is_some(), "the last row is in view");
    cx.simulate_keystrokes("home");
    assert_eq!(at(cx), on(&project(0)));
    assert!(bounds(&project(0), cx).is_some());

    // Left and right fold a project. The row keeps the keyboard.
    cx.simulate_keystrokes("left");
    assert_eq!(at(cx), on(&project(0)));
    app.read_with(cx, |app, _| {
        assert!(!app.sidebar_order().contains(&keys[0]))
    });
    cx.simulate_keystrokes("right down");
    assert_eq!(at(cx), on(&keys[0]));
    cx.simulate_keystrokes("left");
    assert_eq!(at(cx), on(&project(0)), "on to its project");

    // A row that goes away leaves the keyboard with its neighbour.
    cx.simulate_keystrokes("down");
    app.update_in(cx, |app, w, cx| {
        app.set_archived(&keys[0], true);
        app.sync(w, cx);
        cx.notify();
    });
    let near = at(cx).expect("still in the list");
    assert!([project(0), project(1)].contains(&near.0), "{near:?}");

    // Enter opens the row.
    cx.simulate_keystrokes("end up up");
    let (row, _) = at(cx).unwrap();
    assert!(keys.contains(&row), "{row}");
    cx.simulate_keystrokes("enter");
    cx.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    app.read_with(cx, |app, _| assert_eq!(app.active(), Some(row.as_str())));

    // It works the same over the page of a narrow window.
    cx.simulate_resize(size(px(680.), px(600.)));
    cx.run_until_parked();
    app.update_in(cx, |app, w, cx| app.toggle(w, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("f6");
    assert_eq!(at(cx), on(&row));
}

#[gpui_kit::test]
fn new_rows_do_not_move_the_list_under_the_reader(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    cx.simulate_resize(size(px(1000.), px(600.)));
    let keys = app.update_in(cx, |app, w, cx| {
        app.panel = Panel::None;
        app.sidebar = true;
        let keys: Vec<_> = (0..30)
            .map(|i| add(app, &format!("s{i:02}"), true, w, cx))
            .collect();
        app.catalog.active = Some(keys[20].clone());
        app.sync(w, cx);
        cx.notify();
        keys
    });
    let bounds = |cx: &mut gpui_kit::VisualTestContext| {
        cx.run_until_parked();
        app.read_with(cx, |app, _| app.row_bounds(&keys[20]))
    };
    let before = bounds(cx).expect("the open session is in view");
    app.update_in(cx, |app, w, cx| {
        permission(app, "s01", w, cx);
        work_on(app, &keys[3]);
        idle(app, "s03", "end_turn", w, cx);
        assert_eq!(app.waiting_rows().len() + app.unread_rows().len(), 2);
        cx.notify();
    });
    let after = bounds(cx).expect("still in view");
    let moved = f32::from(after.top() - before.top()).abs();
    assert!(moved <= 1., "{moved}");
}

#[gpui_kit::test]
fn an_older_version_and_a_folded_child_still_ask(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let old = add(app, "a", true, w, cx);
        let new = add(app, "a2", true, w, cx);
        let harness = app.catalog.get(&old).unwrap().harness.clone();
        for (key, year) in [(&old, 2020), (&new, 2021)] {
            let entry = app.catalog.get_mut(key).unwrap();
            entry.harness = harness.clone();
            entry.branch = Some(json!({"root":"a"}));
            entry.saved_at = format!("{year}-01-01T00:00:00Z");
        }
        assert!(!app.sidebar_order().contains(&old));
        permission(app, "a", w, cx);
        assert_eq!(app.waiting_rows(), [old.clone()]);
        answered(app, "a", w, cx);

        // A child stays in view while its parent's disclosure is closed.
        let parent = add(app, "parent", true, w, cx);
        let first = add(app, "first", true, w, cx);
        let second = add(app, "second", true, w, cx);
        for key in [&first, &second] {
            let entry = app.catalog.get_mut(key).unwrap();
            entry.harness["parentKey"] = json!("agent\n/work/parent\nparent");
        }
        app.catalog.active = None;
        permission(app, "parent", w, cx);
        assert_eq!(app.waiting_rows(), [parent.clone()]);
        permission(app, "second", w, cx);
        assert_eq!(app.waiting_rows(), [parent, second.clone()]);
        assert!(asks(app, &second, w, cx));
        assert_eq!(app.badge_count(), Some(2));
    });
}

#[gpui_kit::test]
fn answering_lowers_the_count_but_keeps_the_row(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let first = add(app, "a", true, w, cx);
        let second = add(app, "b", true, w, cx);
        for (key, id, year) in [(&first, "a", 2021), (&second, "b", 2020)] {
            app.catalog.get_mut(key).unwrap().saved_at = format!("{year}-01-01T00:00:00Z");
            permission(app, id, w, cx);
        }
        let order = [first.clone(), second.clone()];
        assert_eq!(app.waiting_rows(), order);
        app.select(&first, w, cx);
        answered(app, "a", w, cx);
        app.catalog.get_mut(&first).unwrap().saved_at = "2001-01-01T00:00:00Z".into();
        assert!(!asks(app, &first, w, cx));
        assert_eq!(app.badge_count(), Some(1));
        assert_eq!(app.waiting_rows(), order, "the row stays under the pointer");
        app.select(&second, w, cx);
        assert_eq!(app.waiting_rows(), [second.clone()]);

        // The open session is listed too when it asks, and stays after that.
        app.held = None;
        app.sync(w, cx);
        answered(app, "b", w, cx);
        assert!(!asks(app, &second, w, cx));
        assert_eq!(app.waiting_rows(), [second]);
        assert_eq!(app.badge_count(), Some(0));
    });
}

#[gpui_kit::test]
fn another_machine_that_starts_to_wait_is_announced_once(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut keys = Vec::new();
        for id in ["old", "new"] {
            let harness = json!({"executable":"agent","args":[],"cwd":"/work/far"});
            let key = app.catalog.create("desk".into(), harness);
            let entry = app.catalog.get_mut(&key).unwrap();
            entry.title = id.into();
            entry.session_id = Some(id.into());
            keys.push(key);
        }
        app.mesh = json!({"joined":true, "hosts":{"desk":[]}});
        let mut report = |app: &mut Kernel, states: Value| {
            let info = json!({"name":"Desk", "states":states});
            app.hosts.insert("desk".into(), info);
            app.attention_tick(w, cx);
        };
        report(app, json!({"old":"attention", "new":"working"}));
        assert_eq!(app.badge_count(), Some(1), "it waited before: listed only");
        assert!(!app.has_alert(&keys[0]) && !app.has_alert(&keys[1]));
        report(app, json!({"old":"attention", "new":"attention"}));
        assert_eq!(app.badge_count(), Some(2));
        assert!(app.has_alert(&keys[1]) && !app.has_alert(&keys[0]));
        // Attaching to it does not make the count flicker.
        app.sessions.entry(keys[1].clone()).or_default().connecting = true;
        report(app, json!({"old":"attention", "new":"attention"}));
        assert_eq!(app.badge_count(), Some(2));
        app.sessions.clear();
        report(app, json!({"old":"attention"}));
        assert_eq!(app.badge_count(), Some(1));
        assert!(!app.has_alert(&keys[1]), "answered somewhere else");
    });
}

#[gpui_kit::test]
fn rows_say_only_what_is_known_about_a_working_agent(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = add(app, "a", true, w, cx);
        open_session(app, "b", w, cx);
        app.sidebar = true;
        let ago = |minutes: u64| Instant::now().checked_sub(Duration::from_secs(minutes * 60 + 1));
        let update = |u: Value| json!({"kind":"update","data":{"sessionId":"a","update":u}});
        let mut says = |app: &mut Kernel| {
            app.sample_progress(cx);
            app.progress
                .get(&key)
                .map(|p| (p.step.clone(), p.time.clone()))
                .unwrap_or_default()
        };
        let say = |step: &str, time: &str| (step.to_owned(), time.to_owned());
        assert_eq!(says(app), say("", ""), "idle");

        let state = &mut app.sessions.get_mut(&key).unwrap().state;
        state.submit("Do it".into(), false);
        state.event(&update(json!({"sessionUpdate":"agent_thought_chunk",
            "content":{"type":"text","text":"Hm"}})));
        state.started = ago(4);
        assert_eq!(says(app), say("Thinking", "Working · 4m"));

        let state = &mut app.sessions.get_mut(&key).unwrap().state;
        state.heard = ago(6);
        assert_eq!(
            says(app),
            say("", "Quiet for 6m"),
            "not writing or thinking"
        );

        let state = &mut app.sessions.get_mut(&key).unwrap().state;
        state.event(&update(
            json!({"sessionUpdate":"tool_call","toolCallId":"t",
            "title":"cargo test\n--all","status":"in_progress"}),
        ));
        state.started = ago(64);
        assert_eq!(says(app), say("cargo test", "Working · 1h 4m"));
        app.sessions.get_mut(&key).unwrap().state.heard = ago(6);
        assert_eq!(says(app), say("cargo test", "Quiet for 6m"));

        // A replay without ages does not tell when the turn began.
        let mut state = Transcript::default();
        let running = update(json!({"sessionUpdate":"state_update","state":"running"}));
        state.connected(&json!({"sessionId":"a","meshReplay":[running]}));
        assert!(state.running && state.begun().is_none());
        app.sessions.get_mut(&key).unwrap().state = state;
        assert_eq!(says(app), say("", ""));
    });
}

#[gpui_kit::test]
fn background_progress_does_not_redraw_the_window(cx: &mut TestAppContext) {
    use std::{cell::Cell, rc::Rc};
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = add(app, "a", true, w, cx);
        open_session(app, "b", w, cx);
        work_on(app, &key);
    });
    cx.run_until_parked();
    let redraws = Rc::new(Cell::new(0));
    let seen = redraws.clone();
    cx.update(|_, cx| {
        cx.observe(&app, move |_, _| seen.set(seen.get() + 1))
            .detach();
    });
    let mut send = |id: &str, u: Value| {
        let before = redraws.get();
        app.update_in(cx, |app, w, cx| {
            let event = json!([{"connectionId":format!("alias-{id}"),"kind":"update",
                "data":{"sessionId":id,"update":u}}]);
            let message = runtime::Message::Event("acp-events".into(), event);
            app.receive(std::iter::once(message), w, cx);
        });
        cx.run_until_parked();
        redraws.get() - before
    };
    let text = || {
        json!({"sessionUpdate":"agent_message_chunk","messageId":"m",
            "content":{"type":"text","text":"x"}})
    };
    for _ in 0..20 {
        assert_eq!(send("a", text()), 0);
    }
    assert!(send("b", text()) > 0, "the open session does");
    let done = json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"});
    assert!(send("a", done) > 0, "and so does a new state");
}

#[gpui_kit::test]
fn sessions_that_approve_by_themselves_are_marked(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = add(app, "a", true, w, cx);
        let marked = |app: &Kernel| app.unattended(app.catalog.get(&key).unwrap());
        assert!(!marked(app));
        let session = app.sessions.get_mut(&key).unwrap();
        session.state.approvals = json!({"session":true});
        assert!(marked(app));
        // Nobody tells this about a session that is not attached here.
        app.sessions.remove(&key);
        assert!(!marked(app));
    });
}

#[gpui_kit::test]
fn numbers_keep_their_sessions_while_the_modifier_is_down(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    let (a, b) = app.update_in(cx, |app, w, cx| {
        let keys = (add(app, "a", true, w, cx), add(app, "b", true, w, cx));
        app.sidebar = true;
        w.activate_window();
        app.focus(w, cx);
        keys
    });
    cx.run_until_parked();
    let held = cx.update(|_, cx| Modifiers::secondary_key(cx));
    cx.simulate_modifiers_change(held);
    app.update_in(cx, |app, w, cx| {
        assert_eq!(app.sidebar_order(), [a.clone(), b.clone()]);
        permission(app, "b", w, cx);
        assert_eq!(app.sidebar_order()[0], b, "the rows moved");
        assert_eq!(app.number(&a), None, "a quick press shows nothing");
    });
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    app.update_in(cx, |app, w, cx| {
        assert_eq!((app.number(&a), app.number(&b)), (Some(1), Some(2)));
        app.execute(palette::Command::Jump(0), w, cx);
        assert_eq!(app.active(), Some(a.as_str()));
    });
    cx.simulate_modifiers_change(Modifiers::default());
    app.update_in(cx, |app, w, cx| {
        assert_eq!(app.number(&a), None);
        app.execute(palette::Command::Jump(0), w, cx);
        assert_eq!(app.active(), Some(b.as_str()), "the order as it is now");
    });
}

#[gpui_kit::test]
fn an_archived_session_keeps_its_process_until_the_user_ends_it(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        app.archive_session(&key, w, cx);
        app.notices = Default::default();
        for _ in 0..3 {
            app.lifecycle_tick(w, cx);
        }
        assert!(take(&mut jobs, "acp_disconnect").is_empty());
        assert!(app.catalog.get(&key).unwrap().archived);
        assert!(app.has_process(app.catalog.get(&key).unwrap()));

        // Opened from Archived, its menu still offers the deliberate way.
        app.select(&key, w, cx);
        let groups = app.session_commands();
        let last = groups.last().unwrap().1.last().unwrap();
        assert_eq!(last.1, "End agent process");
        app.execute(last.0.clone(), w, cx);
        let (_, done) = take(&mut jobs, "acp_disconnect").remove(0);
        done(app, Ok(Value::Null), w, cx);
        let entry = app.catalog.get(&key).unwrap();
        assert!(entry.archived && !app.has_process(entry));
    });
}

#[gpui_kit::test]
fn a_request_that_the_agent_takes_back_stops_asking(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = add(app, "a", true, w, cx);
        open_session(app, "b", w, cx);
        work_on(app, &key);
        permission(app, "a", w, cx);
        assert!(asks(app, &key, w, cx) && app.has_alert(&key));
        let data = json!({"requestId":"ask-a", "withdrawn":true});
        event(app, "a", "action-resolved", data, w, cx);
        assert!(!asks(app, &key, w, cx));
        assert_eq!(app.badge_count(), Some(0));
        assert!(app.waiting_rows().is_empty() && !app.has_alert(&key));
        assert_eq!(activity(app, &key), Activity::Working);
    });
}

#[gpui_kit::test]
fn a_first_approval_counts_only_for_the_request_it_was_given_to(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    let (mut jobs, key) = app.update_in(cx, |app, w, cx| {
        let jobs = serve(app);
        (jobs, open_session(app, "a", w, cx))
    });
    let request = |id: &str| {
        json!({"requestId":id, "sessionId":"a", "subject":{"command":"ls\n".repeat(300)},
            "toolCall":{"toolCallId":"t"},
            "options":[{"kind":"allow_once","optionId":"o"},{"kind":"allow_always","optionId":"always"},
                {"kind":"reject_once","optionId":"r"}]})
    };
    let gone = |id: &str| json!({"requestId":id, "withdrawn":"agent"});
    let tell = |cx: &mut VisualTestContext, events: Vec<(&str, Value)>| {
        app.update_in(cx, |app, w, cx| {
            for (kind, data) in events {
                event(app, "a", kind, data, w, cx);
            }
            if app.question.is_some() {
                app.execute(palette::Command::Answer, w, cx);
            }
        });
        cx.run_until_parked();
    };
    // Which requests were approved by one press of a key.
    let mut press = |cx: &mut VisualTestContext, key: &str| {
        app.update(cx, |app, cx| app.questions.update(cx, |q, _| q.settled()));
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        let sent = take(&mut jobs, "acp_permission").into_iter();
        sent.map(|(args, _)| (args["requestId"].clone(), args["optionId"].clone()))
            .collect::<Vec<_>>()
    };
    let approved = |id: &str| vec![(json!(id), json!("o"))];

    // Withdrawn, and another one with the same text comes later.
    tell(cx, vec![("permission", request("1"))]);
    assert_eq!(press(cx, "y"), [], "shows the end");
    tell(cx, vec![("action-resolved", gone("1"))]);
    assert_eq!(press(cx, "y"), [], "nothing is asked");
    tell(cx, vec![("permission", request("2"))]);
    assert_eq!(press(cx, "y"), [], "the second request starts over");
    // Replaced at once by one that waited behind it.
    tell(
        cx,
        vec![("permission", request("3")), ("action-resolved", gone("2"))],
    );
    assert_eq!(press(cx, "y"), []);
    assert_eq!(press(cx, "y"), approved("3"));
    app.update_in(cx, |app, w, cx| {
        app.answer_settled(&key, "3", Ok(()), w, cx);
        app.sync(w, cx);
        assert!(app.question.is_none());
    });

    // The step that confirms a lasting approval does not carry over either.
    tell(cx, vec![("permission", request("4"))]);
    assert_eq!(press(cx, "a"), [], "shows the end");
    assert_eq!(press(cx, "a"), [], "asks to confirm");
    tell(
        cx,
        vec![("permission", request("5")), ("action-resolved", gone("4"))],
    );
    assert_eq!(press(cx, "enter"), []);
    assert_eq!(press(cx, "y"), []);
    // The same request is about something else now.
    let changed = json!({"sessionId":"a","update":{"sessionUpdate":"tool_call","toolCallId":"t",
        "title":"Edit","kind":"edit","content":[{"type":"diff","path":"a.rs","oldText":"",
        "newText":"x\n".repeat(300)}]}});
    tell(cx, vec![("update", changed)]);
    assert_eq!(press(cx, "y"), [], "the change was not in view");
    assert_eq!(press(cx, "y"), approved("5"));

    // An answer that was lost can be given again, but only to that request.
    app.update_in(cx, |app, w, cx| {
        app.answer_settled(&key, "5", Err("lost".into()), w, cx);
        app.sync(w, cx);
        app.execute(palette::Command::Answer, w, cx);
    });
    cx.run_until_parked();
    assert_eq!(press(cx, "y"), approved("5"));
    tell(
        cx,
        vec![("action-resolved", gone("5")), ("permission", request("6"))],
    );
    assert_eq!(press(cx, "y"), []);
}

#[gpui_kit::test]
fn a_message_after_a_refusal_does_not_keep_the_session_asking(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    let key = app.update_in(cx, |app, w, cx| {
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        let options = json!([{"optionId":"r","name":"Reject","kind":"reject_once"}]);
        let data = json!({"requestId":"1","sessionId":"a","title":"Run","options":options});
        event(app, "a", "permission", data, w, cx);
        assert!(asks(app, &key, w, cx));
        let editor = app.sessions[&key].views.as_ref().unwrap().editor.clone();
        editor.update(cx, |ed, cx| ed.set_draft("no".into(), w, cx));
        app.questions.update(cx, |q, _| q.settled());
        app.redirect(&key, w, cx);
        assert_eq!(app.sessions[&key].queued.len(), 1);
        key
    });
    cx.run_until_parked();
    app.update_in(cx, |app, w, cx| {
        app.answer_settled(&key, "1", Ok(()), w, cx);
        app.sync(w, cx);
        assert!(!asks(app, &key, w, cx), "the message goes out by itself");
        assert_eq!(app.badge_count(), Some(0));
        assert_eq!(
            app.waiting_rows(),
            [key],
            "its row stays until another opens"
        );
    });
}

#[gpui_kit::test]
fn removing_the_message_after_a_refusal_frees_the_next_request(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = open_session(app, "a", w, cx);
        work_on(app, &key);
        let ask = |app: &mut Kernel, id: &str, w: &mut Window, cx: &mut Context<Kernel>| {
            let options = json!([{"optionId":"r","name":"Reject","kind":"reject_once"}]);
            let data = json!({"requestId":id,"sessionId":"a","title":"Run","options":options});
            event(app, "a", "permission", data, w, cx);
        };
        ask(app, "1", w, cx);
        let editor = app.sessions[&key].views.as_ref().unwrap().editor.clone();
        editor.update(cx, |ed, cx| ed.set_draft("no".into(), w, cx));
        app.questions.update(cx, |q, _| q.settled());
        app.redirect(&key, w, cx);
        assert!(app.sessions[&key].redirecting());
        // Another request is open, so the message waits when the refusal is through.
        ask(app, "2", w, cx);
        app.answer_settled(&key, "1", Ok(()), w, cx);
        assert_eq!(app.sessions[&key].queued.len(), 1);
        assert!(app.sessions[&key].redirecting());
        app.sessions.get_mut(&key).unwrap().queued.take_at(0);
        assert!(!app.sessions[&key].redirecting());
    });
}

#[gpui_kit::test]
fn session_actions_start_with_the_everyday_ones(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        open_session(app, "a", w, cx);
        let groups = app.session_commands();
        let names: Vec<_> = groups.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["Conversation", "Session", "Agent"]);
        assert_eq!(groups[1].1[0].1, "Archive session");
        assert_eq!(groups[2].1.last().unwrap().1, "End agent process");
        let flat: Vec<_> = groups.into_iter().flat_map(|(_, list)| list).collect();
        assert!(flat == app.commands(true)[0], "search offers the same");
    });
}

#[gpui_kit::test]
fn a_phone_names_the_machine_only_when_it_helps(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update(cx, |app, _| {
        let mut add = |host: &str, cwd: &str| {
            let harness = json!({"executable":"agent","args":[],"cwd":cwd});
            let key = app.catalog.create(host.into(), harness);
            let entry = app.catalog.get_mut(&key).unwrap();
            entry.title = "Task".into();
            entry.session_id = Some(key.clone());
            key
        };
        let alone = add("desk", "/work/alone");
        let shared = add("desk", "/work/shared");
        let away = add("laptop", "/work/other");
        add("tower", "/work/shared");
        app.mesh = json!({"hosts":{"desk":[], "tower":[]}});
        let helps = |key: &str, phone| app.machine_helps(app.catalog.get(key).unwrap(), phone);
        assert!(!helps(&alone, true) && helps(&alone, false));
        assert!(helps(&shared, true) && helps(&away, true));
    });
}

// Changes

fn reviewed() -> Value {
    json!({"git":true, "worktrees":["/work/a"], "root":"/work/a", "prefix":"", "session":true,
    "since":"since", "against":"1234567890123456789012345678901234567890", "patch":
    "diff --git a/one.rs b/one.rs\n--- a/one.rs\n+++ b/one.rs\n@@ -1 +1 @@\n-old\n+new\n",
    "changes":[
        {"path":"one.rs", "status":"M", "added":1, "removed":1, "stamp":"1"},
        {"path":"two.rs", "status":"A", "untracked":true, "added":1, "removed":0, "stamp":"2", "content":"two\n"}
    ]})
}

/// Open the changes of a session and answer the host's part.
fn review(
    app: &Entity<Kernel>,
    jobs: &mut Jobs,
    value: Value,
    cx: &mut gpui_kit::VisualTestContext,
) {
    let mut asked = take(jobs, "workspace_review");
    let (_, done) = asked.pop().expect("a review was asked for");
    app.update_in(cx, |app, w, cx| done(app, Ok(value), w, cx));
    cx.run_until_parked();
}

fn draft(app: &Entity<Kernel>, key: &str, cx: &mut gpui_kit::VisualTestContext) -> String {
    app.read_with(cx, |app, _| app.catalog.get(key).unwrap().draft.clone())
}

#[gpui_kit::test]
fn picked_lines_go_into_the_draft_and_nothing_is_sent(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    // Wide enough for both, and then too narrow.
    for width in [1280., 800.] {
        cx.simulate_resize(size(px(width), px(800.)));
        let (key, mut jobs) = app.update_in(cx, |app, w, cx| {
            let jobs = serve(app);
            let key = open_session(app, "a", w, cx);
            app.open_environment(w, cx);
            (key, jobs)
        });
        review(&app, &mut jobs, reviewed(), cx);
        app.update_in(cx, |app, w, _| {
            assert!(app.reviewing());
            assert_eq!(app.docks_review(w), width > 1100.);
        });
        cx.simulate_keystrokes("n enter");
        cx.run_until_parked();
        cx.simulate_input("Why?");
        cx.run_until_parked();
        let text = draft(&app, &key, cx);
        assert_eq!(text, "Why?");
        assert!(take(&mut jobs, "session/prompt").is_empty());
        app.update_in(cx, |app, w, cx| {
            let message = |app: &Kernel, cx: &mut Context<Kernel>| {
                let editor = app.sessions[&key].views.as_ref().unwrap().editor.clone();
                editor.update(cx, |ed, cx| ed.message(cx)).unwrap().0
            };
            let sent = "one.rs, line 1:\n```diff\n-old\n+new\n```\n\nWhy?";
            assert_eq!(message(app, cx), sent);
            // Another composer takes over when the session is opened again.
            app.stash_draft_files(&key, cx);
            app.sessions.get_mut(&key).unwrap().views = None;
            app.mount(&key, w, cx);
            assert_eq!(message(app, cx), sent);
        });
        // The conversation comes back where the review took its place.
        app.update_in(cx, |app, w, cx| {
            assert_eq!(app.reviewing(), width > 1100.);
            if app.reviewing() {
                app.close_environment(w, cx);
            }
        });
    }
}

#[gpui_kit::test]
fn a_changed_line_opens_in_the_editor_of_this_computer(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    let (key, mut jobs) = app.update_in(cx, |app, w, cx| {
        let jobs = serve(app);
        app.editors.found = editors::sample();
        let key = open_session(app, "a", w, cx);
        app.open_environment(w, cx);
        (key, jobs)
    });
    review(&app, &mut jobs, reviewed(), cx);
    let opened = |app: &Entity<Kernel>, cx: &mut gpui_kit::VisualTestContext| {
        app.update(cx, |app, _| std::mem::take(&mut app.editors.opened))
    };
    // The removed line is picked first. The new one is where it was.
    cx.simulate_keystrokes("n e");
    let (cursor, zed) = (
        "/Applications/Cursor.app/cursor",
        "/Applications/Zed.app/cli",
    );
    let goto = vec!["-g".to_owned(), "/work/a/one.rs:1".into()];
    assert_eq!(opened(&app, cx), [(cursor.into(), goto)]);
    // Lines that wait in the message stay there while others are opened.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    app.update_in(cx, |app, w, cx| app.focus_review(w, cx));
    cx.simulate_keystrokes("n e");
    assert_eq!(opened(&app, cx).len(), 1);
    app.update_in(cx, |app, _, cx| {
        let editor = app.sessions[&key].views.as_ref().unwrap().editor.clone();
        let sent = editor.update(cx, |ed, cx| ed.message(cx)).unwrap().0;
        assert_eq!(sent.matches("one.rs, line").count(), 1);
    });
    app.update_in(cx, |app, w, cx| {
        assert!(app.reviewing(), "the review stays as it was");
        app.catalog.settings.editor = "Zed".into();
        assert_eq!(app.edit_label(&key).unwrap().as_ref(), "Open in Zed");
        // An editor that is gone does not leave the user without one.
        app.catalog.settings.editor = "Vim".into();
        assert_eq!(app.edit_label(&key).unwrap().as_ref(), "Open in Cursor");
        app.catalog.settings.editor = "Zed".into();
        app.open_file(&key, "src/x.rs#L7-L9", None, w, cx);
        let line = Some(7);
        app.open_in_editor(&key, "/work/a/src/x.rs", line, cx);
        app.show(Panel::None, w, cx);
    });
    let place = vec!["/work/a/src/x.rs:7".to_owned()];
    assert_eq!(opened(&app, cx), [(zed.into(), place)]);
    // A workspace file would open the project, and could get it trusted. Nothing
    // is started, and the user gets the path.
    app.update_in(cx, |app, _, cx| {
        app.open_in_editor(&key, "/work/a/x.code-workspace", None, cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("/work/a/x.code-workspace"));
    });
    assert!(opened(&app, cx).is_empty());
    // Without a known editor, a Mac has its text editor. Never the default app
    // of the file, which could run it.
    app.update_in(cx, |app, _, cx| {
        let found = std::mem::take(&mut app.editors.found);
        let label = app.edit_label(&key).unwrap();
        app.open_in_editor(&key, "/work/a/run.command", Some(2), cx);
        if cfg!(target_os = "macos") {
            assert_eq!(label.as_ref(), "Open in text editor");
            let args = vec!["-t".to_owned(), "/work/a/run.command".into()];
            let started = std::mem::take(&mut app.editors.opened);
            assert_eq!(started, [("/usr/bin/open".into(), args)]);
        } else {
            assert_eq!(label.as_ref(), "Copy path");
            assert!(app.editors.opened.is_empty());
        }
        app.editors.found = found;
    });
    // An editor here cannot reach another machine, and nothing pretends it can.
    app.update_in(cx, |app, w, cx| {
        app.catalog.get_mut(&key).unwrap().host = "studio".into();
        assert_eq!(app.edit_label(&key).unwrap().as_ref(), "Copy path");
        app.open_in_editor(&key, "/work/a/one.rs", Some(1), cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("/work/a/one.rs:1"));
        assert!(app.has_notices());
        let _ = w;
    });
    assert!(opened(&app, cx).is_empty());
}

#[gpui_kit::test]
fn a_viewed_file_is_new_again_when_the_agent_changes_it(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    let (key, mut jobs) = app.update_in(cx, |app, w, cx| {
        let jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        app.open_environment(w, cx);
        (key, jobs)
    });
    review(&app, &mut jobs, reviewed(), cx);
    cx.simulate_keystrokes("] v");
    let marks = |app: &Entity<Kernel>, cx: &mut gpui_kit::VisualTestContext| {
        app.read_with(cx, |app, _| app.catalog.get(&key).unwrap().viewed.clone())
    };
    assert_eq!(marks(&app, cx)["/work/a/one.rs"], "1");
    // The end of a turn asks again, and stops a check that is still running.
    let mut value = reviewed();
    value["changes"][0]["stamp"] = json!("1b");
    app.update_in(cx, |app, w, cx| {
        work_on(app, &key);
        idle(app, "a", "end_turn", w, cx);
        app.refresh_review(&key, cx);
    });
    let mut asked = calls(&mut jobs);
    let names: Vec<_> = asked.iter().map(|(name, ..)| name.as_str()).collect();
    assert!(names.ends_with(&[
        "workspace_review",
        "workspace_review_cancel",
        "workspace_review"
    ]));
    let (_, _, done) = asked.pop().unwrap();
    app.update_in(cx, |app, w, cx| done(app, Ok(value), w, cx));
    cx.run_until_parked();
    assert!(marks(&app, cx).is_empty());
}

#[gpui_kit::test]
fn a_covered_request_can_be_reached_and_escape_steps_back(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    cx.simulate_resize(size(px(800.), px(800.)));
    let mut jobs = app.update_in(cx, |app, w, cx| {
        let jobs = serve(app);
        open_session(app, "a", w, cx);
        app.open_environment(w, cx);
        jobs
    });
    review(&app, &mut jobs, reviewed(), cx);
    // The first Escape clears the picked lines, the second closes the review.
    cx.simulate_keystrokes("n escape");
    app.read_with(cx, |app, _| assert!(app.reviewing()));
    cx.simulate_keystrokes("escape");
    app.update_in(cx, |app, w, cx| {
        assert!(!app.reviewing());
        app.open_environment(w, cx);
        let data = json!({"requestId":"r", "sessionId":"a", "title":"Run", "subject":{"type":"command", "command":"ls"},
            "options":[{"optionId":"once", "name":"Allow once", "kind":"allow_once"}]});
        event(app, "a", "permission", data, w, cx);
        assert!(app.question.is_some());
        app.go_to_request(w, cx);
        assert!(!app.reviewing());
    });
    cx.run_until_parked();
    app.update_in(cx, |app, w, cx| {
        assert!(app.questions.read(cx).focused(w, cx));
    });
}

#[gpui_kit::test]
fn the_start_is_recorded_before_the_agent_and_kept_with_its_session(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = add(app, "a", true, w, cx);
        app.sessions.insert(key.clone(), Session::default());
        app.catalog.get_mut(&key).unwrap().session_id = None;
        app.connect(&key, json!("new"), false);
        let mut asked = calls(&mut jobs);
        let names: Vec<_> = asked.iter().map(|(name, ..)| name.clone()).collect();
        assert_eq!(names, ["workspace_start", "acp_connect"]);
        let (_, _, connect) = asked.pop().unwrap();
        let (_, args, start) = asked.pop().unwrap();
        assert_eq!(args, json!({"path":"/work/a"}));
        start(app, Ok(json!({"commit":"unborn"})), w, cx);
        assert!(take(&mut jobs, "workspace_start").is_empty(), "no ID yet");
        connect(app, Ok(json!({"sessionId":"s1"})), w, cx);
        let kept = take(&mut jobs, "workspace_start");
        assert_eq!(
            kept[0].0,
            json!({"path":"/work/a", "home":"/work/a", "session":"s1", "start":{"commit":"unborn"}})
        );
        // A resumed session keeps the start that it has.
        let key = add(app, "b", true, w, cx);
        app.sessions.insert(key.clone(), Session::default());
        app.connect(&key, json!("resume"), false);
        assert!(take(&mut jobs, "workspace_start").is_empty());
    });
}

#[gpui_kit::test]
fn the_changes_are_a_part_of_the_window_for_the_keyboard(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    cx.simulate_resize(size(px(1280.), px(800.)));
    let mut jobs = app.update_in(cx, |app, w, cx| {
        let jobs = serve(app);
        open_session(app, "a", w, cx);
        app.sidebar = true;
        app.open_environment(w, cx);
        jobs
    });
    review(&app, &mut jobs, reviewed(), cx);
    let at = |cx: &mut gpui_kit::VisualTestContext| {
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            if app.review_focused(w, cx) {
                "changes"
            } else if app.regions.sidebar.contains_focused(w, cx) {
                "sidebar"
            } else if app.regions.conversation.contains_focused(w, cx) {
                "conversation"
            } else {
                "composer"
            }
        })
    };
    assert_eq!(at(cx), "changes");
    for (key, place) in [
        ("shift-f6", "composer"),
        ("f6", "changes"),
        ("f6", "sidebar"),
        ("f6", "conversation"),
    ] {
        cx.simulate_keystrokes(key);
        assert_eq!(at(cx), place);
    }
    // Alone on the page, it takes turns with the sidebar only.
    cx.simulate_resize(size(px(1000.), px(800.)));
    cx.run_until_parked();
    app.update_in(cx, |app, w, cx| {
        app.sidebar = true;
        app.focus(w, cx);
    });
    assert_eq!(at(cx), "changes");
    cx.simulate_keystrokes("f6");
    assert_eq!(at(cx), "sidebar");
    cx.simulate_keystrokes("f6");
    assert_eq!(at(cx), "changes");
}

#[gpui_kit::test]
fn escape_leaves_a_child_session_only_when_nothing_else_wants_it(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    let (root, child) = app.update_in(cx, |app, w, cx| {
        let root = add(app, "root", true, w, cx);
        let child = add(app, "child", true, w, cx);
        let entry = app.catalog.get_mut(&child).unwrap();
        entry.harness["parentKey"] = json!("agent\n/work/root\nroot");
        work_on(app, &child);
        app.select(&child, w, cx);
        assert!(app.parent_bar(cx).is_some());
        (root, child)
    });
    let on = |cx: &mut gpui_kit::VisualTestContext| {
        app.read_with(cx, |app, _| app.active().unwrap().to_owned())
    };
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert_eq!(on(cx), child, "it stops the turn first");
    app.update_in(cx, |app, w, cx| idle(app, "child", "cancelled", w, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert_eq!(on(cx), root);
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert_eq!(on(cx), root, "the main agent has no parent");
}

#[gpui_kit::test]
fn page_keys_scroll_the_conversation_from_a_short_draft(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let key = add(app, "a", true, w, cx);
        app.select(&key, w, cx);
        for i in 0..12 {
            let text = format!("Message {i}\n\n{}", "A paragraph.\n\n".repeat(20));
            let content = json!({"type":"text","text":text});
            for kind in ["user_message_chunk", "agent_message_chunk"] {
                let u = json!({"sessionUpdate":kind,"content":content});
                update(app, "a", u, w, cx);
            }
        }
        app.sync(w, cx);
    });
    cx.run_until_parked();
    let top = |cx: &mut gpui_kit::VisualTestContext| {
        cx.run_until_parked();
        app.read_with(cx, |app, cx| {
            let timeline = app.shown_timeline().unwrap();
            let top = timeline.read(cx).list.logical_scroll_top();
            (top.item_ix, f32::from(top.offset_in_item))
        })
    };
    let end = top(cx);
    cx.simulate_keystrokes("h i pageup");
    let above = top(cx);
    assert!(above < end, "{above:?} {end:?}");
    cx.simulate_keystrokes("pagedown");
    assert!(top(cx) > above);
    cx.simulate_keystrokes("pageup");
    let above = top(cx);
    cx.simulate_keystrokes("shift-enter x pageup");
    assert_eq!(top(cx), above, "the draft has lines to move over");
}

#[gpui_kit::test]
fn a_message_for_later_waits_for_the_end_of_a_turn_that_could_take_it(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        kit(app, &key);
        work_on(app, &key);
        let later = |app: &mut Kernel, text: &str, cx: &mut Context<Kernel>| {
            let (text, blocks) = message(text);
            app.send_later(&key, text, blocks, cx);
        };
        later(app, "then test", cx);
        later(app, "then commit", cx);
        app.dequeue(&key, cx);
        assert!(take(&mut jobs, "kernel/steer").is_empty());
        // A message for now does not wait behind them, nor takes them along.
        say(app, &key, "use tabs", cx);
        let steers = take(&mut jobs, "kernel/steer");
        assert_eq!(steers.len(), 1);
        assert!(!steers[0].0.to_string().contains("then test"));
        assert_eq!(app.sessions[&key].queued.len(), 2);
        // The user can change their mind.
        app.send_waiting(&key, 1, "then commit", cx);
        assert_eq!(take(&mut jobs, "kernel/steer").len(), 1);

        idle(app, "a", "end_turn", w, cx);
        app.dequeue(&key, cx);
        let prompts = take(&mut jobs, "session/prompt");
        assert_eq!(prompts.len(), 1, "sent once");
        assert!(prompts[0].0.to_string().contains("then test"));
        assert!(app.sessions[&key].queued.is_empty());
    });
}

#[gpui_kit::test]
fn waiting_messages_keep_the_lines_they_quote(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        kit(app, &key);
        work_on(app, &key);
        let whole = |name: &str| {
            format!("{name}.rs, lines 2–3:\n```diff\n-\told\n+\tnew\n```\n\nCheck {name}")
        };
        for name in ["one", "two", "three", "four"] {
            let (text, blocks) = message(&whole(name));
            app.send_later(&key, text, blocks, cx);
        }
        // Move one up, and send another now.
        app.sessions.get_mut(&key).unwrap().queued.move_up(1);
        let texts = |app: &Kernel| -> Vec<_> {
            app.sessions[&key]
                .queued
                .iter()
                .map(|m| m.0.clone())
                .collect()
        };
        assert_eq!(texts(app), ["two", "one", "three", "four"].map(whole));
        app.send_waiting(&key, 1, &whole("one"), cx);
        let steers = take(&mut jobs, "kernel/steer");
        assert_eq!(steers.len(), 1);
        let has = |job: &Value, name: &str| {
            let quoted = json!(whole(name)).to_string();
            job.to_string().contains(quoted.trim_matches('"'))
        };
        assert!(has(&steers[0].0, "one"));

        // Stopping holds the rest. Editing one brings its reference back.
        app.cancel(&key, cx);
        idle(app, "a", "cancelled", w, cx);
        let kept = held(app, &key);
        assert!(
            ["two", "three", "four"]
                .iter()
                .all(|n| kept.contains(&whole(n)))
        );
        let index = kept.iter().position(|text| *text == whole("two")).unwrap();
        let waiting = app.unsent.take(&key, index, &whole("two")).unwrap();
        app.edit_held(&key, index, waiting, w, cx);
        assert_eq!(app.catalog.get(&key).unwrap().draft, "Check two");
        let editor = app.sessions[&key].views.as_ref().unwrap().editor.clone();
        assert_eq!(editor.read(cx).draft_files().count(), 1);
        let again = editor.update(cx, |ed, cx| ed.message(cx)).unwrap();
        assert_eq!(again.0, whole("two"));
    });
}

#[gpui_kit::test]
fn stopping_holds_messages_for_later_too(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        kit(app, &key);
        work_on(app, &key);
        let (text, blocks) = message("then test");
        app.send_later(&key, text, blocks, cx);
        app.cancel(&key, cx);
        assert_eq!(held(app, &key), ["then test"]);
        idle(app, "a", "cancelled", w, cx);
        assert_eq!(held(app, &key), ["then test"]);
        assert!(take(&mut jobs, "session/prompt").is_empty());
    });
}

#[gpui_kit::test]
fn starting_in_a_project_opens_a_blank_session_with_its_composer(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        open_session(app, "a", w, cx);
        let harness = json!({"harnessId":"kit","executable":"/bin/kit","args":["acp"],"cwd":"/work/b"});
        let sessions = app.catalog.sessions.len();
        // Text that an earlier version kept from its start form is not lost.
        app.unsent.leftover = "Fix it".into();
        app.start_in(String::new(), harness.clone(), w, cx);
        assert!(app.panel == Panel::None);
        assert_eq!(app.catalog.sessions.len(), sessions + 1);
        let blank = app.active().unwrap().to_owned();
        assert_eq!(app.catalog.get(&blank).unwrap().draft, "Fix it");
        assert!(app.unsent.leftover.is_empty());
        assert!(app.sessions[&blank].views.is_some());
        app.start_in(String::new(), harness.clone(), w, cx);
        assert_eq!(app.active(), Some(blank.as_str()), "a blank one comes back");
        // The session starts with the profile that the form chose.
        let mut launch = harness;
        launch["launchOptions"] = json!([{"configId":"mode","name":"Mode","category":"mode",
            "type":"select","value":"ask","label":"Ask first"}]);
        let event = workspace::WorkspaceEvent::Open {
            host: String::new(),
            harness: launch,
            session_id: None,
            title: "New session".into(),
            profile: None,
        };
        app.workspace_event(&event, w, cx);
        assert_eq!(app.catalog.sessions.len(), sessions + 2);
        let key = app.active().unwrap().to_owned();
        app.first_message(&key, "Fix it".into(), cx);
        assert_eq!(app.sessions[&key].queued.len(), 1);
        let mut jobs = serve(app);
        let mode = |value: &str| {
            json!({"configId":"mode","name":"Mode","category":"mode","type":"select",
                "currentValue":value,"options":[{"name":"Ask first","value":"ask"},{"name":"Auto","value":"auto"}]})
        };
        let s = app.sessions.get_mut(&key).unwrap();
        s.alias = "alias".into();
        s.connecting = false;
        s.wire["sessionId"] = json!("new");
        s.state.connected(&json!({"sessionId":"new"}));
        s.state.config = vec![mode("auto")];
        app.aliases.insert("alias".into(), key.clone());
        app.preferences_connected(&key, w, cx);
        app.dequeue(&key, cx);
        let calls = calls(&mut jobs);
        let names: Vec<_> = calls.iter().map(|(name, ..)| name.as_str()).collect();
        assert!(names.contains(&"session/set_config_option"), "{names:?}");
        assert!(!names.contains(&"session/prompt"), "the task waits for the mode");
    });
}

#[gpui_kit::test]
fn a_task_waits_when_its_mode_is_not_available(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        app.catalog.get_mut(&key).unwrap().harness["launchOptions"] = json!([
            {"configId":"mode","name":"Mode","category":"mode","type":"select","value":"plan","label":"Plan only"}]);
        app.sessions.get_mut(&key).unwrap().state.config = vec![
            json!({"configId":"mode","name":"Mode","category":"mode","type":"select",
                "currentValue":"auto","options":[{"name":"Auto","value":"auto"}]}),
        ];
        let blocks = message("Fix it");
        app.sessions.get_mut(&key).unwrap().queued.push_now(blocks);
        app.preferences_connected(&key, w, cx);
        app.dequeue(&key, cx);
        assert!(app.preferences_blocked(&key));
        assert!(take(&mut jobs, "session/prompt").is_empty(), "not with other permissions");
        assert_eq!(app.sessions[&key].queued.len(), 1);
    });
}

// Lost connections

/// A session on another machine, which can go offline.
fn remote(app: &mut Kernel, w: &mut Window, cx: &mut Context<Kernel>) -> String {
    route(app, true, w, cx);
    let key = open_session(app, "a", w, cx);
    let e = app.catalog.get_mut(&key).unwrap();
    e.host = "peer".into();
    e.network = "net".into();
    app.sessions.get_mut(&key).unwrap().route = "peer".into();
    key
}
fn route(app: &mut Kernel, online: bool, w: &mut Window, cx: &mut Context<Kernel>) {
    let hosts = if online {
        json!({"peer":["peer"]})
    } else {
        json!({})
    };
    app.apply_status(json!({"network":"net","hosts":hosts}), w, cx);
}

#[gpui_kit::test]
fn a_route_lost_during_a_settings_change_does_not_lock_the_composer(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = remote(app, w, cx);
        // The model picker does exactly this, then the machine goes away.
        let change = ("model".into(), json!("x"));
        app.preferences.changing.insert(key.clone(), change);
        app.configure(&key, "model", &json!("x"), None);
        let (_, reply) = take(&mut jobs, "session/set_config_option").remove(0);
        route(app, false, w, cx);
        reply(app, Err("offline".into()), w, cx);
        assert!(!app.sessions[&key].connected());
        route(app, true, w, cx);
        app.hosts
            .insert("peer".into(), json!({"states":{"a":"working"}}));
        app.recover_remote("peer");
        let (_, done) = take(&mut jobs, "acp_connect").remove(0);
        let mut wire = app.sessions[&key].wire.clone();
        wire["sessionId"] = json!("a");
        done(app, Ok(wire), w, cx);
        assert!(app.sessions[&key].connected());
        assert!(!app.preferences_blocked(&key));
    });
}

#[gpui_kit::test]
fn an_unconfirmed_message_survives_a_lost_connection_and_is_never_resent(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = remote(app, w, cx);
        for crash in [true, false] {
            kit(app, &key);
            work_on(app, &key);
            say(app, &key, "keep me", cx);
            let (_, done) = take(&mut jobs, "kernel/steer").remove(0);
            if crash {
                app.sessions.get_mut(&key).unwrap().route.clear();
                event(
                    app,
                    "a",
                    "exit",
                    json!({"message":"Agent exited: 9"}),
                    w,
                    cx,
                );
            } else {
                route(app, false, w, cx);
            }
            done(app, Err("Agent connection ended".into()), w, cx);
            assert_eq!(held(app, &key), ["keep me"]);
            let kept = app.unsent.take_all(&key).take_batch().unwrap();
            assert!(unsent::doubted(&kept.1), "it may have been delivered");

            // Only the user sends it again, and without the mark.
            let s = app.sessions.get_mut(&key).unwrap();
            s.alias = "alias-a".into();
            s.route = "peer".into();
            s.state = Transcript::default();
            app.aliases.insert("alias-a".into(), key.clone());
            app.unsent.hold(&key, [kept]);
            app.dequeue(&key, cx);
            assert!(calls(&mut jobs).iter().all(|c| c.0 != "session/prompt"));
            let kept = app.unsent.take(&key, 0, "keep me").unwrap();
            app.send(&key, kept.0, kept.1, cx);
            let (sent, _) = take(&mut jobs, "session/prompt").remove(0);
            let text = json!([{"type":"text","text":"keep me"}]);
            assert_eq!(sent["params"]["prompt"], text);
            app.sessions.get_mut(&key).unwrap().state = Transcript::default();
            route(app, true, w, cx);
            app.sessions.get_mut(&key).unwrap().alias = "alias-a".into();
            app.aliases.insert("alias-a".into(), key.clone());
        }
    });
}

#[gpui_kit::test]
fn a_machine_that_goes_offline_is_not_a_stopped_agent(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = remote(app, w, cx);
        work_on(app, &key);
        app.begin_stop(&key, vec![key.clone()], true, cx);
        assert_eq!(take(&mut jobs, "acp_cancel").len(), 1);
        route(app, false, w, cx);
        app.advance_stops(w, cx);
        assert!(!app.catalog.get(&key).unwrap().archived);
        assert!(!app.is_stopping(&key) && app.has_notices());
    });
}

#[gpui_kit::test]
fn a_v2_agent_takes_a_message_during_a_tool_call(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        app.sessions.get_mut(&key).unwrap().wire["protocolVersion"] = json!(2);
        let wire = app.sessions[&key].wire.clone();
        app.dock_connected(&key, &wire);
        work_on(app, &key);
        let tool = json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Build",
            "kind":"execute","status":"in_progress"});
        update(app, "a", tool, w, cx);
        say(app, &key, "use tabs", cx);
        assert_eq!(take(&mut jobs, "kernel/steer").len(), 1);
        assert!(app.sessions[&key].queued.is_empty());

        // A v1 agent gets it after the turn.
        app.sessions.get_mut(&key).unwrap().wire["protocolVersion"] = json!(1);
        say(app, &key, "then test", cx);
        assert!(take(&mut jobs, "kernel/steer").is_empty());
        assert_eq!(app.sessions[&key].queued.len(), 1);
    });
}

fn shared(access: &str) -> Value {
    json!({"joined":true, "network":"net", "local":"100.64.1.1", "hosts":{"theirs":["theirs"], "mine":["mine"]},
        "shared":{"theirs":{"link":"l", "owner":"sam@example.com", "access":access}}})
}

#[gpui_kit::test]
fn a_shared_session_is_only_followed_until_its_owner_allows_more(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        let key = open_session(app, "a", w, cx);
        let entry = app.catalog.get_mut(&key).unwrap();
        (entry.host, entry.network) = ("theirs".into(), "net".into());
        let status = shared("read");
        app.apply_status(status, w, cx);
        app.sessions.get_mut(&key).unwrap().route = "theirs".into();
        let ask = json!({"requestId":"r", "sessionId":"a", "options":[]});
        let s = app.sessions.get_mut(&key).unwrap();
        s.wire = json!({"sessionId":"a"});
        s.connecting = false;
        s.state
            .pending
            .push(json!({"kind":"permission", "data":ask}));
        app.sync(w, cx);

        assert!(app.sessions[&key].connected());
        assert!(app.question.is_none(), "only its owner answers");
        assert!(!asks(app, &key, w, cx));
        let entry = app.catalog.get(&key).unwrap().clone();
        assert!(app.read_only(&entry));
        let actions = app.session_actions(&entry);
        assert!(
            actions
                .iter()
                .all(|(a, ..)| *a == palette::SessionAction::Pin)
        );
        assert!(!app.online().contains(&"theirs".to_owned()));
        assert!(app.online().contains(&"mine".to_owned()));

        // Nothing of ours reaches their catalog, and no agent starts there.
        calls(&mut jobs);
        app.publish(&key);
        app.start_in("theirs".into(), entry.harness.clone(), w, cx);
        assert!(calls(&mut jobs).is_empty());
        assert_eq!(app.active(), Some(key.as_str()));

        app.mesh["shared"]["theirs"]["access"] = json!("write");
        app.sync(w, cx);
        assert!(app.question.is_some());
        assert!(asks(app, &key, w, cx), "the user drives it now");
    });
}

#[gpui_kit::test]
fn sessions_leave_with_the_machine_that_is_no_longer_shared(cx: &mut TestAppContext) {
    let (app, cx) = open(cx);
    app.update_in(cx, |app, w, cx| {
        let mut jobs = serve(app);
        app.apply_status(shared("read"), w, cx);
        let polls = calls(&mut jobs);
        let catalogs = polls.iter().filter(|(name, ..)| name == "mesh_catalog");
        let seeded = catalogs.filter(|(_, args, _)| args["seed"].is_array());
        assert_eq!(seeded.count(), 1, "only our own machine gets our list");
        let row = json!([{"sessionId":"x", "cwd":"/a", "executable":"agent", "args":[]}]);
        app.catalog.merge_remote("theirs", &row);
        app.catalog.merge_remote("mine", &row);
        // Out of reach, but still shared.
        let mut status = shared("read");
        status["hosts"] = json!({});
        status["shared"]["theirs"]["access"] = Value::Null;
        app.apply_status(status.clone(), w, cx);
        assert_eq!(app.catalog.sessions.len(), 2);
        // Another tailnet says nothing about this one.
        app.apply_status(json!({"joined":true, "network":"other", "hosts":{}}), w, cx);
        assert_eq!(app.catalog.sessions.len(), 2);
        status["shared"] = json!({});
        app.apply_status(status, w, cx);
        let hosts: Vec<_> = app
            .catalog
            .sessions
            .iter()
            .map(|e| e.host.as_str())
            .collect();
        assert_eq!(hosts, ["mine"]);
    });
}

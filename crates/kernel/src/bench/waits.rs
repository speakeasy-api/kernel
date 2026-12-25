//! `--bench --waits` times what a user waits for: opening and switching
//! sessions, the palette, find, a busy sidebar and Changes. Everything goes
//! through the real window, with invented data and no service.
//!
//! For one action, `handle` is the work before anything can be drawn and `draw`
//! is the layout and paint of the frame that shows it. Both block the window.
//! `after` is the longest gap between the frames that follow.
use super::*;
use runtime::{Job, Message as Reply};
use tokio::sync::mpsc::UnboundedReceiver;

const SESSIONS: usize = 330;
const WORKSPACES: usize = 15;
/// Sessions with an attached agent, after the long ones.
const BUSY: usize = 6;
/// The most events that a session host replays.
const EVENTS: usize = 30_000;
const LONG: usize = 3;

#[derive(Serialize, Default)]
struct Action {
    handle: f64,
    draw: f64,
    after: f64,
}
#[derive(Serialize, Default)]
struct Stretch {
    frames: Vec<f64>,
    handle: Vec<f64>,
    seconds: f64,
    cpu: f64,
}
#[derive(Serialize, Default)]
struct Report {
    actions: std::collections::BTreeMap<&'static str, Vec<Action>>,
    stretches: std::collections::BTreeMap<&'static str, Vec<Stretch>>,
    /// Time until a result from a background thread is on screen.
    results: std::collections::BTreeMap<&'static str, Vec<f64>>,
}

struct Driver<'a> {
    app: Entity<Kernel>,
    cx: &'a mut AsyncWindowContext,
    jobs: UnboundedReceiver<Job>,
    report: Report,
    reply: String,
}

fn cpu() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // Safe: the buffer is a zeroed rusage, which the call fills in.
    let usage = unsafe {
        libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr());
        usage.assume_init()
    };
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    seconds(usage.ru_utime) + seconds(usage.ru_stime)
}

fn update(id: &str, update: Value) -> Value {
    json!({"kind":"update", "meshAgeMs":60_000, "data":{"sessionId":id, "update":update}})
}
fn text(kind: &str, message: String, text: &str) -> Value {
    json!({"sessionUpdate":kind, "messageId":message, "content":[{"type":"text", "text":text}]})
}

/// Turns as a session host replays them, each with tools and a reply.
fn replay(id: &str, events: usize, sample: &Message) -> Vec<Value> {
    let mut out = Vec::new();
    for turn in 0..events / 12 {
        let prompt = format!("{turn}. {}", sample.prompt);
        out.push(update(
            id,
            text("user_message", format!("user-{turn}"), &prompt),
        ));
        out.push(update(
            id,
            json!({"sessionUpdate":"state_update", "state":"running"}),
        ));
        for tool in 0..4 {
            let call = format!("tool-{turn}-{tool}");
            out.push(update(
                id,
                json!({"sessionUpdate":"tool_call", "toolCallId":call, "kind":"read",
                "title":format!("Read src/part_{tool}.rs"), "status":"in_progress",
                "rawInput":{"path":format!("src/part_{tool}.rs")}}),
            ));
            out.push(update(id, json!({"sessionUpdate":"tool_call_update", "toolCallId":call, "status":"completed",
                "content":[{"type":"content", "content":{"type":"text", "text":"pub fn part() {}\n".repeat(6)}}]})));
        }
        let reply: String = sample.reply.chars().take(700).collect();
        out.push(update(
            id,
            text("agent_message", format!("agent-{turn}"), &reply),
        ));
        out.push(update(
            id,
            json!({"sessionUpdate":"state_update", "state":"idle", "stopReason":"end_turn"}),
        ));
    }
    out
}

fn wire(id: &str, replay: Vec<Value>) -> Value {
    json!({
        "sessionId":id, "info":{"name":"kit", "title":"Kit"}, "configOptions":[],
        "capabilities":{"session":{"prompt":{"image":{}}, "resume":{}, "fork":{}, "list":{}}},
        "meshReplay":replay
    })
}

pub fn start(app: Entity<Kernel>, window: &mut Window, cx: &mut App) {
    let sample: Message = serde_json::from_str(include_str!("../../bench/turn.json")).unwrap();
    let jobs = app.update(cx, |app, cx| {
        let (service, jobs) = Runtime::fake();
        app.service = Some(service);
        // Look like the app from here on. Nothing can be saved or announced.
        app.benchmarking = false;
        app.catalog.settings.notifications = false;
        app.sidebar = true;
        let subjects = [
            "Refund partly used tickets",
            "Move seat locks",
            "Audit the booking API",
            "Fix the login page",
        ];
        for i in 0..SESSIONS {
            let cwd = format!("/work/project-{:02}", i % WORKSPACES);
            let harness = json!({"harnessId":"kit", "executable":"kit", "args":["acp"], "cwd":cwd});
            let key = app.catalog.create(String::new(), harness);
            let entry = app.catalog.get_mut(&key).unwrap();
            entry.title = format!("{} {i}", subjects[i % subjects.len()]);
            entry.session_id = Some(format!("s{i}"));
            entry.features = Some(json!({"resume":true}));
            entry.saved_at =
                (chrono::Utc::now() - chrono::Duration::minutes(i as i64 * 7)).to_rfc3339();
        }
        app.sync(window, cx);
        jobs
    });
    window
        .spawn(cx, async move |cx| {
            let mut driver = Driver {
                app,
                cx,
                jobs,
                report: Report::default(),
                reply: sample.reply.clone(),
            };
            driver.run(&sample).await;
            println!("WAITS {}", serde_json::to_string(&driver.report).unwrap());
            let _ = driver.cx.update(|_, cx| cx.quit());
        })
        .detach();
}

impl Driver<'_> {
    async fn pause(&mut self, ms: u64) {
        let timer = self
            .cx
            .background_executor()
            .timer(Duration::from_millis(ms));
        timer.await;
    }

    /// The time at which the next frame begins.
    async fn frame(&mut self) -> Instant {
        let (tx, rx) = async_channel::bounded(1);
        let _ = self.cx.update(|w, _| {
            w.on_next_frame(move |_, _| {
                let _ = tx.try_send(Instant::now());
            })
        });
        rx.recv().await.expect("the window is open")
    }

    /// Do something the way input does, and draw the result.
    async fn act(
        &mut self,
        name: &'static str,
        action: impl FnOnce(&mut Kernel, &mut Window, &mut Context<Kernel>),
    ) {
        let app = self.app.clone();
        self.input(name, move |w, cx| {
            app.update(cx, |app, cx| action(app, w, cx))
        })
        .await
    }

    async fn press(&mut self, name: &'static str, key: &'static str) {
        let key = Keystroke::parse(key).unwrap();
        self.input(name, move |w, cx| {
            w.dispatch_keystroke(key, cx);
        })
        .await
    }

    async fn input(&mut self, name: &'static str, action: impl FnOnce(&mut Window, &mut App)) {
        self.frame().await;
        let start = Instant::now();
        // The effects of the action run before this returns.
        let _ = self.cx.update(action);
        let handle = ms(start.elapsed());
        let start = Instant::now();
        let _ = self.cx.update(|w, cx| w.draw(cx).clear(cx));
        let draw = ms(start.elapsed());
        let mut after = 0_f64;
        let mut previous = self.frame().await;
        for _ in 0..6 {
            let now = self.frame().await;
            after = after.max(ms(now - previous));
            previous = now;
        }
        let actions = self.report.actions.entry(name).or_default();
        actions.push(Action {
            handle,
            draw,
            after,
        });
        self.pause(30).await;
    }

    /// What the app does with the answer to its latest request for `command`.
    fn request(&mut self, command: &str) -> runtime::Callback {
        let jobs = std::iter::from_fn(|| self.jobs.try_recv().ok());
        let asked = jobs.filter_map(|job| match job {
            Job::Call(_, asked, _, done) if asked == command => Some(done),
            _ => None,
        });
        asked.last().expect("the app asked for it")
    }

    /// Answer that request as its service would.
    async fn answer(&mut self, name: &'static str, command: &str, value: Value) {
        let (app, done) = (self.app.clone(), self.request(command));
        self.input(name, move |w, cx| {
            app.update(cx, |app, cx| {
                app.receive(std::iter::once(Reply::Result(done, Ok(value))), w, cx)
            })
        })
        .await
    }

    async fn open(&mut self, i: usize, events: usize, sample: &Message) {
        let key = self.key(i);
        let (select, shown) = match events {
            EVENTS => ("open long: select", "open long: conversation"),
            _ => ("open short: select", "open short: conversation"),
        };
        self.act(select, move |app, w, cx| app.select(&key, w, cx))
            .await;
        let id = format!("s{i}");
        let wire = wire(&id, replay(&id, events, sample));
        self.answer(shown, "acp_connect", wire).await;
    }

    fn key(&mut self, i: usize) -> String {
        self.app.read_with(self.cx, |app, _| {
            let id = format!("s{i}");
            let mut entries = app.catalog.sessions.iter();
            let entry = entries.find(|e| e.session_id.as_deref() == Some(&id));
            entry.expect("a session of the fixture").key.clone()
        })
    }

    /// Follow every frame for a while. `each` runs once per frame.
    async fn stretch(
        &mut self,
        name: &'static str,
        seconds: f64,
        mut each: impl FnMut(&mut Kernel, f64, &mut Window, &mut Context<Kernel>),
    ) {
        self.pause(300).await;
        let mut stretch = Stretch::default();
        let first = self.frame().await;
        let (mut previous, before) = (first, cpu());
        loop {
            let now = self.frame().await;
            let dt = ms(now - previous);
            stretch.frames.push(dt);
            previous = now;
            let app = self.app.clone();
            let start = Instant::now();
            let _ = self
                .cx
                .update(|w, cx| app.update(cx, |app, cx| each(app, dt, w, cx)));
            // Lets the window ask for files in view, and brings them.
            while let Ok(job) = self.jobs.try_recv() {
                if let Job::Call(_, command, args, done) = job
                    && command == "workspace_review"
                {
                    let value = demo::changes("changes-large", &args);
                    let reply = std::iter::once(Reply::Result(done, Ok(value)));
                    let app = self.app.clone();
                    let _ = self
                        .cx
                        .update(|w, cx| app.update(cx, |app, cx| app.receive(reply, w, cx)));
                }
            }
            stretch.handle.push(ms(start.elapsed()));
            if ms(now - first) >= seconds * 1000. {
                stretch.seconds = ms(now - first) / 1000.;
                break;
            }
        }
        stretch.cpu = cpu() - before;
        let stretches = self.report.stretches.entry(name).or_default();
        stretches.push(stretch);
    }

    /// Several agents write 25 times a second, in the open session or not.
    async fn stream(&mut self, name: &'static str, open: bool, wheel: Option<f32>) {
        let first = if open { LONG } else { LONG + 1 };
        let agents: Vec<_> = (first..LONG + BUSY).collect();
        let aliases: Vec<_> = agents.iter().map(|i| self.key(*i)).collect();
        let words = self.reply.clone();
        let (mut elapsed, mut sent, mut sampled) = (0., 0, 0.);
        self.stretch(name, 4., move |app, dt, w, cx| {
            elapsed += dt;
            if let Some(x) = wheel {
                scroll(x, -1.2 * dt as f32, w, cx);
            }
            if elapsed - sampled >= 2000. {
                sampled = elapsed;
                app.sample_progress(cx);
            }
            if elapsed < 40. * (sent + 1) as f64 {
                return;
            }
            sent += 1;
            let chunk: String = words
                .chars()
                .cycle()
                .skip(sent * 24 % 900)
                .take(24)
                .collect();
            let events: Vec<_> = agents
                .iter()
                .zip(&aliases)
                .map(|(i, key)| {
                    let id = format!("s{i}");
                    let mut event = update(
                        &id,
                        json!({"sessionUpdate":"agent_message_chunk", "messageId":name,
                        "content":{"type":"text", "text":chunk}}),
                    );
                    event["connectionId"] = json!(app.sessions[key].alias);
                    event
                })
                .collect();
            let events = Reply::Event("acp-events".into(), json!(events));
            app.receive(std::iter::once(events), w, cx);
        })
        .await;
    }

    async fn run(&mut self, sample: &Message) {
        self.pause(1000).await;
        for i in 0..LONG {
            self.open(i, EVENTS, sample).await;
        }
        for i in LONG..LONG + BUSY {
            self.open(i, 480, sample).await;
        }
        println!("READY");
        self.stretch("idle", 1., |_, _, _, _| {}).await;

        let (long, one, two) = (self.key(0), self.key(LONG), self.key(LONG + 1));
        for _ in 0..8 {
            for (name, key) in [
                ("switch to long", &long),
                ("switch to short", &one),
                ("switch to short", &two),
            ] {
                let key = key.clone();
                self.act(name, move |app, w, cx| app.select(&key, w, cx))
                    .await;
            }
        }

        for _ in 0..4 {
            self.act("palette: open", |app, w, cx| app.show(Panel::Search, w, cx))
                .await;
            for key in ["r", "e", "f", "u", "n", "d"] {
                self.press("palette: type", key).await;
            }
            for _ in 0..4 {
                self.press("palette: arrow", "down").await;
            }
            self.act("palette: close", |app, w, cx| app.show(Panel::None, w, cx))
                .await;
        }

        // The agents have work, so their rows show it.
        for i in LONG..LONG + BUSY {
            let key = self.key(i);
            self.act("agent starts", move |app, w, cx| {
                let session = app.sessions.get_mut(&key).unwrap();
                session.state.submit("Go on".into(), false);
                app.sync(w, cx);
            })
            .await;
        }
        let open = self.key(LONG);
        self.act("switch to short", move |app, w, cx| {
            app.select(&open, w, cx)
        })
        .await;
        self.stream("5 agents, none open", false, None).await;
        self.stream("6 agents, one open", true, None).await;
        self.act("sidebar: show every session", |app, _, cx| {
            for i in 0..WORKSPACES {
                let id = format!("/work/project-{i:02}");
                app.catalog.settings.expanded_workspaces.insert(id);
            }
            cx.notify();
        })
        .await;
        let rows = self
            .app
            .read_with(self.cx, |app, _| app.sidebar_order().len());
        assert_eq!(rows, SESSIONS);
        self.stream("6 agents, 330 rows", true, None).await;
        self.stream("6 agents, 330 rows, sidebar scrolls", true, Some(150.))
            .await;

        self.find().await;
        self.changes().await;
    }

    async fn find(&mut self) {
        let long = self.key(0);
        self.act("switch to long", move |app, w, cx| app.select(&long, w, cx))
            .await;
        let timeline = self.app.read_with(self.cx, |app, _| {
            app.session()
                .unwrap()
                .views
                .as_ref()
                .unwrap()
                .timeline
                .clone()
        });
        for _ in 0..4 {
            self.press("find: open", "cmd-f").await;
            for key in ["a", "n", "c", "h", "o", "r"] {
                let start = Instant::now();
                let key = Keystroke::parse(key).unwrap();
                let _ = self.cx.update(|w, cx| w.dispatch_keystroke(key, cx));
                let handle = ms(start.elapsed());
                let begun = Instant::now();
                let _ = self.cx.update(|w, cx| w.draw(cx).clear(cx));
                let draw = ms(begun.elapsed());
                let (mut after, mut previous) = (0_f64, self.frame().await);
                while timeline.read_with(self.cx, |t, _| t.searching()) {
                    let now = self.frame().await;
                    after = after.max(ms(now - previous));
                    previous = now;
                }
                let results = self.report.results.entry("find: results").or_default();
                results.push(ms(start.elapsed()));
                for _ in 0..6 {
                    let now = self.frame().await;
                    after = after.max(ms(now - previous));
                    previous = now;
                }
                let action = Action {
                    handle,
                    draw,
                    after,
                };
                let actions = self.report.actions.entry("find: type").or_default();
                actions.push(action);
                self.pause(30).await;
            }
            assert!(timeline.read_with(self.cx, |t, _| t.found_any()));
            for _ in 0..4 {
                self.press("find: next match", "enter").await;
            }
            self.press("find: close", "escape").await;
        }
    }

    fn change_in_view(&mut self) -> Option<usize> {
        self.app.read_with(self.cx, |app, _| app.change_in_view())
    }

    async fn changes(&mut self) {
        for _ in 0..3 {
            self.act("changes: open", |app, w, cx| app.open_environment(w, cx))
                .await;
            let value = demo::changes("changes-large", &json!({"path":"/work/project-00"}));
            let done = self.request("workspace_review");
            let reply = std::iter::once(Reply::Result(done, Ok(value)));
            let (app, start) = (self.app.clone(), Instant::now());
            let _ = self
                .cx
                .update(|w, cx| app.update(cx, |app, cx| app.receive(reply, w, cx)));
            while self
                .app
                .read_with(self.cx, |app, _| app.reviewing_changes())
            {
                self.frame().await;
            }
            // The frame that shows them ends before the next one begins.
            self.frame().await;
            let results = self.report.results.entry("changes: list").or_default();
            results.push(ms(start.elapsed()));
            self.stretch("changes: settle", 0.5, |_, _, _, _| {}).await;
            self.stretch("changes: scroll", 2., |_, dt, w, cx| {
                scroll(1080., -5. * dt as f32, w, cx)
            })
            .await;
            assert!(self.change_in_view() > Some(3));
            // These files were left out of the list, and load as they show.
            self.press("changes: go to the end", "end").await;
            self.stretch("changes: scroll and load", 2., |_, dt, w, cx| {
                scroll(1080., 5. * dt as f32, w, cx)
            })
            .await;
            assert!(self.change_in_view() > Some(60));
            self.act("changes: close", |app, w, cx| app.close_environment(w, cx))
                .await;
        }
    }
}

/// Turn the wheel over a list, in pixels.
fn scroll(x: f32, by: f32, w: &mut Window, cx: &mut Context<Kernel>) {
    let event = PlatformInput::Scroll(ScrollEvent {
        position: point(px(x), px(500.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(by))),
        ..Default::default()
    });
    // The window delivers this to views, and this one is in use.
    w.defer(cx, move |w, cx| {
        w.dispatch_event(event, cx);
    });
}

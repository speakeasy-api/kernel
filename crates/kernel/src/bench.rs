//! Scripted renderer benchmark. Samples frame
//! callbacks, not scan-out. Bench mode never starts an agent.
use super::*;
use serde::{Deserialize, Serialize};

mod waits;

#[derive(Deserialize)]
struct Message {
    prompt: String,
    reply: String,
}
#[derive(Serialize, Default)]
struct Samples {
    replay_ms: f64,
    scroll: Vec<f64>,
    stream: Vec<f64>,
    typing: Vec<f64>,
    idle: Vec<f64>,
    input: Vec<f64>,
}
struct Run {
    app: Entity<Kernel>,
    reply: String,
    samples: Samples,
    phase: usize,
    start: Instant,
    prev: Instant,
    typed: Option<Instant>,
    chunks: usize,
    total: usize,
}
pub fn requested() -> bool {
    std::env::args().any(|arg| matches!(arg.as_str(), "--bench" | "--replay"))
}
/// Whether this run times the interface, in a window that nobody uses.
pub fn measuring() -> bool {
    std::env::args().any(|arg| arg == "--bench")
}
fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.
}
pub fn start(app: Entity<Kernel>, window: &mut Window, cx: &mut App) {
    if std::env::args().any(|arg| arg == "--waits") {
        return waits::start(app, window, cx);
    }
    let long = std::env::args().any(|arg| arg == "--replay");
    // With both flags, the benchmark runs in the long conversation.
    let replay = long && !measuring();
    let start = Instant::now();
    let sample: Message = serde_json::from_str(include_str!("../bench/turn.json")).unwrap();
    let count = if long || cfg!(target_os = "ios") {
        10_000
    } else {
        1_000
    };
    let reply = app.update(cx, |app, cx| {
        app.benchmarking = true;
        app.sidebar = false;
        let key = app.catalog.create(String::new(), json!({}));
        app.mount(&key, window, cx);
        let session = app.sessions.get_mut(&key).unwrap();
        session.alias = "benchmark".into();
        session.wire = json!({
            "sessionId":"bench", "connectionId":"benchmark", "info":{"name":"kit"},
            "capabilities":{"session":{"prompt":{"image":{},"audio":{}}}}
        });
        session.state.connected(&session.wire);
        for i in 1..=count {
            let mut turn = transcript::Turn::default();
            turn.prompt = format!("{i}. {}", sample.prompt);
            turn.reply = sample.reply.clone();
            session.state.turns.push(turn);
        }
        if replay {
            app.catalog.get_mut(&key).unwrap().title = "Timeline replay".into();
            app.sync(window, cx);
            return None;
        }
        let reply = std::mem::take(&mut session.state.turns.last_mut().unwrap().reply);
        app.sync(window, cx);
        Some(reply)
    });
    let Some(reply) = reply else { return };

    window.on_next_frame(move |w, _| {
        let samples = Samples {
            replay_ms: ms(start.elapsed()),
            ..Default::default()
        };
        Run {
            app,
            reply,
            samples,
            phase: 0,
            start: Instant::now(),
            prev: start,
            typed: None,
            chunks: 0,
            total: if std::env::args().any(|a| a == "--soak") {
                1500
            } else {
                100
            },
        }
        .schedule(w);
    });
}
impl Run {
    fn schedule(self, w: &Window) {
        w.on_next_frame(move |w, cx| self.frame(w, cx));
    }
    fn frame(mut self, w: &mut Window, cx: &mut App) {
        let now = Instant::now();
        let dt = ms(now - self.prev);
        let elapsed = ms(now - self.start);
        self.prev = now;
        if let Some(typed) = self.typed.take() {
            self.samples.input.push(ms(now - typed));
        }
        match self.phase {
            0 => {}
            1 => {
                self.samples.scroll.push(dt);
                self.app.update(cx, |app, cx| {
                    // Bottom-aligned lists track the end, not the first visible pixel.
                    let list = app
                        .session()
                        .unwrap()
                        .views
                        .as_ref()
                        .unwrap()
                        .timeline
                        .read(cx)
                        .list
                        .clone();
                    let inset = if list.logical_scroll_top().item_ix == list.item_count() {
                        list.viewport_bounds().size.height
                    } else {
                        px(0.)
                    };
                    list.scroll_by(px(-1.8 * dt as f32) - inset);
                    cx.notify();
                });
            }
            2 => {
                self.samples.stream.push(dt);
                while self.chunks < self.total && elapsed >= 40. * (self.chunks + 1) as f64 {
                    if self.chunks > 0 && self.chunks % 100 == 0 {
                        self.app.update(cx, |a, _| {
                            let turns = &mut a.sessions.values_mut().next().unwrap().state.turns;
                            let mut turn = transcript::Turn::default();
                            turn.prompt = turns.last().unwrap().prompt.clone();
                            turns.push(turn);
                        });
                    }
                    self.chunks += 1;
                    let len = self.reply.chars().count() * ((self.chunks - 1) % 100 + 1) / 100;
                    let end = self
                        .reply
                        .char_indices()
                        .nth(len)
                        .map_or(self.reply.len(), |(i, _)| i);
                    self.app.update(cx, |app, cx| {
                        let state = &mut app.sessions.values_mut().next().unwrap().state;
                        state.revision += 1;
                        let last = state.turns.last_mut().unwrap();
                        last.reply = self.reply[..end].to_string();
                        last.revision = state.revision;
                        app.sync(w, cx);
                        cx.notify()
                    });
                }
            }
            3 => self.samples.typing.push(dt),
            _ => self.samples.idle.push(dt),
        }
        if elapsed >= [1000., 3000., self.total as f64 * 40., 2000., 3000.][self.phase] {
            self.phase += 1;
            self.start = now;
            match self.phase {
                1 => {
                    // A one-pixel adjustment inside unvisited history must not
                    // jump to the measured tail, even after a distant seek.
                    let list = &self
                        .app
                        .read(cx)
                        .session()
                        .unwrap()
                        .views
                        .as_ref()
                        .unwrap()
                        .timeline
                        .read(cx)
                        .list;
                    let middle = list.item_count() / 2;
                    list.scroll_to(ListOffset {
                        item_ix: middle,
                        offset_in_item: px(4.),
                    });
                    list.scroll_by(px(1.));
                    let position = list.logical_scroll_top();
                    assert_eq!(position.item_ix, middle);
                    assert_eq!(position.offset_in_item, px(5.));
                    list.set_follow_mode(FollowMode::Tail);
                    println!("READY");
                }
                2 => self.app.update(cx, |a, cx| {
                    let list = &a
                        .session()
                        .unwrap()
                        .views
                        .as_ref()
                        .unwrap()
                        .timeline
                        .read(cx)
                        .list;
                    assert!(list.logical_scroll_top().item_ix + 1 < list.item_count());
                    list.set_follow_mode(FollowMode::Tail);
                    cx.notify();
                }),
                3 => self.app.update(cx, |a, cx| a.focus(w, cx)),
                4 => {
                    w.spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_secs(3)).await;
                        cx.update(|w, cx| self.frame(w, cx)).unwrap();
                    })
                    .detach();
                    return;
                }
                5 => {
                    assert_eq!(
                        self.app.read(cx).current().unwrap().draft.as_str(),
                        "abcdefghijklmnopqrst"
                    );
                    println!("BENCH {}", serde_json::to_string(&self.samples).unwrap());
                    cx.quit();
                    return;
                }
                _ => {}
            }
        }
        if self.phase == 3
            && self.samples.input.len() < 20
            && ms(now - self.start) >= self.samples.input.len() as f64 * 100.
        {
            let i = self.samples.input.len();
            let key = &"abcdefghijklmnopqrst"[i..i + 1];
            self.typed = Some(Instant::now());
            w.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
        }
        self.schedule(w);
    }
}

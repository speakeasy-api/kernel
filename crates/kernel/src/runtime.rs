//! The window owns subscriptions, not agent processes. The service routes local
//! connections to the session host and remote connections through mesh.
use super::*;
use std::sync::Arc;
use tokio::sync::mpsc;

pub(super) type Response = Result<Value, String>;
pub(super) type Callback =
    Box<dyn FnOnce(&mut Kernel, Response, &mut Window, &mut Context<Kernel>) + Send>;

type Task = Box<dyn FnOnce() -> Result<(), String> + Send>;

pub(super) enum Message {
    Event(String, Value),
    Result(Callback, Response),
    Error(String),
}

pub(super) enum Job {
    Call(String, String, Value, Callback),
    Save(Catalog),
    Write(Task, Callback),
    Shutdown,
}

pub(super) struct Runtime {
    tx: mpsc::UnboundedSender<Job>,
    output: Option<async_channel::WeakSender<Message>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Runtime {
    pub fn start() -> (Self, async_channel::Receiver<Message>) {
        let (tx, mut jobs) = mpsc::unbounded_channel();
        let (out, rx) = async_channel::bounded(QUEUE_CAPACITY);
        let output = Some(out.downgrade());
        if demo::active() {
            let worker = std::thread::spawn(move || demo::serve(jobs, out));
            let worker = Some(worker);
            return (Self { tx, worker, output }, rx);
        }
        let worker = std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().expect("Kernel worker runtime");
            runtime.block_on(async move {
                let events = out.clone();
                let service = Arc::new(kernel_core::Service::new(move |name, data| {
                    publish(&events, name, data);
                }));
                while let Some(job) = jobs.recv().await {
                    match job {
                        Job::Shutdown => break,
                        // Serialize saves on this worker so older snapshots cannot win.
                        Job::Save(catalog) => {
                            if let Err(e) = catalog.save() {
                                let _ = out.send(Message::Error(e)).await;
                            }
                        }
                        Job::Write(task, done) => {
                            let result = task().map(|_| Value::Null);
                            let _ = out.send(Message::Result(done, result)).await;
                        }
                        Job::Call(host, command, args, done) => {
                            let service = service.clone();
                            let out = out.clone();
                            tokio::spawn(async move {
                                let viewer = args["connectionId"]
                                    .as_str()
                                    .filter(|_| command == "acp_connect")
                                    .map(str::to_owned);
                                let mut result = if host.is_empty() && command == "web_image" {
                                    web_image::fetch(args).await
                                } else {
                                    service.call(&host, &command, args).await
                                };
                                let done = if let (Some(alias), Ok(wire)) = (viewer, &mut result) {
                                    tokio::task::block_in_place(|| {
                                        sessions::prepare_replay(
                                            alias,
                                            !host.is_empty(),
                                            wire,
                                            done,
                                        )
                                    })
                                } else {
                                    done
                                };
                                let _ = out.send(Message::Result(done, result)).await;
                            });
                        }
                    }
                }
                let _ = tokio::time::timeout(Duration::from_secs(5), service.shutdown()).await;
            });
            runtime.shutdown_timeout(Duration::from_secs(1));
        });
        (
            Self {
                tx,
                worker: Some(worker),
                output,
            },
            rx,
        )
    }
    /// Hands every request to a test or benchmark instead of a service.
    pub fn fake() -> (Self, mpsc::UnboundedReceiver<Job>) {
        let (tx, jobs) = mpsc::unbounded_channel();
        (
            Self {
                tx,
                worker: None,
                output: None,
            },
            jobs,
        )
    }
    pub fn call(&self, host: String, command: String, args: Value, done: Callback) {
        let _ = self.tx.send(Job::Call(host, command, args, done));
    }
    /// Runs on the worker before any job queued after it.
    pub fn write(&self, task: Task, done: Callback) {
        let _ = self.tx.send(Job::Write(task, done));
    }
    pub fn save(&self, catalog: &Catalog) {
        let _ = self.tx.send(Job::Save(catalog.clone()));
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        // The window stops draining before joining the worker. Release any
        // producers waiting on a full queue, including synchronous callbacks.
        if let Some(out) = self.output.as_ref().and_then(|weak| weak.upgrade()) {
            out.close();
        }
        let _ = self.tx.send(Job::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

const QUEUE_CAPACITY: usize = 128;
const SLICE: Duration = Duration::from_millis(5);
const EVENTS_PER_MESSAGE: usize = 32;

/// Check the deadline *between* updates, not while collecting an eager Vec.
pub(super) fn slice(
    first: Message,
    rx: &async_channel::Receiver<Message>,
    start: Instant,
) -> impl Iterator<Item = Message> + '_ {
    std::iter::once(first).chain(
        std::iter::from_fn(move || {
            if start.elapsed() >= SLICE {
                None
            } else {
                rx.try_recv().ok()
            }
        })
        .take(31),
    )
}

// Service callbacks are synchronous, always on backend threads. Backpressure
// belongs here, never on the window thread or in a spawned task per event.
fn publish(out: &async_channel::Sender<Message>, name: String, data: Value) {
    let send = |message| out.send_blocking(message).is_ok();
    if (name == "acp-events" || name.starts_with("mesh-events-"))
        && let Value::Array(events) = data
    {
        let mut batch = Vec::new();
        for event in events {
            if let Some(last) = batch.last_mut()
                && merge_text(last, &event)
            {
                continue;
            }
            if batch.len() == EVENTS_PER_MESSAGE
                && !send(Message::Event(
                    name.clone(),
                    Value::Array(std::mem::take(&mut batch)),
                ))
            {
                return;
            }
            batch.push(event);
        }
        if !batch.is_empty() {
            send(Message::Event(name, Value::Array(batch)));
        }
    } else {
        send(Message::Event(name, data));
    }
}

/// Only concatenate adjacent plain text deltas. Compare the entire envelope
/// except the text, including connection, child, message ID and extensions.
fn merge_text(last: &mut Value, next: &Value) -> bool {
    let update = &next["data"]["update"];
    if next["kind"] != "update"
        || update["sessionUpdate"] != "agent_message_chunk"
        || update["content"]["type"] != "text"
    {
        return false;
    }
    let Some(text) = update["content"]["text"].as_str() else {
        return false;
    };
    let Some(Value::String(previous)) = last.pointer("/data/update/content/text") else {
        return false;
    };
    if previous.len() + text.len() > 64 * 1024 {
        return false;
    }
    let mut envelope = next.clone();
    envelope["data"]["update"]["content"]["text"] = Value::Null;
    let mut previous = last["data"]["update"]["content"]["text"].take();
    let matches = *last == envelope;
    if matches && let Value::String(s) = &mut previous {
        s.push_str(text);
    }
    last["data"]["update"]["content"]["text"] = previous;
    matches
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn a_busy_queue_yields_and_an_expired_slice_still_makes_progress() {
        let (out, rx) = async_channel::bounded(QUEUE_CAPACITY);
        for i in 0..QUEUE_CAPACITY {
            out.try_send(Message::Error(i.to_string())).unwrap();
        }
        let first = rx.try_recv().unwrap();
        assert_eq!(slice(first, &rx, Instant::now() - SLICE).count(), 1);
        let first = rx.try_recv().unwrap();
        let count = slice(first, &rx, Instant::now()).count();
        assert!((1..=32).contains(&count));
        assert_eq!(rx.len(), QUEUE_CAPACITY - count - 1);
    }

    #[test]
    fn a_full_queue_preserves_order_and_only_merges_matching_text() {
        let (out, rx) = async_channel::bounded(1);
        let chunk = |alias: &str, text: &str| {
            json!({"connectionId":alias,"kind":"update",
            "data":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk",
            "messageId":"m","content":{"type":"text","text":text}}}})
        };
        let request = json!({"connectionId":"a","kind":"permission","data":{"requestId":1}});
        let mut events = vec![
            chunk("a", "one"),
            chunk("a", " two"),
            chunk("b", "three"),
            request.clone(),
            chunk("b", "four"),
        ];
        events.extend((0..100).map(|id| json!({"kind":"exit", "connectionId":id})));
        let mut expected = vec![chunk("a", "one two")];
        expected.extend_from_slice(&events[2..]);
        let worker =
            std::thread::spawn(move || publish(&out, "acp-events".into(), Value::Array(events)));
        let mut received = Vec::new();
        while let Ok(message) = rx.recv_blocking() {
            let Message::Event(name, Value::Array(batch)) = message else {
                panic!()
            };
            assert_eq!(name, "acp-events");
            assert!(batch.len() <= EVENTS_PER_MESSAGE);
            received.extend(batch);
        }
        worker.join().unwrap();
        assert_eq!(received, expected);
    }

    #[test]
    fn shutdown_releases_a_blocked_producer() {
        let (out, rx) = async_channel::bounded(1);
        out.try_send(Message::Error(String::new())).unwrap();
        let output = Some(out.downgrade());
        let (tx, _jobs) = mpsc::unbounded_channel();
        let worker = Some(std::thread::spawn(move || {
            publish(&out, "mesh-request".into(), Value::Null)
        }));
        drop(Runtime { tx, output, worker });
        assert!(rx.is_closed());
    }
}

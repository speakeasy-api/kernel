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
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Runtime {
    pub fn start() -> (Self, async_channel::Receiver<Message>) {
        let (tx, mut jobs) = mpsc::unbounded_channel();
        let (out, rx) = async_channel::unbounded();
        if demo::active() {
            let worker = std::thread::spawn(move || demo::serve(jobs, out));
            let worker = Some(worker);
            return (Self { tx, worker }, rx);
        }
        let worker = std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().expect("Kernel worker runtime");
            runtime.block_on(async move {
                let events = out.clone();
                let service = Arc::new(kernel_core::Service::new(move |name, data| {
                    let _ = events.try_send(Message::Event(name, data));
                }));
                while let Some(job) = jobs.recv().await {
                    match job {
                        Job::Shutdown => break,
                        // Serialize saves on this worker so older snapshots cannot win.
                        Job::Save(catalog) => {
                            if let Err(e) = catalog.save() {
                                let _ = out.try_send(Message::Error(e));
                            }
                        }
                        Job::Write(task, done) => {
                            let result = task().map(|_| Value::Null);
                            let _ = out.try_send(Message::Result(done, result));
                        }
                        Job::Call(host, command, args, done) => {
                            let service = service.clone();
                            let out = out.clone();
                            tokio::spawn(async move {
                                let result = service.call(&host, &command, args).await;
                                let _ = out.try_send(Message::Result(done, result));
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
            },
            rx,
        )
    }
    /// Hands every request to the test instead of a service.
    #[cfg(test)]
    pub fn fake() -> (Self, mpsc::UnboundedReceiver<Job>) {
        let (tx, jobs) = mpsc::unbounded_channel();
        (Self { tx, worker: None }, jobs)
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
        let _ = self.tx.send(Job::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

//! Membership outlives individual listeners, TCP links and interface changes.
use super::*;
use std::time::Instant;
use tauri::Manager;

#[derive(Default)]
pub(super) struct Retry {
    attempts: u32,
    after: Option<Instant>,
}

impl Retry {
    pub(super) fn failed(&mut self) {
        let delay = 1u64 << self.attempts.min(5);
        self.attempts = self.attempts.saturating_add(1);
        let jitter = (Uuid::new_v4().as_u128() % 1000) as u64;
        self.after = Some(Instant::now() + Duration::from_millis(delay * 1000 + jitter));
    }
}

impl Graph {
    pub(super) fn due(&mut self, me: &str, now: Instant) -> Vec<String> {
        let mut due = Vec::new();
        for host in &self.seeds {
            if self.dialing.len() >= 8 {
                break;
            }
            if host != me
                && !self.links.contains_key(host)
                && !self
                    .retries
                    .get(host)
                    .and_then(|r| r.after)
                    .is_some_and(|at| now < at)
                && self.dialing.insert(host.clone())
            {
                due.push(host.clone());
            }
        }
        due
    }
}

pub(super) async fn interface() -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(tailnet::local_ip)
        .await
        .map_err(|e| e.to_string())
}

// Desktop recovery continues even when the webview is hidden or throttled.
pub(crate) fn supervise(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut tick = interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let client = app.state::<Client>();
            let Ok(local) = interface().await else {
                continue;
            };
            let mut runtime = client.runtime.lock().await;
            runtime.reconcile(&app, &client, local.as_deref()).await;
        }
    });
}

#[derive(Default)]
pub(super) struct Runtime {
    loaded: bool,
    interrupted: BTreeSet<String>,
    saved: Option<Membership>,
    pub(super) member: Option<Membership>,
    pub(super) node: Option<Arc<Node>>,
    local: Option<String>,
    pub(super) warning: Option<String>,
}

impl Runtime {
    pub(super) async fn restore(&mut self, app: &tauri::AppHandle) -> Result<(), String> {
        if !self.loaded {
            let stored = membership::load(&app.config().identifier).await?;
            self.saved = stored.clone();
            self.member = stored;
            self.loaded = true;
        }
        Ok(())
    }

    pub(super) fn disconnect(&mut self) {
        if let Some(node) = self.node.take() {
            node.stop.send_replace(true);
            let mut graph = node.graph.lock().unwrap();
            self.interrupted.extend(graph.seeds.iter().cloned());
            graph.pending.clear();
        }
    }

    pub(super) fn take_interruptions(&mut self) -> BTreeSet<String> {
        if let Some(node) = &self.node {
            self.interrupted
                .append(&mut node.graph.lock().unwrap().interrupted);
        }
        std::mem::take(&mut self.interrupted)
    }

    pub(super) fn forget(&mut self) {
        self.disconnect();
        *self = Self {
            loaded: true,
            ..Self::default()
        };
    }

    pub(super) fn remember(&mut self) {
        if let (Some(member), Some(node)) = (&mut self.member, &self.node) {
            member.peers.extend(
                node.graph
                    .lock()
                    .unwrap()
                    .seeds
                    .iter()
                    .filter(|id| self.local.as_ref() != Some(*id))
                    .cloned(),
            );
        }
    }

    pub(super) async fn reconcile(
        &mut self,
        app: &tauri::AppHandle,
        client: &Client,
        local: Option<&str>,
    ) {
        self.warning = None;
        if let Err(error) = self.restore(app).await {
            self.warning = Some(error);
            return;
        }
        self.remember();
        if self.local.as_deref() != local {
            self.disconnect();
            self.local = local.map(str::to_owned);
        }
        let Some(member) = self.member.as_mut() else {
            return;
        };
        if let Some(local) = local {
            member.peers.remove(local);
        }
        if self.saved.as_ref() != Some(member) {
            match membership::save(&app.config().identifier, member).await {
                Ok(()) => self.saved = Some(member.clone()),
                Err(e) => self.warning = Some(format!("Could not remember this mesh: {e}")),
            }
        }
        let Some(local) = local else { return };
        if let Err(error) = self.connect(app, client, local).await {
            self.warning = Some(error);
        }
    }

    async fn connect(
        &mut self,
        app: &tauri::AppHandle,
        _client: &Client,
        _local: &str,
    ) -> Result<(), String> {
        let member = self.member.as_ref().unwrap();
        if self.node.is_none() {
            let (tx, mut rx) = mpsc::channel(128);
            let node = Node::new(Uuid::new_v4().to_string(), member.key.clone(), tx)?;
            node.graph.lock().unwrap().seeds.clone_from(&member.peers);
            let app = app.clone();
            tokio::spawn(async move {
                while let Some((from, body)) = rx.recv().await {
                    if let Body::Events(batch) = body {
                        if address(&from).is_ok() {
                            let _ =
                                app.emit(&format!("mesh-events-{}", from.replace('.', "-")), batch);
                        }
                    }
                }
            });
            node.start();
            self.node = Some(node);
        }
        #[cfg(desktop)]
        if member.hosting {
            let node = self.node.as_ref().unwrap();
            if node.hosting.get().is_none() {
                daemon::start_local(node, _local.into(), _client.sessions(app)).await?;
            } else if !node.graph.lock().unwrap().links.contains_key(_local) {
                // The listener exited. A fresh node owns the replacement listener.
                self.disconnect();
            }
        }
        Ok(())
    }

    pub(super) fn status(&self, local: Option<String>) -> Status {
        let mut hosts = self
            .node
            .as_ref()
            .map(|n| n.graph.lock().unwrap().routes.clone())
            .unwrap_or_default();
        hosts.retain(|k, _| address(k).is_ok());
        #[cfg(desktop)]
        let hosted = self.node.as_ref().and_then(|node| node.hosting.get());
        let known = self
            .member
            .as_ref()
            .map(|m| m.peers.clone())
            .unwrap_or_default();
        let reconnecting = self.member.as_ref().is_some_and(|m| {
            local.is_none()
                || known.iter().any(|id| !hosts.contains_key(id))
                || (m.hosting && !local.as_ref().is_some_and(|ip| hosts.contains_key(ip)))
        });
        Status {
            mobile: cfg!(mobile),
            local,
            hosts,
            known,
            reconnecting,
            warning: self.warning.clone(),
            network: self
                .member
                .as_ref()
                .map(|m| format!("{:x}", Sha256::digest(m.key.as_bytes()))),
            joined: self.member.is_some(),
            #[cfg(desktop)]
            hosting: hosted.map(|(ip, _)| ip.clone()),
            #[cfg(desktop)]
            inviting: hosted.is_some_and(|(_, invites)| invites.active()),
            #[cfg(mobile)]
            hosting: None,
            #[cfg(mobile)]
            inviting: false,
        }
    }
}

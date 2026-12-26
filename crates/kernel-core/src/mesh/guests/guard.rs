//! The owner's side. Everything that isn't listed here is refused.
use super::*;
use crate::mesh::{daemon::Metadata, sessions::Sessions, workspaces::Store};
use serde_json::json;
use std::path::{Path, PathBuf};

const DENIED: &str = "The owner of this machine doesn’t allow this.";
const OFFER: Duration = Duration::from_secs(600);
/// Events that wait for a guest. One that falls behind has to reconnect,
/// instead of holding up everybody else.
const BACKLOG: usize = 4096;

/// Requests to the agent that belong to driving a session.
const METHODS: &[&str] = &[
    "session/prompt",
    "session/inject",
    "session/replace_inject",
    "session/revoke_inject",
    "session/set_config_option",
    "kernel/steer",
    "kernel/withdraw_steer",
    "kit/subagent/steer",
    "kit/compose/detach",
    "kit/background/cancel",
    "kit/files/search",
];

/// What a guest's connection needs from the machine it is on.
#[derive(Clone)]
pub(in crate::mesh) struct Desk {
    pub node: Arc<Node>,
    pub sessions: Arc<Sessions>,
    pub store: Result<Arc<Store>, String>,
    pub metadata: Arc<Mutex<Metadata>>,
    pub hostname: Arc<Mutex<Option<String>>>,
}

struct Viewer {
    client: String,
    session: String,
}

struct Caller {
    id: Uuid,
    login: String,
    tx: mpsc::Sender<Frame>,
    /// By the connection name that the guest chose.
    viewers: Mutex<HashMap<String, Viewer>>,
}

impl Guests {
    /// Replaces an earlier invitation. Without terms, it only ends that one.
    pub fn offer(&self, ip: &str, terms: Option<Terms>) -> Result<Option<String>, String> {
        let mut offer = self.offer.lock().unwrap();
        *offer = None;
        let Some(terms) = terms else { return Ok(None) };
        if terms.machines.is_empty() || terms.projects.is_empty() {
            return Err("Choose at least one machine and one project.".into());
        }
        let token = pair::random_key();
        *offer = Some(Offer {
            token: token.clone(),
            expires: std::time::Instant::now() + OFFER,
            machines: terms.machines,
            projects: terms.projects,
        });
        Ok(Some(format!("{PREFIX}{ip}:{token}")))
    }

    pub fn offering(&self) -> bool {
        let offer = self.offer.lock().unwrap();
        offer
            .as_ref()
            .is_some_and(|o| std::time::Instant::now() < o.expires)
    }

    /// The sessions that guests have open, for the check on lost viewers.
    pub fn clients(&self) -> Vec<String> {
        self.viewers.lock().unwrap().keys().cloned().collect()
    }

    pub fn deliver(&self, client: &str, events: Vec<Value>) {
        let mut viewers = self.viewers.lock().unwrap();
        let Some((_, tx)) = viewers.get(client) else {
            return;
        };
        let frame = frame(Body::Events(Value::Array(events)));
        if tx.try_send(frame).is_err() {
            viewers.remove(client);
        }
    }

    /// `caller` asks Tailscale whose device this is, once it proved to have the
    /// invitation.
    pub async fn redeem(
        &self,
        io: &mut (impl AsyncRead + AsyncWrite + Unpin),
        owner: impl std::future::Future<Output = Option<String>>,
        caller: impl std::future::Future<Output = Option<String>>,
    ) -> Result<(), String> {
        let live = |o: &Offer| std::time::Instant::now() < o.expires;
        let token = (self.offer.lock().unwrap().as_ref())
            .filter(|o| live(o))
            .map(|o| o.token.clone())
            .ok_or("No invitation")?;
        wire::authenticate(io, token.as_bytes(), false)
            .await
            .map_err(|e| e.to_string())?;
        let login = caller.await.ok_or("Tailscale doesn’t know this device")?;
        let owner = owner.await.unwrap_or_else(|| "Your colleague".into());
        let offer = (self.offer.lock().unwrap())
            .take_if(|o| o.token == token && live(o))
            .ok_or("No invitation")?;
        let (id, key) = (Uuid::new_v4(), pair::random_key());
        let link = Shared {
            key: key.clone(),
            owner,
            hosts: offer.machines.keys().cloned().collect(),
        };
        pair::seal(io, &token, &Welcome { id, link })
            .await
            .map_err(|e| e.to_string())?;
        let grant = Grant {
            key,
            login,
            machines: offer.machines,
            projects: offer.projects,
        };
        self.edit(|book| put(&mut book.grants, id, Some(grant)));
        Ok(())
    }
}

fn frame(body: Body) -> Frame {
    Frame::Data {
        from: String::new(),
        to: String::new(),
        hops: 0,
        body,
    }
}

/// Only what the guest's app needs to show the session and open it again.
/// Launch arguments can hold credentials.
fn public(row: &Value) -> Value {
    let mut out = json!({"args":[]});
    for field in [
        "sessionId",
        "title",
        "savedAt",
        "branch",
        "features",
        "cwd",
        "executable",
        "harnessId",
        "workspaceId",
        "workspaceName",
        "environmentId",
    ] {
        if let Some(value) = row.get(field) {
            out[field] = value.clone();
        }
    }
    out
}

fn archived(row: &Value, archives: &BTreeMap<String, Option<String>>) -> bool {
    let root = row["branch"]["root"].as_str().or(row["sessionId"].as_str());
    let key = json!([row["cwd"], row["executable"], root]).to_string();
    archives.get(&key).is_some_and(Option::is_some)
}

impl Desk {
    /// The sessions of shared projects on this machine.
    async fn visible(&self, grant: &Grant) -> Result<Vec<Value>, String> {
        let rows: Vec<Value> = {
            let metadata = self.metadata.lock().unwrap();
            (metadata.catalog.values())
                .filter(|row| row["sessionId"].is_string() && row["draft"] != true)
                .filter(|row| !archived(row, &metadata.archives))
                .cloned()
                .collect()
        };
        let store = self.store.clone()?;
        let projects = grant.projects.clone();
        tokio::task::spawn_blocking(move || {
            let mut rows = Value::Array(rows);
            // The projects of sessions are worked out here. A stored one
            // came from some device and could be out of date.
            store.identify(&mut rows);
            let Value::Array(mut rows) = rows else {
                return vec![];
            };
            rows.retain(|row| {
                let id = row["workspaceId"].as_str().and_then(|id| id.parse().ok());
                row["cwd"].is_string() && id.is_some_and(|id: Uuid| projects.contains_key(&id))
            });
            rows
        })
        .await
        .map_err(|e| e.to_string())
    }

    fn access(&self, id: &Uuid) -> Option<(Grant, Access)> {
        let grant = self.node.guests.grant(id)?;
        let access = *grant.machines.get(&self.node.id)?;
        Some((grant, access))
    }

    pub async fn serve(
        self,
        mut io: impl AsyncRead + AsyncWrite + Unpin,
        caller: impl std::future::Future<Output = Option<String>>,
    ) -> Result<(), String> {
        let failed = |e: io::Error| e.to_string();
        let guests = self.node.guests.clone();
        let mut changed = guests.version.subscribe();
        let (id, grant, access) = timeout(CONNECT * 2, async {
            let mut id = [0; 16];
            io.read_exact(&mut id).await.map_err(failed)?;
            let id = Uuid::from_bytes(id);
            let Some((grant, access)) = self.access(&id) else {
                let gone = (guests.book.lock().unwrap().grants.get(&id))
                    .is_some_and(|r| r.value.is_none());
                let answer = if gone { GONE } else { UNKNOWN };
                io.write_u8(answer).await.map_err(failed)?;
                return Err("No grant".to_string());
            };
            io.write_u8(KNOWN).await.map_err(failed)?;
            wire::authenticate(&mut io, grant.key.as_bytes(), false)
                .await
                .map_err(failed)?;
            // The key alone is not enough, should it ever get out.
            if caller.await.as_ref() != Some(&grant.login) {
                return Err("Wrong Tailscale user".into());
            }
            let hello = Hello {
                access,
                hosts: grant.machines.keys().cloned().collect(),
            };
            wire::write(&mut io, &frame(Body::Events(json!(hello))))
                .await
                .map_err(failed)?;
            Ok((id, grant, access))
        })
        .await
        .map_err(|_| "Timed out")??;
        let (tx, mut rx) = mpsc::channel(BACKLOG);
        let caller = Arc::new(Caller {
            id,
            login: grant.login.clone(),
            tx,
            viewers: Mutex::default(),
        });
        let (mut r, mut w) = tokio::io::split(io);
        let reader = async {
            loop {
                let frame = timeout(Duration::from_secs(35), wire::read(&mut r)).await??;
                let Frame::Data {
                    body: Body::Call { id, command, args },
                    ..
                } = frame
                else {
                    continue;
                };
                let (desk, caller) = (self.clone(), caller.clone());
                // A prompt can wait for an approval on this same stream.
                tokio::spawn(async move {
                    let result = desk.call(&caller, &command, args).await;
                    let _ = caller.tx.send(frame_reply(id, result)).await;
                });
            }
            #[allow(unreachable_code)]
            Ok::<_, io::Error>(())
        };
        let writer = async {
            let mut tick = interval(Duration::from_secs(10));
            loop {
                let frame = tokio::select! {
                    Some(frame) = rx.recv() => frame,
                    _ = tick.tick() => Frame::Routes(Routes::new()),
                };
                timeout(Duration::from_secs(30), wire::write(&mut w, &frame)).await??;
            }
            #[allow(unreachable_code)]
            Ok::<_, io::Error>(())
        };
        // Any change starts over, so nothing that was open stays open.
        let revoked = async {
            loop {
                if self.access(&id) != Some((grant.clone(), access)) {
                    break;
                }
                if changed.changed().await.is_err() {
                    break;
                }
            }
        };
        // Dropped by `deliver` because it fell behind.
        let stalled = async {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let mine = caller.viewers.lock().unwrap();
                let open = guests.viewers.lock().unwrap();
                if mine.values().any(|v| !open.contains_key(&v.client)) {
                    break;
                }
            }
        };
        let mut stop = self.node.stop.subscribe();
        tokio::select! {
            _ = stop.changed() => (), _ = reader => (), _ = writer => (),
            _ = revoked => (), _ = stalled => (),
        }
        // The agents go on. Their usual checks end them once they are idle.
        let mine = caller.viewers.lock().unwrap();
        let mut open = guests.viewers.lock().unwrap();
        for viewer in mine.values() {
            open.remove(&viewer.client);
        }
        Ok(())
    }

    async fn call(&self, caller: &Arc<Caller>, command: &str, args: Value) -> Response {
        // Read again for each request, because it can have changed.
        let (grant, access) = self.access(&caller.id).ok_or(DENIED)?;
        let write = access == Access::Write;
        match command {
            "mesh_info" => {
                let shown = self.visible(&grant).await?;
                let mut states = self.sessions.status().await?;
                if let Some(states) = states.as_object_mut() {
                    states.retain(|id, _| shown.iter().any(|row| row["sessionId"] == **id));
                }
                let name = {
                    let metadata = self.metadata.lock().unwrap();
                    metadata.name(&self.hostname, &self.node.id)
                };
                Ok(json!({"name":name, "states":states}))
            }
            "mesh_catalog" => {
                let rows = self.visible(&grant).await?;
                let rows: Vec<_> = rows.iter().map(public).collect();
                Ok(json!({"sessions":rows, "archives":{}}))
            }
            "discover_harnesses" => Ok(json!({})),
            "acp_connect" => self.connect(caller, &grant, args).await,
            "acp_read_text" | "acp_read_media" if write => {
                let path = self.inside(&grant, &args).await?;
                let client = format!("{CLIENT}{}:{}", Uuid::new_v4(), caller.login);
                let args = json!({"path":path});
                self.sessions.dispatch(client, command, args).await
            }
            "workspace_review" if write => {
                let path = self.inside(&grant, &args).await?;
                let mut args = args;
                args["path"] = json!(path);
                self.store.clone()?.command(command, args).await
            }
            "workspace_review_cancel" if write => self.store.clone()?.command(command, args).await,
            _ => self.session(caller, command, args, write).await,
        }
    }

    /// The path, if it is in the folder of a session that the guest can see.
    async fn inside(&self, grant: &Grant, args: &Value) -> Result<PathBuf, String> {
        let path = Path::new(args["path"].as_str().ok_or(DENIED)?).to_owned();
        let rows = self.visible(grant).await?;
        tokio::task::spawn_blocking(move || {
            // Links are followed first, so none leads out of the folder.
            let path = path.canonicalize().map_err(|_| DENIED)?;
            let within = rows
                .iter()
                .filter_map(|row| row["cwd"].as_str())
                .any(|cwd| (Path::new(cwd).canonicalize()).is_ok_and(|cwd| path.starts_with(cwd)));
            if within {
                Ok(path)
            } else {
                Err(DENIED.into())
            }
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// Open an existing session. How it is started comes from this machine's
    /// own records, never from the guest.
    async fn connect(&self, caller: &Arc<Caller>, grant: &Grant, args: Value) -> Response {
        let alias = args["connectionId"].as_str().ok_or(DENIED)?.to_owned();
        if args["attach"] != "resume" {
            return Err(DENIED.into());
        }
        let rows = self.visible(grant).await?;
        let row = rows
            .iter()
            .find(|row| {
                row["sessionId"] == args["sessionId"]
                    && row["cwd"] == args["cwd"]
                    && row["executable"] == args["executable"]
            })
            .ok_or("This session is no longer shared with you.")?;
        let dirs = row["additionalDirectories"].as_array().cloned();
        let launch = json!({
            "connectionId":alias, "sessionId":row["sessionId"], "attach":"resume",
            "executable":row["executable"], "args":row["args"], "cwd":row["cwd"],
            "additionalDirectories":dirs.unwrap_or_default(),
            "reattachOnly":args["reattachOnly"] == true,
        });
        // One name for each opened session. Closing it here then never ends
        // the agent, not even for the last viewer.
        let client = format!("{CLIENT}{}:{}", Uuid::new_v4(), caller.login);
        {
            let mut mine = caller.viewers.lock().unwrap();
            if mine.contains_key(&alias) {
                return Err("Already open".into());
            }
            let mut open = self.node.guests.viewers.lock().unwrap();
            open.insert(client.clone(), (caller.id, caller.tx.clone()));
            let session = row["sessionId"].as_str().unwrap_or_default().to_owned();
            let viewer = Viewer {
                client: client.clone(),
                session,
            };
            mine.insert(alias.clone(), viewer);
        }
        let result = (self.sessions)
            .dispatch(client.clone(), "acp_connect", launch)
            .await;
        // The grant can have ended while the agent started.
        let still = self
            .access(&caller.id)
            .is_some_and(|(now, _)| now == *grant);
        if result.is_err() || !still {
            caller.viewers.lock().unwrap().remove(&alias);
            self.node.guests.viewers.lock().unwrap().remove(&client);
        }
        if !still {
            return Err(REMOVED.into());
        }
        result
    }

    async fn session(
        &self,
        caller: &Arc<Caller>,
        command: &str,
        args: Value,
        write: bool,
    ) -> Response {
        let alias = args["connectionId"].as_str().ok_or(DENIED)?.to_owned();
        let (client, session) = {
            let mine = caller.viewers.lock().unwrap();
            let viewer = mine.get(&alias).ok_or("Session is not open")?;
            (viewer.client.clone(), viewer.session.clone())
        };
        let keep = |fields: &[&str]| {
            let mut kept = json!({"connectionId":alias});
            for field in fields {
                if let Some(value) = args.get(*field) {
                    kept[*field] = value.clone();
                }
            }
            kept
        };
        let args = match command {
            "acp_disconnect" if args["end"] != true => {
                caller.viewers.lock().unwrap().remove(&alias);
                self.node.guests.viewers.lock().unwrap().remove(&client);
                return Ok(Value::Null);
            }
            "acp_approvals" => keep(&[]),
            _ if !write => return Err("You can only read this session.".into()),
            "acp_request" | "acp_request_with_files"
                if args["method"]
                    .as_str()
                    .is_some_and(|m| METHODS.contains(&m)) =>
            {
                keep(&["method", "params"])
            }
            "acp_cancel" => {
                // The root session, unless a subagent is named.
                let mut args = keep(&["sessionId"]);
                if !args["sessionId"].is_string() {
                    args["sessionId"] = json!(session);
                }
                args
            }
            // Approving more than this session is up to the owner.
            "acp_permission" if args["forceScope"].is_null() || args["forceScope"] == "session" => {
                keep(&["requestId", "optionId", "forceScope", "forceMinutes"])
            }
            "acp_set_approval" if args["scope"] == "session" => {
                keep(&["scope", "enabled", "minutes"])
            }
            "acp_elicitation" => keep(&["requestId", "response"]),
            _ => return Err(DENIED.into()),
        };
        self.sessions.dispatch(client, command, args).await
    }
}

fn frame_reply(id: String, result: Response) -> Frame {
    frame(Body::Reply { id, result })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    const HOST: &str = "100.64.1.2";
    const SAM: &str = "sam@work.example";

    struct Office {
        desk: Desk,
        shared: Uuid,
        dir: tempfile::TempDir,
        events: mpsc::UnboundedReceiver<Vec<Value>>,
        row: Value,
    }

    /// One running session in a shared project, and another project.
    async fn office() -> Office {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["shared", "private"] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("file"), name).unwrap();
        }
        std::os::unix::fs::symlink(root.join("private/file"), root.join("shared/link")).unwrap();
        let (seen, events) = mpsc::unbounded_channel();
        let sessions = Sessions::start(move |batch| {
            let _ = seen.send(batch);
        });
        let mut launch = crate::mesh::tests::test_launch();
        launch["cwd"] = json!(root.join("shared"));
        let local = crate::mesh::sessions::LOCAL.to_string();
        sessions
            .dispatch(local, "acp_connect", launch.clone())
            .await
            .unwrap();
        // The agent reports its work just after it answers.
        timeout(Duration::from_secs(5), async {
            while !sessions.states().contains_key("same") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let (tx, _) = mpsc::channel(8);
        let node = Node::new(HOST.into(), "a".repeat(64), tx).unwrap();
        sessions.attach_host(node.clone());
        let store = Store::open(node.clone(), root.join("data"), root.join("copies")).unwrap();
        let mut row = launch.clone();
        row["sessionId"] = json!("same");
        row["title"] = json!("Shared work");
        let mut other = row.clone();
        other["sessionId"] = json!("secret");
        other["cwd"] = json!(root.join("private"));
        let mut old = row.clone();
        old["sessionId"] = json!("old");
        let archive = json!([old["cwd"], old["executable"], "old"]).to_string();
        let metadata = Metadata {
            catalog: BTreeMap::from([
                ("1".into(), row.clone()),
                ("2".into(), other),
                ("3".into(), old),
            ]),
            archives: BTreeMap::from([(archive, Some("old".into()))]),
            ..Metadata::default()
        };
        let mut named = json!([row]);
        store.identify(&mut named);
        let desk = Desk {
            node,
            sessions,
            store: Ok(store),
            metadata: Arc::new(Mutex::new(metadata)),
            hostname: Arc::new(Mutex::new(Some("Studio".into()))),
        };
        Office {
            desk,
            shared: named[0]["workspaceId"].as_str().unwrap().parse().unwrap(),
            dir,
            events,
            row,
        }
    }

    impl Office {
        fn terms(&self, access: Access) -> Terms {
            Terms {
                machines: BTreeMap::from([(HOST.into(), access)]),
                projects: BTreeMap::from([(self.shared, "shared".into())]),
            }
        }

        /// Invite and accept over a socket pair.
        async fn invite(&self, access: Access) -> Welcome {
            let guests = &self.desk.node.guests;
            let code = guests.offer(HOST, Some(self.terms(access))).unwrap();
            let code = code.unwrap();
            let (_, token) = parse(&code).unwrap();
            let (mut a, mut b) = tokio::io::duplex(4096);
            let owner = async { Some("ann@work.example".to_string()) };
            let caller = async { Some(SAM.to_string()) };
            let (host, guest) = tokio::join!(
                guests.redeem(&mut a, owner, caller),
                pair::open::<Welcome>(&mut b, token)
            );
            host.unwrap();
            assert!(!guests.offering(), "it works once");
            guest.unwrap()
        }

        /// Connect a device of the guest. Nothing if the owner ended it.
        async fn visit(&self, welcome: &Welcome, login: &str) -> Result<Option<Visit>, String> {
            let (mut a, mut b) = tokio::io::duplex(256 * 1024);
            let desk = self.desk.clone();
            let login = login.to_string();
            tokio::spawn(async move {
                assert_eq!(a.read_u8().await.unwrap(), LINK);
                let _ = desk.serve(a, async { Some(login) }).await;
            });
            let Some(hello) = greet(&mut b, welcome.id, &welcome.link.key).await? else {
                return Ok(None);
            };
            let (tx, events) = mpsc::channel(64);
            let id = Uuid::new_v4().to_string();
            let node = Node::new(id, "b".repeat(64), tx).unwrap();
            node.guests
                .edit(|b| put(&mut b.links, welcome.id, Some(welcome.link.clone())));
            let (n, link) = (node.clone(), welcome.id);
            let over = tokio::spawn(async move { follow(&n, link, HOST, hello, b).await });
            while node.guests.next(HOST).is_none() {
                tokio::task::yield_now().await;
            }
            Ok(Some(Visit { node, events, over }))
        }
    }

    struct Visit {
        node: Arc<Node>,
        events: mpsc::Receiver<(String, Body)>,
        over: tokio::task::JoinHandle<()>,
    }

    impl Visit {
        async fn call(&self, command: &str, args: Value) -> Response {
            let call = self.node.call(HOST.into(), command.into(), args);
            timeout(Duration::from_secs(5), call).await.unwrap()
        }

        async fn open(&self, row: &Value) -> Response {
            let mut args = row.clone();
            args["connectionId"] = json!("G");
            args["attach"] = json!("resume");
            self.call("acp_connect", args).await
        }
    }

    fn prompt(id: &str) -> Value {
        json!({"connectionId":"G", "method":"session/prompt",
            "params":{"sessionId":id, "prompt":[{"type":"text","text":"Hi"}]}})
    }

    #[tokio::test]
    async fn a_reader_sees_shared_sessions_and_changes_nothing() {
        let office = office().await;
        let welcome = office.invite(Access::Read).await;
        assert_eq!(welcome.link.owner, "ann@work.example");
        let mut sam = office.visit(&welcome, SAM).await.unwrap().unwrap();
        let info = sam.call("mesh_info", json!({"name":"Mine"})).await.unwrap();
        assert_eq!(info, json!({"name":"Studio", "states":{"same":"working"}}));
        let changes = json!({"changes":{"1":null}, "archiveChanges":{"x":"y"}});
        let list = sam.call("mesh_catalog", changes).await.unwrap();
        let rows = list["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["title"], "Shared work");
        assert_eq!(rows[0]["args"], json!([]), "launch arguments stay private");
        assert_eq!(office.desk.metadata.lock().unwrap().catalog.len(), 3);

        // Neither another session nor another program.
        for (field, value) in [
            ("sessionId", "secret"),
            ("sessionId", "old"),
            ("cwd", "/tmp"),
            ("executable", "/bin/echo"),
        ] {
            let mut row = rows[0].clone();
            row[field] = json!(value);
            assert!(sam.open(&row).await.is_err(), "{field}");
        }
        let mut fresh = rows[0].clone();
        fresh["attach"] = json!("new");
        fresh["connectionId"] = json!("N");
        assert!(sam.call("acp_connect", fresh).await.is_err());

        let wire = sam.open(&rows[0]).await.unwrap();
        assert_eq!(wire["sessionId"], "same");
        assert_eq!(wire["meshReplay"][0]["data"]["update"]["state"], "running");
        assert_eq!(office.desk.node.guests.clients().len(), 1);
        assert!(office.desk.node.guests.guests()[0].viewing);
        let file = office.dir.path().join("shared/file");
        for (command, args) in [
            ("acp_request", prompt("same")),
            ("acp_request_with_files", prompt("same")),
            ("acp_cancel", json!({"connectionId":"G","sessionId":"same"})),
            (
                "acp_permission",
                json!({"connectionId":"G","requestId":"1"}),
            ),
            ("acp_elicitation", json!({"connectionId":"G"})),
            (
                "acp_set_approval",
                json!({"connectionId":"G","scope":"session","enabled":true}),
            ),
            ("acp_disconnect", json!({"connectionId":"G","end":true})),
            ("acp_read_text", json!({"path":file})),
            ("acp_read_media", json!({"path":file})),
            ("workspace_review", json!({"path":file.parent()})),
        ] {
            assert!(sam.call(command, args).await.is_err(), "{command}");
        }
        assert!(sam.events.try_recv().is_err());
        // Leaving doesn't end the agent.
        sam.call("acp_disconnect", json!({"connectionId":"G"}))
            .await
            .unwrap();
        assert!(office.desk.node.guests.clients().is_empty());
        assert_eq!(office.desk.sessions.states()["same"], "working");
        office.desk.sessions.shutdown().await;
    }

    #[tokio::test]
    async fn a_writer_drives_the_session_but_not_the_machine() {
        let mut office = office().await;
        let welcome = office.invite(Access::Write).await;
        let mut sam = office.visit(&welcome, SAM).await.unwrap().unwrap();
        sam.open(&office.row).await.unwrap();
        sam.call("acp_request", prompt("same")).await.unwrap();
        // The owner sees whose message it is.
        let sender = timeout(Duration::from_secs(3), async {
            loop {
                let batch = office.events.recv().await.unwrap();
                if let Some(event) = batch.into_iter().find(|e| e["kind"] == "sender") {
                    return event;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            sender["data"],
            json!({"name":SAM, "you":false, "client":null})
        );
        let (from, body) = timeout(Duration::from_secs(3), sam.events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(from, HOST);
        let Body::Events(batch) = body else { panic!() };
        assert!(batch[0]["connectionId"] == "G" && batch[0]["data"]["you"] == true);

        let root = office.dir.path();
        let read = |name: &str| json!({"path":root.join(name)});
        assert_eq!(
            sam.call("acp_read_text", read("shared/file"))
                .await
                .unwrap(),
            "shared"
        );
        let global =
            json!({"connectionId":"G","requestId":"1","optionId":"one","forceScope":"global"});
        for (command, args) in [
            ("acp_read_text", read("private/file")),
            ("acp_read_text", read("shared/link")),
            ("acp_read_text", read("shared/../private/file")),
            ("workspace_review", read("private")),
            ("acp_permission", global),
            (
                "acp_set_approval",
                json!({"connectionId":"G","scope":"global","enabled":true}),
            ),
            (
                "acp_set_approval",
                json!({"connectionId":"G","scope":"harness","harnessKey":"x","enabled":true}),
            ),
            (
                "acp_request",
                json!({"connectionId":"G","method":"session/delete","params":{"sessionId":"same"}}),
            ),
            ("acp_request", prompt("secret")),
            ("acp_disconnect", json!({"connectionId":"G","end":true})),
            ("acp_delete_session", office.row.clone()),
            ("acp_list_sessions", office.row.clone()),
            ("kit_cli", json!({"executable":"/bin/echo","args":["x"]})),
            ("mesh_guests", json!({})),
            ("mesh_directories", json!({"path":""})),
            ("session_search", json!({"query":"x"})),
            ("workspace_prepare", json!({"id":Uuid::new_v4()})),
            (
                "workspace_start",
                json!({"path":root.join("shared"), "start":{}}),
            ),
            ("workspace_export_info", read("shared")),
        ] {
            assert!(sam.call(command, args).await.is_err(), "{command}");
        }
        office.desk.sessions.shutdown().await;
    }

    #[tokio::test]
    async fn access_ends_at_once_and_for_one_person_only() {
        let office = office().await;
        let guests = office.desk.node.guests.clone();
        let welcome = office.invite(Access::Write).await;
        // The key without the person.
        assert!(office.visit(&welcome, "eve@work.example").await.is_err());
        let wrong = Welcome {
            id: Uuid::new_v4(),
            link: welcome.link.clone(),
        };
        assert!(office.visit(&wrong, SAM).await.is_err());

        let sam = office.visit(&welcome, SAM).await.unwrap().unwrap();
        sam.open(&office.row).await.unwrap();
        guests
            .update(welcome.id, Some(office.terms(Access::Read)))
            .unwrap();
        timeout(Duration::from_secs(3), sam.over)
            .await
            .unwrap()
            .unwrap();
        assert!(guests.clients().is_empty());
        let sam = office.visit(&welcome, SAM).await.unwrap().unwrap();
        sam.open(&office.row).await.unwrap();
        assert!(sam.call("acp_request", prompt("same")).await.is_err());

        // Removed on another device of the owner.
        let phone = Guests::new(guests.book());
        phone.update(welcome.id, None).unwrap();
        guests.exchange(json!(phone.book())).unwrap();
        timeout(Duration::from_secs(3), sam.over)
            .await
            .unwrap()
            .unwrap();
        assert!(office.visit(&welcome, SAM).await.unwrap().is_none());
        assert_eq!(office.desk.sessions.states()["same"], "working");
        office.desk.sessions.shutdown().await;
    }

    #[tokio::test]
    async fn a_mesh_peer_cannot_go_through_a_guest() {
        let office = office().await;
        let welcome = office.invite(Access::Read).await;
        let sam = office.visit(&welcome, SAM).await.unwrap().unwrap();
        let body = Body::Call {
            id: "1".into(),
            command: "mesh_catalog".into(),
            args: json!({}),
        };
        let peer = Uuid::new_v4().to_string();
        assert!(sam.node.forward(peer, HOST.into(), 4, body).await.is_err());
        assert!(sam.call("mesh_catalog", json!({})).await.is_ok());
        office.desk.sessions.shutdown().await;
    }
}

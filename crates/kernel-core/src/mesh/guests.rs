//! Sharing with a colleague on the same tailnet. A guest is never a member of the
//! mesh: it has a key of its own, connects to each machine directly and can only do
//! what `guard` lists. Grants, and the links that guests hold, are the same on all
//! devices of their owner.
use super::*;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(super) const LINK: u8 = 3;
pub(super) const JOIN: u8 = 4;
const PREFIX: &str = "kernel:guest:v1:";
const REMOVED: &str = "The owner stopped sharing with you.";

// What a host answers before any proof.
#[cfg(desktop)]
const UNKNOWN: u8 = 0;
const KNOWN: u8 = 1;
const GONE: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Access {
    Read,
    Write,
}

/// What the owner lets one colleague do.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub(super) struct Grant {
    key: String,
    /// The Tailscale login that accepted the invitation. No other can use it.
    login: String,
    /// By the address of the machine. The others are out of reach.
    machines: BTreeMap<String, Access>,
    /// By project ID, which copies on other machines keep.
    projects: BTreeMap<Uuid, String>,
}

/// A colleague's mesh, as seen by the guest.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub(super) struct Shared {
    key: String,
    owner: String,
    hosts: BTreeSet<String>,
}

/// Without a value it was removed, which no older or newer edit undoes.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
struct Record<T> {
    rev: u64,
    value: Option<T>,
}

impl<T: Clone + PartialEq + Serialize> Record<T> {
    fn wins(&self, old: &Self) -> bool {
        if self.value.is_none() || old.value.is_none() {
            return self.value.is_none() && old.value.is_some();
        }
        if self.rev != old.rev {
            return self.rev > old.rev;
        }
        // Two devices edited at once. Any rule will do if all of them use it.
        serde_json::to_string(&self.value).ok() > serde_json::to_string(&old.value).ok()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Book {
    grants: BTreeMap<Uuid, Record<Grant>>,
    links: BTreeMap<Uuid, Record<Shared>>,
}

fn merge<T: Clone + PartialEq + Serialize>(
    ours: &mut BTreeMap<Uuid, Record<T>>,
    theirs: BTreeMap<Uuid, Record<T>>,
) {
    for (id, record) in theirs {
        if ours.get(&id).is_none_or(|old| record.wins(old)) {
            ours.insert(id, record);
        }
    }
}

fn put<T>(records: &mut BTreeMap<Uuid, Record<T>>, id: Uuid, value: Option<T>) {
    let rev = records.get(&id).map_or(0, |r| r.rev) + 1;
    records.insert(id, Record { rev, value });
}

/// A connection to a machine that is shared with us.
struct Foreign {
    tx: mpsc::Sender<Frame>,
    access: Access,
}

#[cfg(desktop)]
struct Offer {
    token: String,
    expires: std::time::Instant,
    machines: BTreeMap<String, Access>,
    projects: BTreeMap<Uuid, String>,
}

/// Shared by the window's node and the listener's.
pub(super) struct Guests {
    book: Mutex<Book>,
    /// Counts the edits.
    version: watch::Sender<u64>,
    foreign: Mutex<BTreeMap<String, Foreign>>,
    retries: Mutex<HashMap<String, recovery::Retry>>,
    #[cfg(desktop)]
    offer: Mutex<Option<Offer>>,
    /// The guests' sessions that are open here, and where their events go.
    #[cfg(desktop)]
    viewers: Mutex<HashMap<String, (Uuid, mpsc::Sender<Frame>)>>,
}

impl Default for Guests {
    fn default() -> Self {
        Self::new(Book::default())
    }
}

#[derive(Serialize)]
pub struct Guest {
    id: Uuid,
    login: String,
    machines: BTreeMap<String, Access>,
    projects: BTreeMap<Uuid, String>,
    /// Has a session of this machine open.
    viewing: bool,
}

#[derive(Serialize)]
pub struct Host {
    link: Uuid,
    owner: String,
    /// Nothing while it is offline.
    access: Option<Access>,
}

impl Host {
    pub fn online(&self) -> bool {
        self.access.is_some()
    }
}

#[derive(serde::Deserialize)]
pub struct Terms {
    machines: BTreeMap<String, Access>,
    projects: BTreeMap<Uuid, String>,
}

#[derive(Serialize, serde::Deserialize)]
struct Welcome {
    id: Uuid,
    link: Shared,
}

#[derive(Serialize, serde::Deserialize)]
struct Hello {
    access: Access,
    hosts: BTreeSet<String>,
}

impl Guests {
    pub fn new(book: Book) -> Self {
        Self {
            book: Mutex::new(book),
            version: watch::channel(0).0,
            foreign: Mutex::default(),
            retries: Mutex::default(),
            #[cfg(desktop)]
            offer: Mutex::default(),
            #[cfg(desktop)]
            viewers: Mutex::default(),
        }
    }

    pub fn book(&self) -> Book {
        self.book.lock().unwrap().clone()
    }

    fn edit<T>(&self, change: impl FnOnce(&mut Book) -> T) -> T {
        let mut book = self.book.lock().unwrap();
        let before = book.clone();
        let result = change(&mut book);
        if *book != before {
            self.version.send_modify(|v| *v += 1);
        }
        result
    }

    /// Take over what another device of ours knows, and return the sum of both.
    pub fn exchange(&self, theirs: Value) -> Response {
        let theirs: Book = serde_json::from_value(theirs).map_err(|e| e.to_string())?;
        self.edit(|book| {
            merge(&mut book.grants, theirs.grants);
            merge(&mut book.links, theirs.links);
            serde_json::to_value(&*book).map_err(|e| e.to_string())
        })
    }

    /// Change what a guest can do, or without terms, end it for good.
    pub fn update(&self, id: Uuid, terms: Option<Terms>) -> Result<(), String> {
        self.edit(|book| {
            let grant = book.grants.get(&id).and_then(|r| r.value.clone());
            let grant = grant.ok_or("You no longer share with this person.")?;
            let value = terms.map(|terms| Grant {
                machines: terms.machines,
                projects: terms.projects,
                ..grant
            });
            put(&mut book.grants, id, value);
            Ok(())
        })
    }

    pub fn unlink(&self, id: Uuid) {
        self.edit(|book| {
            if book.links.contains_key(&id) {
                put(&mut book.links, id, None);
            }
        });
    }

    #[cfg(desktop)]
    fn grant(&self, id: &Uuid) -> Option<Grant> {
        self.book.lock().unwrap().grants.get(id)?.value.clone()
    }

    pub fn guests(&self) -> Vec<Guest> {
        #[cfg(desktop)]
        let viewing: BTreeSet<Uuid> = (self.viewers.lock().unwrap().values())
            .map(|(id, _)| *id)
            .collect();
        #[cfg(mobile)]
        let viewing = BTreeSet::<Uuid>::new();
        let book = self.book.lock().unwrap();
        (book.grants.iter())
            .filter_map(|(id, record)| {
                let grant = record.value.clone()?;
                Some(Guest {
                    id: *id,
                    login: grant.login,
                    machines: grant.machines,
                    projects: grant.projects,
                    viewing: viewing.contains(id),
                })
            })
            .collect()
    }

    /// The machines that others share with us.
    pub fn hosts(&self) -> BTreeMap<String, Host> {
        let book = self.book.lock().unwrap();
        let foreign = self.foreign.lock().unwrap();
        let mut hosts = BTreeMap::new();
        for (id, link) in &book.links {
            let Some(link) = &link.value else { continue };
            for ip in &link.hosts {
                hosts.entry(ip.clone()).or_insert_with(|| Host {
                    link: *id,
                    owner: link.owner.clone(),
                    access: foreign.get(ip).map(|f| f.access),
                });
            }
        }
        hosts
    }

    /// Where a call to one of those machines goes.
    pub fn next(&self, host: &str) -> Option<mpsc::Sender<Frame>> {
        Some(self.foreign.lock().unwrap().get(host)?.tx.clone())
    }

    fn due(&self, own: &Graph) -> Vec<(Uuid, Shared, String)> {
        let book = self.book.lock().unwrap();
        let foreign = self.foreign.lock().unwrap();
        let mut retries = self.retries.lock().unwrap();
        let mut due = vec![];
        for (id, link) in &book.links {
            let Some(link) = &link.value else { continue };
            for host in &link.hosts {
                // Our own machines are reached as such.
                if own.seeds.contains(host) || foreign.contains_key(host) {
                    continue;
                }
                if retries.entry(host.clone()).or_default().start() {
                    due.push((*id, link.clone(), host.clone()));
                }
            }
        }
        due
    }
}

/// The names of a guest's sessions start with this. The login is for the viewers.
#[cfg(desktop)]
pub(super) const CLIENT: &str = "guest:";

/// Who a viewer is, if it is a guest.
#[cfg(desktop)]
pub(super) fn login(client: &str) -> Option<&str> {
    Some(client.strip_prefix(CLIENT)?.split_once(':')?.1)
}

pub(super) fn parse(code: &str) -> Option<(&str, &str)> {
    let (ip, token) = code.trim().strip_prefix(PREFIX)?.split_once(':')?;
    (address(ip).is_ok() && valid_key(token)).then_some((ip, token))
}

/// Accept an invitation. The new link reaches our other devices by itself.
pub(super) async fn accept(node: &Node, code: &str) -> Result<String, String> {
    let (host, token) = parse(code).ok_or("Not a Kernel guest invitation.")?;
    let ip = address(host)?;
    if node.graph.lock().unwrap().seeds.contains(host) || node.id == host {
        return Err("This invitation is from one of your own machines.".into());
    }
    let welcome: Welcome = timeout(CONNECT * 2, async {
        let mut stream = TcpStream::connect((ip, PORT)).await.map_err(|_| {
            "Cannot reach your colleague’s computer. Check that you are both on the same tailnet."
        })?;
        (stream.write_u8(JOIN).await).map_err(|_| "Connection interrupted")?;
        pair::open(&mut stream, token).await
    })
    .await
    .map_err(|_| "Your colleague’s computer didn’t answer.")??;
    if !valid_key(&welcome.link.key) || welcome.link.hosts.iter().any(|h| address(h).is_err()) {
        return Err("Invalid guest invitation.".into());
    }
    node.guests
        .edit(|book| put(&mut book.links, welcome.id, Some(welcome.link)));
    Ok(host.into())
}

async fn dial(
    node: &Arc<Node>,
    id: Uuid,
    link: Shared,
    host: String,
) -> Result<(Hello, TcpStream), String> {
    let failed = |e: io::Error| e.to_string();
    let ip = address(&host)?;
    timeout(CONNECT * 2, async {
        let mut stream = TcpStream::connect((ip, PORT)).await.map_err(failed)?;
        let _ = stream.set_nodelay(true);
        let hello = greet(&mut stream, id, &link.key).await?;
        if let Some(hello) = hello {
            return Ok((hello, stream));
        }
        node.guests.unlink(id);
        Err(REMOVED.into())
    })
    .await
    .map_err(|_| "Timed out".to_string())?
}

/// Nothing means that the grant was removed.
async fn greet(
    io: &mut (impl AsyncRead + AsyncWrite + Unpin),
    id: Uuid,
    key: &str,
) -> Result<Option<Hello>, String> {
    let failed = |e: io::Error| e.to_string();
    io.write_u8(LINK).await.map_err(failed)?;
    io.write_all(id.as_bytes()).await.map_err(failed)?;
    match io.read_u8().await.map_err(failed)? {
        KNOWN => (),
        GONE => return Ok(None),
        _ => return Err("Not shared from this machine".into()),
    }
    wire::authenticate(io, key.as_bytes(), true)
        .await
        .map_err(failed)?;
    let Frame::Data {
        body: Body::Events(hello),
        ..
    } = wire::read(io).await.map_err(failed)?
    else {
        return Err("Invalid hello".into());
    };
    serde_json::from_value(hello).map_err(|e| e.to_string())
}

/// Hold the connection to a colleague's machine.
async fn follow(
    node: &Arc<Node>,
    link: Uuid,
    host: &str,
    hello: Hello,
    stream: impl AsyncRead + AsyncWrite + Unpin,
) {
    let (tx, mut rx) = mpsc::channel(128);
    node.guests.edit(|book| {
        let known = book.links.get(&link).and_then(|r| r.value.clone());
        if let Some(known) = known.filter(|known| known.hosts != hello.hosts) {
            let hosts = hello.hosts.into_iter().filter(|h| address(h).is_ok());
            let value = Shared {
                hosts: hosts.collect(),
                ..known
            };
            put(&mut book.links, link, Some(value));
        }
    });
    node.guests.foreign.lock().unwrap().insert(
        host.into(),
        Foreign {
            tx,
            access: hello.access,
        },
    );
    let mut stop = node.stop.subscribe();
    let mut changed = node.guests.version.subscribe();
    let (mut r, mut w) = tokio::io::split(stream);
    let reader = async {
        loop {
            let frame = timeout(Duration::from_secs(35), wire::read(&mut r)).await??;
            match frame {
                Frame::Data {
                    body: Body::Reply { id, result },
                    ..
                } => {
                    let mut graph = node.graph.lock().unwrap();
                    if graph.pending.get(&id).is_some_and(|(to, _)| to == host) {
                        if let Some((_, sender)) = graph.pending.remove(&id) {
                            let _ = sender.send(result);
                        }
                    }
                }
                // The address of the connection says who it is, not the frame.
                Frame::Data {
                    body: body @ Body::Events(_),
                    ..
                } => {
                    let _ = node.inbox.send((host.into(), body)).await;
                }
                _ => (),
            }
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
    let unlinked = async {
        while changed.changed().await.is_ok() {
            let book = node.guests.book.lock().unwrap();
            let link = book.links.get(&link).and_then(|r| r.value.as_ref());
            if !link.is_some_and(|l| l.hosts.contains(host)) {
                break;
            }
        }
    };
    tokio::select! { _ = stop.changed() => (), _ = reader => (), _ = writer => (), _ = unlinked => () }
    node.guests.foreign.lock().unwrap().remove(host);
    let mut graph = node.graph.lock().unwrap();
    graph.pending.retain(|_, (to, _)| to != host);
}

/// Keep our devices in agreement, and stay connected to what others share with us.
pub(super) fn start(node: &Arc<Node>) {
    let node = node.clone();
    let listener = address(&node.id).is_ok();
    let mut stop = node.stop.subscribe();
    tokio::spawn(async move {
        let mut tick = interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // The version that each of our machines has seen.
        let mut told = HashMap::<String, (u64, std::time::Instant)>::new();
        loop {
            tokio::select! { _ = stop.changed() => break, _ = tick.tick() => {} }
            if *stop.borrow() {
                break;
            }
            // A window that also listens leaves this to its listener.
            #[cfg(desktop)]
            let quiet = node.hosting.get().is_some();
            #[cfg(mobile)]
            let quiet = false;
            if !quiet {
                let version = *node.guests.version.borrow();
                let hosts: BTreeSet<String> = (node.graph.lock().unwrap().routes.keys())
                    .filter(|id| address(id).is_ok())
                    .cloned()
                    .collect();
                told.retain(|host, _| hosts.contains(host));
                for host in hosts {
                    let current = told.get(&host).is_some_and(|(seen, at)| {
                        *seen == version && at.elapsed() < Duration::from_secs(60)
                    });
                    if current {
                        continue;
                    }
                    told.insert(host.clone(), (version, std::time::Instant::now()));
                    let node = node.clone();
                    tokio::spawn(async move {
                        let book = serde_json::json!(node.guests.book());
                        // Earlier versions refuse this.
                        if let Ok(sum) = node.call(host, "mesh_guests".into(), book).await {
                            let _ = node.guests.exchange(sum);
                        }
                    });
                }
            }
            if listener {
                continue;
            }
            let due = node.guests.due(&node.graph.lock().unwrap());
            for (id, link, host) in due {
                let node = node.clone();
                tokio::spawn(async move {
                    let result = dial(&node, id, link, host.clone()).await;
                    let connected = result.is_ok();
                    if let Ok((hello, stream)) = result {
                        follow(&node, id, &host, hello, stream).await;
                    }
                    let mut retries = node.guests.retries.lock().unwrap();
                    if connected {
                        retries.remove(&host);
                    }
                    retries.entry(host).or_default().failed();
                });
            }
        }
    });
}

#[cfg(desktop)]
pub(super) use guard::Desk;

#[cfg(desktop)]
mod guard;

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(login: &str) -> Grant {
        Grant {
            key: "a".repeat(64),
            login: login.into(),
            machines: BTreeMap::new(),
            projects: BTreeMap::new(),
        }
    }

    #[test]
    fn devices_agree_whatever_the_order() {
        let id = Uuid::new_v4();
        let first = Guests::default();
        first.edit(|b| put(&mut b.grants, id, Some(grant("sam"))));
        let second = Guests::new(first.book());
        // Edited on both while apart.
        first.edit(|b| put(&mut b.grants, id, Some(grant("one"))));
        second.edit(|b| put(&mut b.grants, id, Some(grant("two"))));
        let sum = second.exchange(serde_json::json!(first.book())).unwrap();
        first.exchange(sum).unwrap();
        assert_eq!(first.book(), second.book());
        assert_eq!(first.guests()[0].login, "two");
    }

    #[test]
    fn a_removed_guest_never_comes_back() {
        let id = Uuid::new_v4();
        let first = Guests::default();
        first.edit(|b| put(&mut b.grants, id, Some(grant("sam"))));
        let second = Guests::new(first.book());
        first.update(id, None).unwrap();
        // A machine that was offline has newer edits, but the removal counts.
        for _ in 0..5 {
            let terms = Terms {
                machines: BTreeMap::new(),
                projects: BTreeMap::from([(Uuid::new_v4(), "p".into())]),
            };
            second.update(id, Some(terms)).unwrap();
        }
        let sum = first.exchange(serde_json::json!(second.book())).unwrap();
        assert!(first.guests().is_empty());
        second.exchange(sum).unwrap();
        assert!(second.guests().is_empty());
        assert!(!serde_json::json!(second.book())
            .to_string()
            .contains(&"a".repeat(64)));
        assert!(second.update(id, None).is_err());
    }

    #[test]
    fn a_guest_invitation_is_not_a_pairing_code() {
        let code = format!("{PREFIX}100.64.1.2:{}", "ab".repeat(32));
        assert_eq!(parse(&code).unwrap().0, "100.64.1.2");
        assert!(pair::parse(&code).is_err());
        assert!(parse(&code.replace("guest:v1", "pair:v2")).is_none());
        assert!(parse(&code.replace("100.64", "192.168")).is_none());
    }
}

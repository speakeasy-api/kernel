use super::*;
use serde_json::json;
use tokio::net::TcpListener;

#[test]
fn tailscale_addresses_only() {
    for ip in ["100.64.0.0", "100.127.255.255"] {
        assert!(address(ip).is_ok());
    }
    for other in [
        "localhost",
        "127.0.0.1",
        "100.63.255.255",
        "100.128.0.0",
        "10.0.0.1",
        "100.64.0.1:80",
    ] {
        assert!(address(other).is_err());
    }
}

#[tokio::test]
async fn unrelated_meshes_cannot_join() {
    let (mut a, mut b) = tokio::io::duplex(256);
    let (left, right) = tokio::join!(
        wire::authenticate(&mut a, b"one", true),
        wire::authenticate(&mut b, b"two", false)
    );
    assert!(left.is_err() && right.is_err());
}

fn node(id: &str) -> (Arc<Node>, mpsc::Receiver<(String, Body)>) {
    let (tx, rx) = mpsc::channel(10);
    (Node::new(id.into(), "a".repeat(64), tx).unwrap(), rx)
}

// Real TCP and authentication, with loopback sockets substituted only here.
async fn connect(a: &Arc<Node>, b: &Arc<Node>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, _) = listener.accept().await.unwrap();
    let (x, y) = tokio::join!(a.link(client, Some(&b.id)), b.link(server, None));
    x.unwrap();
    y.unwrap();
}

#[cfg(desktop)]
#[tokio::test]
async fn connected_clients_follow_live_phone_links() {
    let (host, _rx) = node("100.64.1.1");
    let (phone, _phone_rx) = node(&Uuid::new_v4().to_string());
    let ip = "100.64.1.2".to_string();
    let (a, b) = tokio::io::duplex(4096);
    let (x, y) = tokio::join!(
        phone.link(a, Some(&host.id)),
        host.link_from(b, None, Some(ip.clone()))
    );
    x.unwrap();
    y.unwrap();
    let clients = || host.graph.lock().unwrap().connected_clients();
    assert_eq!(clients(), BTreeSet::from([ip]));
    phone.stop.send_replace(true);
    timeout(Duration::from_secs(3), async {
        while !clients().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

async fn wait_for(node: &Node, dest: &Node, length: usize) {
    timeout(Duration::from_secs(3), async {
        loop {
            let current = node
                .graph
                .lock()
                .unwrap()
                .routes
                .get(&dest.id)
                .map_or(0, Vec::len);
            if current == length {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn propagate_bridge_promote_and_withdraw() {
    let (phone, mut events) = node(&Uuid::new_v4().to_string());
    let (bridge, _bridge_rx) = node("100.64.0.1");
    let (host, mut calls) = node("100.64.0.2");
    connect(&phone, &bridge).await;
    connect(&bridge, &host).await;
    wait_for(&phone, &host, 2).await;
    wait_for(&host, &phone, 2).await;
    let call = phone.call(
        host.id.clone(),
        "discover_harnesses".into(),
        json!({"names":[]}),
    );
    let respond = async {
        let (from, Body::Call { id, command, args }) = calls.recv().await.unwrap() else {
            panic!()
        };
        assert_eq!(from, phone.id);
        assert_eq!(command, "discover_harnesses");
        host.send(from.clone(), Body::Events(json!([1])))
            .await
            .unwrap();
        host.send(
            from,
            Body::Reply {
                id,
                result: Ok(args),
            },
        )
        .await
        .unwrap();
    };
    let (result, _) = timeout(Duration::from_secs(3), async {
        tokio::join!(call, respond)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), json!({"names":[]}));
    assert!(matches!(events.recv().await, Some((_, Body::Events(_)))));
    connect(&phone, &host).await;
    wait_for(&phone, &host, 1).await;
    host.stop.send_replace(true);
    wait_for(&phone, &host, 0).await;
    wait_for(&bridge, &host, 0).await;
    assert!(phone
        .call(host.id.clone(), "offline".into(), Value::Null)
        .await
        .is_err());
}

#[cfg(unix)]
pub(super) fn test_launch() -> Value {
    let script = r#"read line
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,"info":{"name":"fake"},"capabilities":{}}}'
read line
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"same"}}'
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"same","update":{"sessionUpdate":"state_update","state":"running"}}}'
while read line; do echo '{"jsonrpc":"2.0","id":3,"result":{}}'; done
"#;
    json!({"connectionId":"A","attach":"new","cwd":"/tmp","executable":"/bin/sh","args":["-c",script],"additionalDirectories":[]})
}

#[cfg(unix)]
#[tokio::test]
async fn phone_can_force_approve_desktop_session_without_resolving_twice() {
    let (tx, mut events) = mpsc::unbounded_channel();
    let sessions = sessions::Sessions::start(move |batch| {
        let _ = tx.send(batch);
    });
    let mut args = test_launch();
    let script = args["args"][1].as_str().unwrap().replace("while read line", r#"read line
echo '{"jsonrpc":"2.0","id":3,"result":{}}'
echo '{"jsonrpc":"2.0","id":"ask","method":"session/request_permission","params":{"sessionId":"same","title":"Edit","options":[{"optionId":"one","kind":"allow_once"}]}}'
while read line"#);
    args["args"][1] = json!(script);
    let local = sessions::LOCAL.to_string();
    sessions
        .dispatch(local.clone(), "acp_connect", args.clone())
        .await
        .unwrap();
    let (host, _rx) = node("100.64.1.2");
    sessions.attach_host(host);
    sessions.dispatch(local.clone(), "acp_request", json!({"connectionId":"A", "method":"session/prompt", "params":{"sessionId":"same","prompt":[{"type":"text","text":"Write"}]}})).await.unwrap();
    let request = timeout(Duration::from_secs(3), async {
        loop {
            for event in events.recv().await.unwrap() {
                if event["kind"] == "permission" {
                    return event["data"]["requestId"].clone();
                }
            }
        }
    })
    .await
    .unwrap();
    let phone = Uuid::new_v4().to_string();
    args["connectionId"] = json!("B");
    args["sessionId"] = json!("same");
    args["attach"] = json!("resume");
    sessions
        .dispatch(phone.clone(), "acp_connect", args)
        .await
        .unwrap();
    let mut answer =
        json!({"connectionId":"B","requestId":request,"optionId":"one","forceScope":"session"});
    sessions
        .dispatch(phone.clone(), "acp_permission", answer.clone())
        .await
        .unwrap();
    answer["connectionId"] = json!("A");
    assert!(sessions
        .dispatch(local.clone(), "acp_permission", answer)
        .await
        .is_err());
    let state = sessions
        .dispatch(local, "acp_approvals", json!({"connectionId":"A"}))
        .await
        .unwrap();
    assert_eq!(
        state,
        json!({"session":true,"seen":true,"global":false,"harnesses":[],"timed":true,"timedScopes":true})
    );
    sessions
        .dispatch(
            phone,
            "acp_set_approval",
            json!({"connectionId":"B","scope":"session","enabled":false}),
        )
        .await
        .unwrap();
    sessions.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn desktop_started_before_hosting_survives_mesh_leave() {
    let (tx, mut events) = mpsc::unbounded_channel();
    let sessions = sessions::Sessions::start(move |batch| {
        tx.send(batch).unwrap();
    });
    let mut args = test_launch();
    sessions
        .dispatch(sessions::LOCAL.into(), "acp_connect", args.clone())
        .await
        .unwrap();
    let batch = timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch[0]["connectionId"], "A");

    let (host, _rx) = node("100.64.1.2");
    sessions.attach_host(host.clone());
    let phone = Uuid::new_v4().to_string();
    args["connectionId"] = json!("B");
    args["sessionId"] = json!("same");
    args["attach"] = json!("resume");
    let attached = sessions
        .dispatch(phone.clone(), "acp_connect", args.clone())
        .await
        .unwrap();
    assert_eq!(
        attached["meshReplay"][0]["data"]["update"]["state"],
        "running"
    );
    sessions.sweep(&Routes::new());
    sessions.detach_host(&host);
    let (replacement, _rx) = node("100.64.1.2");
    sessions.attach_host(replacement);
    let replay = sessions
        .dispatch(phone.clone(), "acp_connect", args.clone())
        .await
        .unwrap();
    // The same events, each as old as it is by now.
    let without_age = |wire: &Value| {
        let mut events = wire["meshReplay"].clone();
        for event in events.as_array_mut().unwrap() {
            let age = event.as_object_mut().unwrap().remove("meshAgeMs");
            assert!(age.is_some_and(|age| age.is_u64()));
        }
        events
    };
    assert_eq!(without_age(&replay), without_age(&attached));
    sessions.leave();
    assert!(sessions
        .dispatch(phone.clone(), "acp_disconnect", json!({"connectionId":"B"}))
        .await
        .is_err());
    assert!(sessions.dispatch(phone, "acp_connect", args).await.is_err());
    sessions
        .dispatch(
            sessions::LOCAL.into(),
            "acp_disconnect",
            json!({"connectionId":"A"}),
        )
        .await
        .unwrap();
    sessions.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn second_viewer_replays_without_relaunching_and_survives_first_disconnect() {
    let (host, _rx) = node("100.64.1.2");
    let (desktop, mut events) = node(&Uuid::new_v4().to_string());
    connect(&desktop, &host).await;
    let sessions = sessions::Sessions::start(|_| {});
    sessions.attach_host(host);
    let mut args = test_launch();
    sessions
        .dispatch(desktop.id.clone(), "acp_connect", args.clone())
        .await
        .unwrap();
    let (_, Body::Events(batch)) = timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(batch[0]["connectionId"], "A");
    args["connectionId"] = json!("B");
    args["sessionId"] = json!("same");
    args["attach"] = json!("resume");
    let second = sessions
        .dispatch("phone".into(), "acp_connect", args)
        .await
        .unwrap();
    assert_eq!(second["connectionId"], "B");
    assert_eq!(
        second["meshReplay"][0]["data"]["update"]["state"],
        "running"
    );
    let close = json!({"connectionId":"A"});
    assert!(sessions
        .dispatch("phone".into(), "acp_disconnect", close.clone())
        .await
        .is_err());
    sessions
        .dispatch(desktop.id.clone(), "acp_disconnect", close)
        .await
        .unwrap();
    sessions
        .dispatch(
            "phone".into(),
            "acp_disconnect",
            json!({"connectionId":"B"}),
        )
        .await
        .unwrap();
    sessions.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn ending_a_process_ends_it_for_the_other_viewers_and_nobody_revives_it() {
    let (host, _rx) = node("100.64.1.2");
    let (tx, mut events) = mpsc::unbounded_channel();
    let sessions = sessions::Sessions::start(move |batch| {
        let _ = tx.send(batch);
    });
    sessions.attach_host(host);
    let call = |client: &str, command: &'static str, args: Value| {
        sessions.dispatch(client.to_owned(), command, args)
    };
    let mut args = test_launch();
    let wire = call(sessions::LOCAL, "acp_connect", args.clone())
        .await
        .unwrap();
    assert!(wire["hostProtocol"].as_u64() >= Some(9));
    args["sessionId"] = json!("same");
    args["attach"] = json!("resume");
    for (client, id) in [("phone", "B"), ("tablet", "C")] {
        args["connectionId"] = json!(id);
        let wire = call(client, "acp_connect", args.clone()).await.unwrap();
        assert!(wire["hostProtocol"].as_u64() >= Some(9));
    }
    let of = |id: &str| json!({"connectionId":id});
    assert_eq!(call("phone", "acp_viewers", of("B")).await.unwrap(), 2);
    // Leaving says nothing about the process, which the others still use.
    let left = call("tablet", "acp_disconnect", of("C")).await.unwrap();
    assert!(left.is_null());
    assert_eq!(call("phone", "acp_viewers", of("B")).await.unwrap(), 1);
    let end = json!({"connectionId":"B", "end":true});
    let ended = call("phone", "acp_disconnect", end).await.unwrap();
    assert_eq!(ended["ended"], true);
    // This computer hears of it.
    timeout(Duration::from_secs(10), async {
        while let Some(batch) = events.recv().await {
            if batch.iter().any(|e| e["kind"] == "exit") {
                return;
            }
        }
        panic!("no exit");
    })
    .await
    .unwrap();
    // What Kernel does by itself after a lost route starts nothing.
    args["reattachOnly"] = json!(true);
    for client in [sessions::LOCAL, "phone", "tablet"] {
        let error = call(client, "acp_connect", args.clone()).await.unwrap_err();
        assert_eq!(error, "Session is no longer running");
    }
    assert!(sessions.states().is_empty());
    sessions.shutdown().await;
}

#[tokio::test]
#[ignore = "binds the local Tailscale interface; set KERNEL_TEST_IP to its IPv4 address"]
async fn local_tailnet_host_and_second_client() {
    let ip = std::env::var("KERNEL_TEST_IP").unwrap();
    let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (tx, _rx) = mpsc::channel(8);
    let desktop = Node::new(Uuid::new_v4().to_string(), key.clone(), tx.clone()).unwrap();
    daemon::start_local(
        &desktop,
        ip.clone(),
        None,
        Default::default(),
        sessions::Sessions::start(|_| {}),
    )
    .await
    .unwrap();
    assert!(
        tailnet::local_ip().as_deref() == Some(ip.as_str()),
        "Tailscale detection failed"
    );
    let (_, invites) = desktop.hosting.get().unwrap();
    let code = invites.issue(&ip);
    let (scanned_host, membership) = pair::join(&code).await.unwrap();
    assert!(scanned_host == ip && membership.key == key);
    assert!(pair::join(&code).await.is_err());
    let phone = Node::new(Uuid::new_v4().to_string(), membership.key, tx).unwrap();
    phone.dial(&ip).await.unwrap();
    wait_for(&desktop, &phone, 2).await;
    let reference = json!({"sessionId":"existing", "title":"Existing Mac session"});
    desktop
        .call(
            ip.clone(),
            "mesh_catalog".into(),
            json!({
                "seed":[{"key":"session", "value":reference}]
            }),
        )
        .await
        .unwrap();
    let listed = phone
        .call(ip.clone(), "mesh_catalog".into(), json!({}))
        .await
        .unwrap();
    assert_eq!(listed, json!([reference]));
    phone
        .call(ip.clone(), "mesh_info".into(), json!({"name":"Mac mini"}))
        .await
        .unwrap();
    let info = desktop
        .call(ip.clone(), "mesh_info".into(), json!({}))
        .await
        .unwrap();
    assert_eq!(info["name"], "Mac mini");
    for client in [&desktop, &phone] {
        let reply = timeout(
            Duration::from_secs(4),
            client.call(ip.clone(), "discover_harnesses".into(), json!({"names":[]})),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(reply, json!({}));
    }
    desktop.stop.send_replace(true);
    wait_for(&phone, &desktop, 0).await;
}

#[tokio::test]
async fn remembered_peers_survive_withdrawal_and_leave_clears_them() {
    let (phone, _rx) = node(&Uuid::new_v4().to_string());
    let (bridge, _rx) = node(&Uuid::new_v4().to_string());
    let (host, _rx) = node("100.65.2.1");
    connect(&phone, &bridge).await;
    connect(&bridge, &host).await;
    wait_for(&phone, &host, 2).await;
    bridge.stop.send_replace(true);
    wait_for(&phone, &host, 0).await;
    let mut runtime = recovery::Runtime::default();
    let other = Membership::new("b".repeat(64), false);
    runtime.enter(other.clone());
    let member = Membership::new(phone.key.clone(), false);
    runtime.enter(member.clone());
    runtime.node = Some(phone.clone());
    runtime.remember();
    let offline = runtime.status(None);
    assert!(offline.joined && offline.reconnecting && offline.hosts.is_empty());
    assert_eq!(offline.known, BTreeSet::from([host.id.clone()]));
    connect(&phone, &host).await;
    wait_for(&phone, &host, 1).await;
    assert!(runtime.take_interruptions().contains(&host.id));
    assert!(runtime.take_interruptions().is_empty());
    assert!(!runtime.status(Some("100.64.1.1".into())).reconnecting);
    // Forgetting a paused mesh leaves this one alone.
    assert_eq!(
        json!(runtime.status(None))["paused"][0]["network"],
        other.network()
    );
    assert!(!runtime.forget(&other.network()));
    assert!(!*phone.stop.borrow());
    assert_eq!(json!(runtime.status(None))["paused"], json!([]));
    assert!(runtime.forget(&member.network()));
    assert!(*phone.stop.borrow());
    assert!(!runtime.status(None).joined);
    assert!(runtime.status(None).known.is_empty());
}

#[test]
fn retries_are_independent_and_bounded() {
    let mut graph = Graph::default();
    let first = "100.65.0.1".to_string();
    let second = "100.65.0.2".to_string();
    graph.seeds.extend([first.clone(), second.clone()]);
    for _ in 0..20 {
        graph.retries.entry(first.clone()).or_default().failed();
    }
    let now = std::time::Instant::now();
    assert_eq!(graph.due("client", now), vec![second]);
    assert!(graph.due("client", now).is_empty());
    assert_eq!(
        graph.due("client", now + Duration::from_secs(34)),
        vec![first]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn selected_file_crosses_mesh_and_reaches_harness_as_an_ordinary_link() {
    let (sender, _events) = node(&Uuid::new_v4().to_string());
    let (host, mut calls) = node("100.64.0.2");
    connect(&sender, &host).await;
    wait_for(&sender, &host, 1).await;
    let sessions = sessions::Sessions::start(|_| {});
    sessions.attach_host(host.clone());
    let mut launch = test_launch();
    let tmp = tempfile::tempdir().unwrap();
    let session = Uuid::new_v4().to_string();
    launch["cwd"] = json!(tmp.path());
    launch["args"][1] = json!(launch["args"][1]
        .as_str()
        .unwrap()
        .replace("same", &session)
        .replace(
            "while read line; do echo",
            "while read -r line; do printf '%s' \"$line\" > request; echo"
        ));
    sessions
        .dispatch(sender.id.clone(), "acp_connect", launch)
        .await
        .unwrap();
    let args = json!({"connectionId":"A","method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"resource_link","name":"demo.txt","data":"YWJj"}]}});
    assert!(crate::has_uploads(&args));
    let send = sender.call(host.id.clone(), "acp_request_with_files".into(), args);
    let receive = async {
        let (from, Body::Call { id, command, args }) = calls.recv().await.unwrap() else {
            panic!()
        };
        let result = sessions.dispatch(from.clone(), &command, args).await;
        host.send(from, Body::Reply { id, result }).await.unwrap();
    };
    let (result, _) = timeout(Duration::from_secs(10), async {
        tokio::join!(send, receive)
    })
    .await
    .unwrap();
    result.unwrap();
    let request: Value =
        serde_json::from_slice(&std::fs::read(tmp.path().join("request")).unwrap()).unwrap();
    let file = &request["params"]["prompt"][0];
    assert_eq!(file["type"], "resource_link");
    assert!(file.get("data").is_none());
    let uri = file["uri"].as_str().unwrap();
    let path = uri.strip_prefix("file://").unwrap().replace("%20", " ");
    assert_eq!(std::fs::read(path).unwrap(), b"abc");
    attachments::remove(&crate::data_dir().unwrap(), &session).unwrap();
    sessions.shutdown().await;
}

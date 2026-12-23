use super::*;
use crate::mesh::wire::Body;
use std::fs;

#[test]
fn initial_index_required_but_owner_not_required_afterwards() {
    let id = Uuid::new_v4();
    let mut db = json!({"state":"idle","needTotalItems":0});
    let mut peers = Peers::new();
    assert_eq!(
        progress(&db, id, &peers, false, false),
        "Waiting for first sync"
    );
    assert_eq!(progress(&db, id, &peers, false, true), "Ready");
    peers.insert(
        "host".into(),
        Offer {
            device: "dev".into(),
            folders: vec![Folder {
                id,
                name: "Demo".into(),
                sequence: 9,
            }],
        },
    );
    assert_eq!(
        progress(&db, id, &peers, false, false),
        "Waiting for peer index"
    );
    db["remoteSequence"] = json!({"dev":9});
    db["needTotalItems"] = json!(1);
    assert_eq!(progress(&db, id, &peers, false, false), "Syncing");
    db["needTotalItems"] = json!(0);
    assert_eq!(progress(&db, id, &peers, false, false), "Ready");
    assert_eq!(progress(&db, id, &peers, true, true), "Paused");
}

#[test]
fn replica_paths_ignore_traversal_and_never_reuse_directories() {
    let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let folder = Folder {
        id: Uuid::new_v4(),
        name: "../../etc/foo".into(),
        sequence: 1,
    };
    let a = catalog::destination(&root, &folder).unwrap();
    let b = catalog::destination(&root, &folder).unwrap();
    assert_ne!(a, b);
    assert_eq!(a.parent(), Some(root.as_path()));
    assert_eq!(b.parent(), Some(root.as_path()));
    assert!(catalog::validate_source(&a, &b, &root, &json!({"folders":[]})).is_err());
    fs::remove_dir_all(root).unwrap();
}

// Start the receiver first. Both test binaries take the same disposable 64-digit
// hex key on stdin and use separate profiles, never a real mesh membership.
#[tokio::test]
#[ignore = "two Macs with KERNEL_TEST_IP, sender additionally sets KERNEL_TEST_TARGET; needs TCP 47633 and 47644"]
async fn replicate_between_hosts() {
    let ip = std::env::var("KERNEL_TEST_IP").unwrap();
    let target = std::env::var("KERNEL_TEST_TARGET").ok();
    let mut key = String::new();
    std::io::stdin().read_line(&mut key).unwrap();
    let (send, mut recv) = tokio::sync::mpsc::channel(32);
    let node = Node::new(ip.clone(), key.trim().to_string(), send).unwrap();
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    fs::create_dir(&dir).unwrap();
    let store = Arc::new(Store {
        home: dir.join("data"),
        root: dir.join("replicas"),
        node: node.clone(),
        state: Mutex::default(),
        offer: RwLock::default(),
    });
    let test = tokio::spawn({
        let node = node.clone();
        let store = store.clone();
        let dir = dir.clone();
        async move {
            let socket = match &target {
                Some(peer) => tokio::net::TcpStream::connect((address(peer).unwrap(), 47644))
                    .await
                    .unwrap(),
                None => {
                    tokio::net::TcpListener::bind((address(&ip).unwrap(), 47644))
                        .await
                        .unwrap()
                        .accept()
                        .await
                        .unwrap()
                        .0
                }
            };
            node.link(socket, target.as_deref()).await.unwrap();
            tokio::spawn({
                let store = store.clone();
                async move {
                    while let Some((from, Body::Call { id, command, .. })) = recv.recv().await {
                        assert_eq!(command, "workspace_catalog");
                        let _ = store
                            .node
                            .send(
                                from,
                                Body::Reply {
                                    id,
                                    result: store.advertise(),
                                },
                            )
                            .await;
                    }
                }
            });
            tokio::spawn(store.clone().run());
            let input = dir.join("source");
            if target.is_some() {
                fs::create_dir(&input).unwrap();
                fs::write(input.join("fixture"), include_bytes!("catalog.rs")).unwrap();
                let id = store
                    .command("workspace_add", json!({"name":"Fixture","path":input}))
                    .await
                    .unwrap();
                store
                    .command(
                        "workspace_limits",
                        json!({"id":id,"reserve":4,"days":2,"upload":5000,"download":10000}),
                    )
                    .await
                    .unwrap();
                for paused in [true, false] {
                    store
                        .command("workspace_pause", json!({"id":id,"paused":paused}))
                        .await
                        .unwrap();
                }
            }
            let mut last = Value::Null;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let result = store.command("workspace_list", Value::Null).await.unwrap();
                if last != result {
                    eprintln!("{result}");
                    last = result.clone();
                }
                assert!(result["error"].is_null());
                let row = &result["workspaces"][0];
                if row["ready"] != true {
                    continue;
                }
                if target.is_some() {
                    if input.join("reply").is_file() {
                        assert_eq!(fs::read(input.join("reply")).unwrap(), b"ok");
                        break;
                    }
                } else {
                    let path = Path::new(row["path"].as_str().unwrap());
                    assert_eq!(
                        fs::read(path.join("fixture")).unwrap(),
                        include_bytes!("catalog.rs")
                    );
                    fs::write(path.join("reply"), "ok").unwrap();
                    store
                        .command("workspace_scan", json!({"id":row["id"]}))
                        .await
                        .unwrap();
                    tokio::time::sleep(Duration::from_secs(8)).await;
                    // The sender exits once it sees the reply. Simulate a fresh
                    // catalog before the receiving GUI has persisted hydration.
                    let id = row["id"].as_str().unwrap();
                    fs::remove_file(store.home.join(format!("{id}.ready"))).unwrap();
                    let mut state = store.state.lock().await;
                    state.peers.clear();
                    let rows = store
                        .update(&mut state, "workspace_list", Value::Null)
                        .await
                        .unwrap();
                    assert_eq!(rows[0]["ready"], true, "{rows}");
                    break;
                }
            }
        }
    });
    let result = tokio::time::timeout(Duration::from_secs(75), test).await;
    node.stop.send_replace(true);
    Engine::stop_existing(&store.home).await.unwrap();
    fs::remove_dir_all(&dir).unwrap();
    result.unwrap().unwrap();
}

#[test]
fn limits_are_bounded_and_retention_is_local_to_the_selected_replica() {
    let mut config = json!({"folders":[{"id":"a"},{"id":"b"}],"options":{}});
    let mut args = json!({"id":"b","reserve":0,"days":1,"upload":0,"download":128});
    assert!(catalog::set_limits(&mut config, &args).is_err());
    args["reserve"] = json!(8);
    catalog::set_limits(&mut config, &args).unwrap();
    assert_eq!(config["options"]["maxRecvKbps"], 128);
    assert_eq!(config["folders"][0], json!({"id":"a"}));
    assert_eq!(config["folders"][1]["minDiskFree"]["value"], 8);
}

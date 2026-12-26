use super::*;
use crate::mesh::wire::Body;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// Run this binary on two mesh hosts using an isolated key on stdin. Only the
// source sets KERNEL_TEST_TARGET. No enrollment or user repository is used.
#[tokio::test]
#[ignore = "requires two Tailscale hosts and Git"]
async fn prepare_between_hosts() {
    let ip = std::env::var("KERNEL_TEST_IP").unwrap();
    let target = std::env::var("KERNEL_TEST_TARGET").ok();
    let mut key = String::new();
    std::io::stdin().read_line(&mut key).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let node = Node::new(ip.clone(), key.trim().to_owned(), tx).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let store = Store::open(node.clone(), dir.join("data"), dir.join("environments")).unwrap();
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
    let serve = store.clone();
    let worker = tokio::spawn(async move {
        while let Some((from, Body::Call { id, command, args })) = rx.recv().await {
            if command == "done" {
                break;
            }
            let result = if command.starts_with("workspace_export_") {
                serve.clone().export(from.clone(), command, args).await
            } else {
                let result = serve.clone().command(&command, args).await.unwrap();
                let path = Path::new(result["cwd"].as_str().unwrap());
                assert_eq!(fs::read_to_string(path.join("file")).unwrap(), "unstaged");
                assert_eq!(fs::metadata(path.join("new")).unwrap().len(), 3_000_000);
                assert!(!path.join("generated").exists());
                git(path, &["worktree", "add", "-b", "feature", "../worktree"]);
                let mut rows = json!([{"cwd":path.parent().unwrap().join("worktree")}]);
                serve.identify(&mut rows);
                assert_eq!(rows[0]["workspaceId"], result["workspaceId"]);
                let review = serve
                    .clone()
                    .command("workspace_review", json!({"path":path}))
                    .await
                    .unwrap();
                assert_eq!(review["worktrees"].as_array().unwrap().len(), 2);
                fs::write(path.join("file"), "remote edit").unwrap();
                Ok(result)
            };
            serve
                .node
                .send(from, Body::Reply { id, result })
                .await
                .unwrap();
        }
    });
    if let Some(peer) = target {
        let src = dir.join("fixture");
        fs::create_dir(&src).unwrap();
        git(&src, &["init", "--quiet"]);
        fs::write(src.join("file"), "base").unwrap();
        fs::write(src.join(".gitignore"), "generated\n").unwrap();
        git(&src, &["add", "."]);
        git(&src, &["commit", "-qm", "fixture"]);
        fs::write(src.join("file"), "staged").unwrap();
        git(&src, &["add", "file"]);
        fs::write(src.join("file"), "unstaged").unwrap();
        fs::write(src.join("generated"), "not part of checkout").unwrap();
        let mut random = vec![0; 3_000_000];
        for chunk in random.chunks_exact_mut(16) {
            chunk.copy_from_slice(Uuid::new_v4().as_bytes())
        }
        fs::write(src.join("new"), random).unwrap();
        let started = Instant::now();
        let env = node
            .call(
                peer.clone(),
                "workspace_prepare".into(),
                json!({"id":Uuid::new_v4(),"host":ip,"path":src}),
            )
            .await
            .unwrap();
        eprintln!(
            "Prepared remote environment and created a native worktree in {:?}",
            started.elapsed()
        );
        let copy = store
            .clone()
            .command(
                "workspace_prepare",
                json!({"id":Uuid::new_v4(),"host":peer,"path":env["cwd"]}),
            )
            .await
            .unwrap();
        assert_eq!(copy["workspaceId"], env["workspaceId"]);
        assert_eq!(
            fs::read_to_string(Path::new(copy["cwd"].as_str().unwrap()).join("file")).unwrap(),
            "remote edit"
        );
        assert_eq!(fs::read_to_string(src.join("file")).unwrap(), "unstaged");
        node.send(
            peer,
            Body::Call {
                id: Uuid::new_v4().to_string(),
                command: "done".into(),
                args: Value::Null,
            },
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    } else {
        tokio::time::timeout(Duration::from_secs(75), worker)
            .await
            .unwrap()
            .unwrap();
    }
    node.stop.send_replace(true);
}

#[test]
fn linked_worktrees_outside_the_environment_resolve_to_the_same_project() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().canonicalize().unwrap();
    let source = path.join("original");
    fs::create_dir(&source).unwrap();
    git(&source, &["init", "--quiet"]);
    git(&source, &["commit", "--allow-empty", "-qm", "fixture"]);
    git(&source, &["worktree", "add", "-b", "topic", "../linked"]);
    assert_eq!(Store::main_checkout(&path.join("linked")), Some(source));
}

#[test]
#[ignore = "captures the current Kernel checkout into local temporary storage"]
fn prepare_development_checkout() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let cache = temp.path().join("cache");
    for pass in ["cold", "warm"] {
        let started = Instant::now();
        let output = temp.path().join(format!("{pass}.pack"));
        let dest = temp.path().join(pass);
        let meta = git::capture(root, &output, git::cached(&cache).as_deref()).unwrap();
        git::prepare(&cache, &dest, &output, &meta).unwrap();
        assert_eq!(
            fs::read(root.join("Cargo.toml")).unwrap(),
            fs::read(dest.join("Cargo.toml")).unwrap()
        );
        assert!(!dest.join("target").exists());
        eprintln!(
            "{pass}: {} bytes in {:?}",
            output.metadata().unwrap().len(),
            started.elapsed()
        );
    }
}

#[test]
fn folder_delta_reuses_unchanged_blocks_and_rejects_short_reads() {
    let old = vec![7; BLOCK * 2 + 42];
    let mut current = old.clone();
    current[BLOCK] = 99;
    let wire = encode_blocks(&current, &json!(fingerprints(&old)));
    assert!(wire[0].is_null() && wire[1].is_string() && wire[2].is_null());
    assert_eq!(
        decode_blocks(wire.clone(), &old, current.len()).unwrap(),
        current
    );
    assert!(decode_blocks(wire, &[], current.len()).is_err());
}

fn store(address: &str, dir: &Path) -> Arc<Store> {
    let (tx, _) = tokio::sync::mpsc::channel(1);
    let node = Node::new(address.into(), "a".repeat(64), tx).unwrap();
    Store::open(node, dir.join("data"), dir.join("environments")).unwrap()
}

#[tokio::test]
async fn a_project_keeps_its_id_in_another_mesh() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    let id = |address, path: &Path| store(address, tmp.path()).project(path).0.workspace_id;
    let first = id("100.64.1.1", &project);
    // The ID that earlier builds gave it.
    let mut digest = Sha256::new();
    digest.update(b"100.64.1.1\0");
    digest.update(project.as_os_str().as_encoded_bytes());
    assert_eq!(first, Uuid::from_slice(&digest.finalize()[..16]).unwrap());
    assert_eq!(id("100.64.9.9", &project), first);
    assert_ne!(id("100.64.9.9", &tmp.path().join("other")), first);
}

#[tokio::test]
async fn copies_from_mesh_folders_move_to_the_machine() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("data");
    for (mesh, name) in [("a", "one"), ("b", "two")] {
        let old = home.join(mesh.repeat(64));
        fs::create_dir_all(old.join("environments")).unwrap();
        fs::create_dir_all(old.join("cache").join(name)).unwrap();
        let record = json!({
            "project": {"workspaceId":Uuid::new_v4(), "workspaceName":name, "provider":"git"},
            "root":"/copy", "base":"abc", "environment":Uuid::new_v4()
        });
        let file = old.join("environments").join(format!("{name}.json"));
        fs::write(file, record.to_string()).unwrap();
    }
    fs::write(home.join("b".repeat(64)).join("kept"), "x").unwrap();
    adopt(&home).await.unwrap();
    adopt(&home).await.unwrap();
    let records = store("100.64.1.1", tmp.path());
    assert_eq!(records.records.lock().unwrap().len(), 2);
    assert!(home.join("cache/one").is_dir() && home.join("cache/two").is_dir());
    assert!(!home.join("a".repeat(64)).exists());
    assert!(home.join("b".repeat(64)).join("kept").exists());
}

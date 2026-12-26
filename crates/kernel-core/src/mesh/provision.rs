//! Desktop-to-desktop installation over the user's existing OpenSSH trust.
//! Only static scripts go on the command line. Archives and one-use invitations
//! go over stdin; the remote Kernel stores its own membership in its keyring.
use super::{address, AppHandle, Client};
use std::{env, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

const PRELUDE: &str = r#"
set -eu
umask 077
export LC_ALL=C
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$HOME/.bun/bin:$HOME/.npm-global/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
fail() { echo "$1" >&2; exit 1; }
os=$(uname -s)
label=com.inlucent.kernel.daemon
# The names before the app moved to its present identifier.
former=com.danielkov.kernel
case "$os" in
  Darwin)
    app=/Applications/Kernel.app
    bin=$app/Contents/MacOS/kernel
    domain=gui/$(id -u)
    unit=$HOME/Library/LaunchAgents/$label.plist
    ;;
  Linux)
    bin=$HOME/.local/share/com.inlucent.kernel/bin/kernel
    unit=$HOME/.config/systemd/user/$label.service
    ;;
  *) fail 'SSH setup requires macOS or Linux.' ;;
esac
# Older versions can't pair with this one, and some open a window for
# unrecognized options.
current() { [ -x "$bin" ] && grep -aq -- "$label" "$bin"; }
verify() {
  [ ! -L "$1" ] && codesign --verify --deep --strict '-R=(identifier "com.inlucent.kernel" or identifier "com.danielkov.kernel") and certificate leaf[subject.OU] = "TAMRUK8SL6"' "$1" || fail 'Kernel signature verification failed.'
}
"#;

const CHECK: &str = r#"
printf '%s %s · ' "$os" "$(uname -m)"
if current; then
  "$bin" --version
elif [ -x "$bin" ]; then
  echo 'Kernel needs an update.'
else
  echo 'Kernel is not installed.'
fi
printf 'Commands:'
found=no
for tool in kit claude claude-agent-acp codex codex-acp agy antigravity; do
  if command -v "$tool" >/dev/null; then printf ' %s' "$tool"; found=yes; fi
done
if [ "$found" = no ]; then printf ' none found'; fi
printf '\n'
"#;

const INSTALL_MAC: &str = r#"
if [ -e "$app" ] || [ -L "$app" ]; then verify "$app"; fi
stage=$(mktemp -d /Applications/.kernel.XXXXXXXX)
trap 'if [ -d "$stage/old" ] && [ ! -e "$app" ]; then mv "$stage/old" "$app" || exit 1; fi; rm -rf "$stage"' EXIT
mkdir "$stage/Kernel.app"
tar -xpzf - -C "$stage/Kernel.app"
verify "$stage/Kernel.app"
"$stage/Kernel.app/Contents/MacOS/kernel" --version
if [ -d "$app" ]; then mv "$app" "$stage/old"; fi
mv "$stage/Kernel.app" "$app"
"#;

const INSTALL_LINUX: &str = r#"
data=$HOME/.local/share
if [ -d "$data/$former" ] && [ ! -L "$data/$former" ] && [ ! -e "$data/com.inlucent.kernel" ]; then
  mv "$data/$former" "$data/com.inlucent.kernel"
  ln -s "$data/com.inlucent.kernel" "$data/$former"
fi
mkdir -p "$(dirname "$bin")"
stage=$(mktemp "$bin.XXXXXXXX")
trap 'rm -f "$stage"' EXIT
cat > "$stage"
chmod 700 "$stage"
"$stage" --version
mv -f "$stage" "$bin"
"#;

// Run enrollment in the same login session as the service. An SSH session
// alone may lack access to the user's login keychain or Secret Service.
const ENROLL: &str = r#"
current || fail 'Install or update Kernel first.'
if [ "$os" = Darwin ]; then
  verify "$app"
  launchctl print "$domain" >/dev/null || fail 'Sign in on the remote Mac first.'
  tmp=$(mktemp -d /tmp/kernel-enroll.XXXXXXXX)
  job=$label.enroll.$$
  trap 'launchctl bootout "$domain/$job" 2>/dev/null || :; rm -rf "$tmp"' EXIT
  cat > "$tmp/invite"
  cat > "$tmp/job.plist" <<EOF
<plist version="1.0"><dict>
<key>Label</key><string>$job</string>
<key>ProgramArguments</key><array><string>/bin/sh</string><string>-c</string>
<string>"$bin" --daemon --enroll; echo \$? &gt; "$tmp/status"</string></array>
<key>StandardInPath</key><string>$tmp/invite</string>
<key>StandardErrorPath</key><string>$tmp/error</string>
<key>RunAtLoad</key><true/>
</dict></plist>
EOF
  launchctl bootstrap "$domain" "$tmp/job.plist"
  n=0
  while [ ! -s "$tmp/status" ]; do
    n=$((n+1)); [ "$n" -lt 45 ] || fail 'Enrollment timed out. Check the remote login keychain.'
    sleep 1
  done
  if [ "$(cat "$tmp/status")" != 0 ]; then cat "$tmp/error" >&2; exit 1; fi
else
  systemd-run --user --quiet --wait --pipe "$bin" --daemon --enroll
fi
"#;

const SERVICE: &str = r#"
mkdir -p "$(dirname "$unit")"
if [ "$os" = Darwin ]; then
  cat > "$unit" <<EOF
<plist version="1.0"><dict>
<key>Label</key><string>$label</string>
<key>ProgramArguments</key><array><string>$bin</string><string>--daemon</string></array>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ThrottleInterval</key><integer>30</integer>
</dict></plist>
EOF
  launchctl bootout "$domain/$former.daemon" 2>/dev/null || :
  rm -f "$HOME/Library/LaunchAgents/$former.daemon.plist"
  launchctl bootout "$domain/$label" 2>/dev/null || :
  launchctl bootstrap "$domain" "$unit"
else
  cat > "$unit" <<EOF
[Unit]
Description=Kernel session host
[Service]
ExecStart=%h/.local/share/com.inlucent.kernel/bin/kernel --daemon
Restart=on-failure
RestartSec=30
[Install]
WantedBy=default.target
EOF
  systemctl --user disable --now "$former.daemon.service" 2>/dev/null || :
  rm -f "$HOME/.config/systemd/user/$former.daemon.service"
  systemctl --user daemon-reload
  systemctl --user enable "$label.service"
  systemctl --user restart "$label.service"
fi
"#;

fn ssh(ip: &str, user: &str) -> Result<Command, String> {
    let ip = address(ip)?;
    if user.len() > 64
        || user.starts_with('-')
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err("Enter a valid SSH username.".into());
    }
    let mut cmd = Command::new("ssh");
    // ssh may run its own helpers, such as a ProxyCommand from the user's PATH.
    cmd.env("PATH", crate::discovery::search_path());
    cmd.args([
        "-T",
        "-oBatchMode=yes",
        "-oStrictHostKeyChecking=yes",
        "-oConnectTimeout=8",
        "-oClearAllForwardings=yes",
        "-oForwardAgent=no",
    ]);
    if !user.is_empty() {
        cmd.args(["-l", user]);
    }
    cmd.arg(ip.to_string());
    Ok(cmd)
}

async fn remote(mut cmd: Command, script: &str, input: &[u8]) -> Result<String, String> {
    let script = format!("{PRELUDE}\n{script}").replace('\'', "'\\''");
    let mut child = cmd
        .arg(format!("/bin/sh -c '{script}'"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Could not start SSH: {e}"))?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap().take(65536);
    let mut stderr = child.stderr.take().unwrap().take(65536);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let (status, sent, _, _) = tokio::join!(
        child.wait(),
        async move { stdin.write_all(input).await },
        stdout.read_to_end(&mut out),
        stderr.read_to_end(&mut err)
    );
    if !status.map_err(|e| e.to_string())?.success() {
        let detail = String::from_utf8_lossy(&err);
        return Err(format!(
            "SSH setup failed: {}",
            detail.trim().chars().take(800).collect::<String>()
        ));
    }
    sent.map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

async fn install(cmd: Command) -> Result<String, String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let (platform, script, bytes) = match env::consts::OS {
        "macos" => {
            let bundle = exe
                .ancestors()
                .nth(3)
                .filter(|p| p.extension().is_some_and(|ext| ext == "app"))
                .ok_or("Install and open the signed Kernel app before deploying to another Mac.")?;
            let archive = Command::new("/usr/bin/tar")
                .args(["-czf", "-", "-C"])
                .arg(bundle)
                .arg(".")
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|e| e.to_string())?;
            if !archive.status.success() {
                return Err("Could not package the Kernel app.".into());
            }
            ("Darwin", INSTALL_MAC, archive.stdout)
        }
        "linux" => (
            "Linux",
            INSTALL_LINUX,
            tokio::fs::read(exe).await.map_err(|e| e.to_string())?,
        ),
        _ => return Err("Install Kernel directly on the remote computer first.".into()),
    };
    let arch = match (platform, env::consts::ARCH) {
        ("Darwin", "aarch64") => "arm64",
        (_, "aarch64") => "aarch64",
        (_, "x86_64") => "x86_64",
        _ => return Err("Unsupported CPU architecture.".into()),
    };
    remote(cmd, &install_script(platform, arch, script), &bytes).await
}

fn install_script(platform: &str, arch: &str, script: &str) -> String {
    // A managed daemon owns its ACP children directly. Leave its process tree
    // alone, even if it looks idle: a turn could start between a check and a
    // restart. Only explicit enrollment installs and starts the service.
    format!(
        r#"
[ "$(uname -sm)" = "{platform} {arch}" ] || fail 'Install Kernel on a computer with the same OS and CPU architecture.'
{script}
if [ -f "$unit" ]; then
  echo 'Updated Kernel. The login service will use this version the next time it starts.'
else
  echo 'Installed. Connect to enable hosting at login.'
fi"#
    )
}

pub async fn mesh_provision(
    app: AppHandle,
    client: &Client,
    ip: String,
    user: String,
    action: String,
) -> Result<String, String> {
    let cmd = ssh(&ip, user.trim())?;
    timeout(Duration::from_secs(90), async {
        match action.as_str() {
            "check" => {
                let info = remote(cmd, CHECK, &[]).await?;
                let version = app.version;
                Ok(format!("{info}\nLocal Kernel {version}"))
            }
            "install" => install(cmd).await,
            "connect" => {
                let code = super::outgoing(client).await?;
                remote(cmd, &format!("{ENROLL}\n{SERVICE}"), code.as_bytes()).await?;
                let node = client.runtime.lock().await.node.clone().ok_or("Start hosting first.")?;
                for _ in 0..50 {
                    if node.graph.lock().unwrap().routes.contains_key(&ip) {
                        return Ok("Connected. Kernel will host at login.".into());
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Err("Paired, but the machine is not online yet. Check its Kernel service and Tailscale connection.".into())
            }
            _ => Err("Unknown SSH action.".into()),
        }
    }).await.map_err(|_| "SSH setup timed out.".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restricts_ssh_destinations() {
        for user in ["-oProxyCommand=bad", "a@b", "a;id", "a b", "a\nb"] {
            assert!(ssh("100.64.0.1", user).is_err());
        }
        assert!(ssh("127.0.0.1", "me").is_err());
        assert!(ssh("100.64.0.1", "user.name-1").is_ok());
        assert!(ssh("100.64.0.1", "").is_ok());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn ssh_stdin_is_separate_from_shell_arguments() {
        let mut shell = Command::new("/bin/sh");
        shell.arg("-c");
        let input = "'\n$HOME; $(echo unexpected)";
        let output = timeout(
            Duration::from_secs(5),
            remote(shell, "printf '%s' 'received: '; cat", input.as_bytes()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(output, format!("received: {input}"));
    }

    #[cfg(unix)]
    #[test]
    fn valid_remote_scripts() {
        let mac = install_script("Darwin", "arm64", INSTALL_MAC);
        let linux = install_script("Linux", "x86_64", INSTALL_LINUX);
        for script in [&mac, &linux] {
            assert!(!script.contains("launchctl"));
            assert!(!script.contains("systemctl"));
        }
        let enrollment = format!("{ENROLL}\n{SERVICE}");
        for operation in [CHECK, &mac, &linux, &enrollment] {
            assert!(std::process::Command::new("/bin/sh")
                .arg("-nc")
                .arg(format!("{PRELUDE}\n{operation}"))
                .status()
                .unwrap()
                .success());
        }
    }
}

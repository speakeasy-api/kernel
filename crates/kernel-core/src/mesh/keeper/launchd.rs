//! setsid isolates a Unix process group, but macOS Force Quit also targets the
//! app's coalition. Bootstrap an independent, on-demand job for this login.
use super::{HOST_PROTOCOL, PREFIX};
use std::{
    env,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    process::Command,
};

pub(super) fn start() -> io::Result<()> {
    let executable = env::current_exe()?;
    // A job keeps its original executable and PATH. A different build location
    // or updated shell path must not kick an obsolete definition after idle exit.
    let path = crate::discovery::search_path();
    let mut settings = DefaultHasher::new();
    (&executable, &path).hash(&mut settings);
    let label = format!(
        "{}.session-host.{PREFIX}v{HOST_PROTOCOL}.{:x}",
        crate::IDENTIFIER,
        settings.finish()
    );
    let environment = serde_json::json!({"PATH": path.to_string_lossy()});
    // The integration viewer is a separate executable in a private test app.
    #[cfg(debug_assertions)]
    let (label, executable, environment) = if let Some(dir) = crate::test_session_dir() {
        let mut environment = environment;
        environment["KERNEL_TEST_SESSION_DIR"] = serde_json::json!(dir);
        environment["HOME"] = serde_json::json!(env::home_dir());
        let binary = env::var_os("KERNEL_TEST_HOST_BINARY")
            .map(Into::into)
            .unwrap_or(executable);
        let namespace = dir
            .parent()
            .and_then(|p| p.file_name())
            .ok_or(io::ErrorKind::InvalidInput)?;
        (
            format!(
                "{}.test-host.{}",
                crate::IDENTIFIER,
                namespace.to_string_lossy()
            ),
            binary,
            environment,
        )
    } else {
        (label, executable, environment)
    };
    let uid = unsafe { libc::geteuid() };
    let mut domain = format!("gui/{uid}");
    // A headless mesh daemon may have a user domain but no Aqua login.
    if !Command::new("/bin/launchctl")
        .args(["print", &domain])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?
        .success()
    {
        domain = format!("user/{uid}");
    }
    let service = format!("{domain}/{label}");
    // No -k: a concurrent launch must never replace a host with live pipes.
    let kick = || {
        Command::new("/bin/launchctl")
            .args(["kickstart", &service])
            .output()
    };
    if kick()?.status.success() {
        return Ok(());
    }
    // launchd retains the definition until logout. Don't install a login item
    // or use KeepAlive: an empty host should still exit after the idle grace.
    let job = serde_json::json!({
        "Label": label,
        "ProgramArguments": [executable, "--session-host"],
        "EnvironmentVariables": environment,
        "ProcessType": "Interactive",
    });
    let plist = tempfile::Builder::new().suffix(".plist").tempfile()?;
    serde_json::to_writer(plist.as_file(), &job)?;
    let converted = Command::new("/usr/bin/plutil")
        .args(["-convert", "xml1"])
        .arg(plist.path())
        .output()?;
    if !converted.status.success() {
        return Err(io::Error::other(
            "Could not prepare Kernel session host job",
        ));
    }
    let loaded = Command::new("/bin/launchctl")
        .args(["bootstrap", &domain])
        .arg(plist.path())
        .output()?;
    // Another viewer may have won bootstrap. Only the kick result is decisive.
    let started = kick()?;
    if !started.status.success() {
        return Err(io::Error::other(format!(
            "Could not start Kernel session host: {} {}",
            String::from_utf8_lossy(&loaded.stderr).trim(),
            String::from_utf8_lossy(&started.stderr).trim()
        )));
    }
    Ok(())
}

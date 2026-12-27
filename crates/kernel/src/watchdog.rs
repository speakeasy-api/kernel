//! The UI only records a heartbeat. An independent thread can still diagnose a
//! blocked main queue even if neither GPUI nor the service runtime makes progress.
use std::time::Duration;

#[derive(Clone)]
pub(super) struct Watchdog {
    #[cfg(target_os = "macos")]
    state: std::sync::Arc<std::sync::Mutex<mac::Pulse>>,
}

impl Watchdog {
    pub(super) fn start() -> Self {
        Self {
            #[cfg(target_os = "macos")]
            state: mac::start(),
        }
    }

    /// Record the active operation without resetting the stall clock. A force
    /// quit can interrupt symbolication before sample writes the stack trace.
    pub(super) fn activity(&self, name: &'static str) {
        #[cfg(target_os = "macos")]
        if let Ok(mut state) = self.state.lock() {
            state.activity = name;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = name;
    }

    /// Call from both the periodic UI timer and the end of a message batch.
    pub(super) fn beat(&self, depth: usize, batch: Option<Duration>) {
        #[cfg(target_os = "macos")]
        if let Ok(mut state) = self.state.lock() {
            state.beat(depth, batch);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (depth, batch);
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::{
        fs::{self, File, OpenOptions},
        io::{self, Read, Seek, Write},
        os::unix::fs::OpenOptionsExt,
        path::Path,
        process::{self, Command, Stdio},
        sync::{Arc, Mutex, Weak},
        thread,
        time::{Duration, Instant, SystemTime},
    };

    const STALL: Duration = Duration::from_secs(5);
    const MAX_SAMPLE: u64 = 8 * 1024 * 1024;

    #[derive(Clone, Copy)]
    pub(super) struct Pulse {
        last: Instant,
        depth: usize,
        batch: Option<Duration>,
        reported: bool,
        pub(super) activity: &'static str,
    }

    impl Pulse {
        fn new() -> Self {
            Self {
                last: Instant::now(),
                depth: 0,
                batch: None,
                reported: false,
                activity: "startup",
            }
        }

        pub(super) fn beat(&mut self, depth: usize, batch: Option<Duration>) {
            self.last = Instant::now();
            self.depth = depth;
            self.batch = batch.or(self.batch);
            self.reported = false;
            self.activity = "event_loop";
        }

        fn stalled(&mut self, now: Instant, awake_since: Instant) -> Option<Self> {
            if self.reported || now.duration_since(self.last.max(awake_since)) < STALL {
                return None;
            }
            self.reported = true;
            Some(*self)
        }
    }

    pub(super) fn start() -> Arc<Mutex<Pulse>> {
        let state = Arc::new(Mutex::new(Pulse::new()));
        // Dropping the last window task stops the monitor without joining a
        // potentially slow symbolication from the main thread.
        let weak = Arc::downgrade(&state);
        let _ = thread::Builder::new()
            .name("ui-watchdog".into())
            .spawn(move || {
                let mut previous = Instant::now();
                let mut awake_since = previous;
                loop {
                    thread::sleep(Duration::from_secs(1));
                    let now = Instant::now();
                    // If the monitor itself was suspended, give the UI time to wake.
                    if now.duration_since(previous) > Duration::from_secs(2) {
                        awake_since = now;
                    }
                    previous = now;
                    let Some(state) = weak.upgrade() else { break };
                    let stalled = state
                        .lock()
                        .ok()
                        .and_then(|mut pulse| pulse.stalled(now, awake_since));
                    drop(state);
                    if let Some(pulse) = stalled
                        && let Ok(dir) = crate::storage_root()
                        && let Err(error) = capture(&dir, pulse, &weak)
                    {
                        eprintln!("UI watchdog failed to save diagnostics: {error}");
                    }
                }
            });
        state
    }

    fn report(dir: &Path, pulse: Pulse) -> io::Result<File> {
        fs::create_dir_all(dir)?;
        let path = dir.join("ui-hang.txt");
        if let Err(e) = fs::rename(&path, dir.join("ui-hang.previous.txt"))
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        let pid = process::id();
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        writeln!(
            file,
            "unix_ms={} pid={pid} stall_ms={} queue_depth={} last_batch_us={:?}",
            time.as_millis(),
            pulse.last.elapsed().as_millis(),
            pulse.depth,
            pulse.batch.map(|d| d.as_micros())
        )?;
        writeln!(file, "activity={}", pulse.activity)?;
        // SAFETY: the buffer matches RUSAGE_INFO_V2 and is read only on success.
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::uninit();
        unsafe {
            if libc::proc_pid_rusage(pid as _, libc::RUSAGE_INFO_V2, info.as_mut_ptr().cast()) == 0
            {
                let info = info.assume_init();
                writeln!(
                    file,
                    "rss_bytes={} footprint_bytes={}",
                    info.ri_resident_size, info.ri_phys_footprint
                )?;
            }
        }
        Ok(file)
    }

    fn capture(dir: &Path, pulse: Pulse, state: &Weak<Mutex<Pulse>>) -> io::Result<()> {
        let mut file = report(dir, pulse)?;
        if let Err(error) = sample(dir, &mut file, state) {
            writeln!(file, "sample failed: {error}")?;
        }
        Ok(())
    }

    fn sample(dir: &Path, file: &mut File, state: &Weak<Mutex<Pulse>>) -> io::Result<()> {
        // Keep the metrics even if macOS denies sampling. An anonymous output
        // file cannot leave orphaned samples behind after a force quit.
        let mut sample = tempfile::tempfile_in(dir)?;
        let mut child = Command::new("/usr/bin/sample")
            .arg(process::id().to_string())
            .args(["2", "5", "-mayDie", "-file", "/dev/stdout"])
            .stdin(Stdio::null())
            .stdout(sample.try_clone()?)
            .stderr(Stdio::null())
            .spawn()?;
        let start = Instant::now();
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                writeln!(file, "sample: {status}")?;
                sample.rewind()?;
                io::copy(&mut sample.take(MAX_SAMPLE), file)?;
                return Ok(());
            }
            if state.strong_count() == 0 || start.elapsed() >= Duration::from_secs(15) {
                let _ = child.kill();
                let _ = child.wait();
                return writeln!(file, "sample cancelled or timed out");
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn reports_once_per_stall_and_allows_wake_grace() {
        let mut pulse = Pulse::new();
        let wake = pulse.last + STALL;
        assert!(pulse.stalled(wake, wake).is_none());
        assert!(pulse.stalled(wake + STALL, wake).is_some());
        assert!(pulse.stalled(wake + STALL * 2, wake).is_none());
        pulse.beat(12, Some(Duration::from_millis(7)));
        pulse.beat(25, None);
        let next = pulse.stalled(pulse.last + STALL, pulse.last).unwrap();
        assert_eq!(next.depth, 25);
        assert_eq!(next.batch, Some(Duration::from_millis(7)));
    }

    #[test]
    fn retains_only_the_last_two_reports() {
        let dir = tempfile::tempdir().unwrap();
        for depth in 1..=3 {
            report(
                dir.path(),
                Pulse {
                    depth,
                    activity: "trim_inactive",
                    ..Pulse::new()
                },
            )
            .unwrap();
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        let read = |name| fs::read_to_string(dir.path().join(name)).unwrap();
        assert!(read("ui-hang.txt").contains("queue_depth=3"));
        assert!(read("ui-hang.txt").contains("activity=trim_inactive"));
        assert!(read("ui-hang.previous.txt").contains("queue_depth=2"));
    }
}

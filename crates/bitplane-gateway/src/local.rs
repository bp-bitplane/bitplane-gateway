//! Local instances (gateway ADR 0040): daemons on this machine the gateway
//! starts as `serve --instance <id> --exclusive --lifeline-fd 3 --ready-fd 4`
//! and bridges through `stdio --no-start`. Closing the lifeline, by exiting
//! or crashing, stops them with restore. A restart (gateway ADR 0040) is
//! `shutdown --restore` and a start of the same version, or of the
//! gateway's for an update.

use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use bitplane_protocol::gateway::HostErrorPhase;
use bitplane_protocol::subcommand::{StatusLine, VersionLine};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, watch};

use crate::hosts::Hosts;

pub const DAEMON_BINARY: &str = "bitplane-sessiond";

/// `serve --exclusive`'s exit code when another daemon of the instance runs.
const OWNED_EXIT: i32 = 4;

/// How long a started daemon may take to bind its socket.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a restart's `shutdown --restore` may take; the daemon is never
/// killed after it.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a host is in `error`.
pub type HostError = (HostErrorPhase, String);

/// A restart's outcome, `None` while it runs.
pub type RestartDone = watch::Receiver<Option<Result<(), HostError>>>;

/// The embedded daemon, unpacked once into `<install>/<version>/`.
pub struct Install {
    install: PathBuf,
    version: &'static str,
    payload: &'static [u8],
    installing: Mutex<()>,
}

/// One `transport = "local"` host.
pub struct LocalInstance {
    id: String,
    /// The `BITPLANE_HOME_DIR` of every sessiond process run for it.
    home: PathBuf,
    log: PathBuf,
    running: Mutex<Option<Running>>,
    /// Bumped by every restart, while it holds `running`; a bridge opened
    /// under an older value belongs to a stopped daemon.
    generation: watch::Sender<u64>,
    pending_restart: std::sync::Mutex<Option<PendingRestart>>,
}

/// A daemon this gateway started; dropping it closes the lifeline.
struct Running {
    child: Child,
    binary: PathBuf,
    version: String,
    _lifeline: std::io::PipeWriter,
}

/// The restart every request for the host joins while it runs.
struct PendingRestart {
    update: bool,
    /// Past the shutdown: an update joining now no longer changes the
    /// version started.
    starting: bool,
    resolve: watch::Sender<Option<Result<(), HostError>>>,
}

/// A bridge's upstream: `generation` is the instance's when it opened.
pub struct Bridge {
    pub child: Child,
    pub generation: u64,
}

impl Install {
    pub fn new(install: PathBuf, version: &'static str, payload: &'static [u8]) -> Self {
        Self {
            install,
            version,
            payload,
            installing: Mutex::new(()),
        }
    }

    pub fn binary(&self) -> PathBuf {
        self.install.join(self.version).join(DAEMON_BINARY)
    }

    /// Unpacks the embedded daemon when this version's binary is missing and
    /// checks it with `version`. The error is the install phase's message.
    pub async fn ensure_installed(&self) -> Result<PathBuf, String> {
        let binary = self.binary();
        if binary.exists() {
            return Ok(binary);
        }
        let _installing = self.installing.lock().await;
        if binary.exists() {
            return Ok(binary);
        }
        if self.payload.is_empty() {
            return Err("this bpg-server build embeds no daemon".into());
        }
        tracing::info!(binary = %binary.display(), "unpacking the embedded daemon");
        unpack(&binary, self.payload)
            .await
            .map_err(|error| format!("could not unpack {}: {error}", binary.display()))?;
        if let Err(error) = check(&binary, self.version).await {
            let _ = tokio::fs::remove_file(&binary).await;
            return Err(error);
        }
        Ok(binary)
    }
}

impl LocalInstance {
    pub fn new(id: String, home: PathBuf, log: PathBuf) -> Self {
        Self {
            id,
            home,
            log,
            running: Mutex::new(None),
            generation: watch::Sender::new(0),
            pending_restart: std::sync::Mutex::new(None),
        }
    }

    /// Starts the instance unless the daemon this gateway started still
    /// runs, then opens a `stdio --no-start` bridge to it, killed when
    /// dropped. One running outside the gateway is `owned` and left alone.
    pub async fn bridge(&self, install: &Install) -> Result<Bridge, HostError> {
        let mut running = self.running.lock().await;
        let binary = &self.ensure_started(&mut running, install).await?.binary;
        let child = self
            .command(binary)
            .args(["stdio", "--no-start"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                (
                    HostErrorPhase::Bridge,
                    format!("could not run {}: {error}", binary.display()),
                )
            })?;
        Ok(Bridge {
            child,
            generation: *self.generation.borrow(),
        })
    }

    /// Starts the instance unless the daemon this gateway started still
    /// runs.
    pub async fn ensure_running(&self, install: &Install) -> Result<(), HostError> {
        let mut running = self.running.lock().await;
        self.ensure_started(&mut running, install).await.map(drop)
    }

    /// Changes once per restart; compare with [`Bridge::generation`].
    pub fn generations(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    /// The outcome of the running restart, joined, and whether the caller
    /// must run it with [`LocalInstance::restart`]. An update joining a
    /// restart that is still shutting down makes it an update.
    pub fn join_restart(&self, update: bool) -> (RestartDone, bool) {
        let mut pending = self.pending_restart.lock().unwrap();
        if let Some(pending) = pending.as_mut() {
            pending.update |= update && !pending.starting;
            return (pending.resolve.subscribe(), false);
        }
        let (resolve, done) = watch::channel(None);
        *pending = Some(PendingRestart {
            update,
            starting: false,
            resolve,
        });
        (done, true)
    }

    /// Stops the daemon with restore and starts it again: the same version,
    /// or the gateway's on an update when the running one is older. Holds
    /// `running` throughout, so new bridges wait for the new daemon.
    pub async fn restart(&self, install: &Install, hosts: &Hosts, shutdown_timeout: Duration) {
        tracing::info!(host = %self.id, "restarting the local daemon");
        hosts.restarting(&self.id);
        let result = self.stop_and_start(install, shutdown_timeout).await;
        match &result {
            Ok(()) => hosts.restarted(&self.id),
            Err((phase, message)) => {
                tracing::warn!(host = %self.id, %message, "the restart failed");
                hosts.restart_failed(&self.id, *phase, message.clone());
            }
        }
        // Under the lock: a request from now on starts the next restart.
        if let Some(pending) = self.pending_restart.lock().unwrap().take() {
            pending.resolve.send_replace(Some(result));
        }
    }

    /// Whether the daemon this gateway started still runs.
    pub async fn is_running(&self) -> bool {
        let mut running = self.running.lock().await;
        running
            .as_mut()
            .is_some_and(|current| matches!(current.child.try_wait(), Ok(None)))
    }

    /// The running daemon's `status`; `None` when none answers.
    pub async fn status(&self, binary: &Path) -> Option<StatusLine> {
        let output = self
            .command(binary)
            .arg("status")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .await
            .ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice(&output.stdout).ok()
    }

    async fn ensure_started<'a>(
        &self,
        running: &'a mut Option<Running>,
        install: &Install,
    ) -> Result<&'a Running, HostError> {
        if let Some(current) = running.as_mut()
            && let status @ (Ok(Some(_)) | Err(_)) = current.child.try_wait()
        {
            tracing::warn!(host = %self.id, ?status, "the local daemon exited; starting it again");
            *running = None;
        }
        if running.is_none() {
            let binary = install
                .ensure_installed()
                .await
                .map_err(|message| (HostErrorPhase::Install, message))?;
            *running = Some(self.start(&binary, install.version).await?);
        }
        Ok(running.as_ref().expect("started above"))
    }

    async fn stop_and_start(
        &self,
        install: &Install,
        shutdown_timeout: Duration,
    ) -> Result<(), HostError> {
        let mut running = self.running.lock().await;
        self.generation.send_modify(|generation| *generation += 1);
        let mut previous = None;
        if let Some(mut current) = running.take() {
            if matches!(current.child.try_wait(), Ok(None)) {
                if let Err(message) = self.shutdown(&current.binary, shutdown_timeout).await {
                    *running = Some(current);
                    return Err((HostErrorPhase::Shutdown, message));
                }
                let _ = tokio::time::timeout(Duration::from_secs(5), current.child.wait()).await;
            }
            previous = Some((current.binary, current.version));
        }
        let update = {
            let mut pending = self.pending_restart.lock().unwrap();
            let pending = pending.as_mut().expect("a restart is pending");
            pending.starting = true;
            pending.update
        };
        let (binary, version) = match previous {
            Some((binary, version))
                if !(update && is_older(&version, install.version)) && binary.exists() =>
            {
                (binary, version)
            }
            _ => {
                let binary = install
                    .ensure_installed()
                    .await
                    .map_err(|message| (HostErrorPhase::Install, message))?;
                (binary, install.version.to_string())
            }
        };
        *running = Some(self.start(&binary, &version).await?);
        Ok(())
    }

    /// `shutdown --restore` with the running version's binary; the error is
    /// the shutdown phase's message.
    async fn shutdown(&self, binary: &Path, timeout: Duration) -> Result<(), String> {
        let log =
            open_log(&self.log).map_err(|error| format!("{}: {error}", self.log.display()))?;
        let status = self
            .command(binary)
            .args(["shutdown", "--restore"])
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|error| error.to_string())?)
            .stderr(log)
            .kill_on_drop(true)
            .status();
        match tokio::time::timeout(timeout, status).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => Err(format!(
                "the daemon's shutdown failed ({status}); it keeps running; see {}",
                self.log.display()
            )),
            Ok(Err(error)) => Err(format!("could not run {}: {error}", binary.display())),
            Err(_) => Err(format!(
                "the daemon did not shut down within {}s; it keeps running",
                timeout.as_secs()
            )),
        }
    }

    async fn start(&self, binary: &Path, version: &str) -> Result<Running, HostError> {
        let failed = |message: String| (HostErrorPhase::Bridge, message);
        let (lifeline_read, lifeline) = std::io::pipe()
            .map_err(|error| failed(format!("could not open the lifeline: {error}")))?;
        let (mut ready, ready_write) = std::io::pipe()
            .map_err(|error| failed(format!("could not open the ready pipe: {error}")))?;
        let log = open_log(&self.log)
            .map_err(|error| failed(format!("{}: {error}", self.log.display())))?;
        let mut command = self.command(binary);
        command
            .args([
                "serve",
                "--exclusive",
                "--lifeline-fd",
                "3",
                "--ready-fd",
                "4",
            ])
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|error| failed(error.to_string()))?)
            .stderr(log);
        let fds = [lifeline_read.as_raw_fd(), ready_write.as_raw_fd()];
        // SAFETY: fcntl, dup2 and setsid are async-signal-safe and touch no
        // parent state; the daemon gets the lifeline as fd 3, the ready pipe
        // as fd 4, and no terminal.
        unsafe {
            command.pre_exec(move || {
                // Moved above 4 first, so neither dup2 clobbers the other fd.
                let high = fds.map(|fd| libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10));
                if high.contains(&-1)
                    || libc::dup2(high[0], 3) == -1
                    || libc::dup2(high[1], 4) == -1
                    || libc::setsid() == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        tracing::info!(host = %self.id, home = %self.home.display(), "starting the local daemon");
        let mut child = command
            .spawn()
            .map_err(|error| failed(format!("could not run {}: {error}", binary.display())))?;
        drop(lifeline_read);
        drop(ready_write);

        let signalled = tokio::time::timeout(
            START_TIMEOUT,
            tokio::task::spawn_blocking(move || {
                let mut byte = [0u8; 1];
                matches!(std::io::Read::read(&mut ready, &mut byte), Ok(1))
            }),
        )
        .await;
        match signalled {
            Ok(Ok(true)) => Ok(Running {
                child,
                binary: binary.to_path_buf(),
                version: version.to_string(),
                _lifeline: lifeline,
            }),
            Ok(_) => {
                let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
                match status {
                    Ok(Ok(status)) if status.code() == Some(OWNED_EXIT) => Err((
                        HostErrorPhase::Owned,
                        format!(
                            "instance {} is already running outside this gateway; it is left alone",
                            self.id
                        ),
                    )),
                    Ok(Ok(status)) => Err(failed(format!(
                        "the daemon exited while starting ({status}); see {}",
                        self.log.display()
                    ))),
                    _ => Err(failed(format!(
                        "the daemon closed its ready pipe without starting; see {}",
                        self.log.display()
                    ))),
                }
            }
            Err(_) => Err(failed(format!(
                "the daemon did not start within {}s; see {}",
                START_TIMEOUT.as_secs(),
                self.log.display()
            ))),
        }
    }

    fn command(&self, binary: &Path) -> Command {
        let mut command = Command::new(binary);
        command
            .args(["--instance", &self.id])
            .env("BITPLANE_HOME_DIR", &self.home);
        command
    }
}

/// Whether release version `a` is older than `b`; unparsable versions
/// never are.
fn is_older(a: &str, b: &str) -> bool {
    let key = |version: &str| -> Option<Vec<u64>> {
        let core = version.split(['-', '+']).next()?;
        core.split('.').map(|part| part.parse().ok()).collect()
    };
    matches!((key(a), key(b)), (Some(a), Some(b)) if a < b)
}

fn open_log(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

/// Written next to its final path and renamed, so a racing gateway never
/// runs a half-written binary.
async fn unpack(binary: &Path, payload: &[u8]) -> std::io::Result<()> {
    let dir = binary.parent().expect("the binary is in a version dir");
    tokio::fs::create_dir_all(dir).await?;
    let partial = dir.join(format!(".{DAEMON_BINARY}.{}", std::process::id()));
    tokio::fs::write(&partial, payload).await?;
    tokio::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o755)).await?;
    tokio::fs::rename(&partial, binary).await
}

async fn check(binary: &Path, version: &str) -> Result<(), String> {
    let output = Command::new(binary)
        .arg("version")
        .output()
        .await
        .map_err(|error| format!("could not run {} version: {error}", binary.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    tracing::info!(line = %stdout.trim(), "checked the local daemon");
    if !output.status.success() {
        return Err(format!(
            "{} version failed: {}",
            binary.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    match serde_json::from_str::<VersionLine>(&stdout) {
        Ok(line) if line.version == version => Ok(()),
        Ok(line) => Err(format!(
            "{} reports version {}, expected {version}",
            binary.display(),
            line.version
        )),
        Err(_) => Err(format!(
            "{} version printed no version: {}",
            binary.display(),
            stdout.trim()
        )),
    }
}

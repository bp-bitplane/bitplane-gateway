//! The gateway's WebSocket surface under test: a real `bpg-server` with a
//! temporary home and `config.toml`, driven over `/ws` and `/ws/hosts/<id>`.
//! Its local instances run the embedded `bitplane-sessiond`.
#![allow(dead_code)]

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub const GATEWAY_EXE: &str = env!("CARGO_BIN_EXE_bpg-server");
pub const DAEMON_VERSION: &str = env!("BPG_DAEMON_VERSION");
const TIMEOUT: Duration = Duration::from_secs(15);

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A host's worth of temp dirs: `HOME` (also `BITPLANE_HOME_DIR`) and a
/// short runtime dir, for the daemons' Unix sockets.
pub struct HostDirs {
    pub home: PathBuf,
    pub runtime: PathBuf,
    _home: tempfile::TempDir,
    _runtime: tempfile::TempDir,
}

/// A daemon the user runs; stopped with SIGTERM when dropped.
pub struct UserDaemon(Child);

impl Drop for UserDaemon {
    fn drop(&mut self) {
        if let Some(pid) = self.0.id() {
            // SAFETY: kill has no memory effects; the pid is this test's child.
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
    }
}

pub struct GatewayBuilder {
    config: Option<String>,
    args: Vec<String>,
    envs: Vec<(String, String)>,
    listen: Option<String>,
}

pub struct Gateway {
    child: Child,
    pub address: String,
    pub log: PathBuf,
}

/// A WebSocket client speaking JSON-RPC text and raw binary frames.
pub struct Connection {
    ws: Ws,
    next_id: i64,
    /// Messages read while waiting for something else.
    queued: Vec<Message>,
}

impl HostDirs {
    pub fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let runtime = tempfile::Builder::new()
            .prefix("bpg")
            .tempdir_in("/tmp")
            .unwrap();
        Self {
            home: home.path().to_path_buf(),
            runtime: runtime.path().to_path_buf(),
            _home: home,
            _runtime: runtime,
        }
    }

    /// Every path in it is a temp dir, so nothing reaches the user's own
    /// daemons, the M1 sidecar's XDG state included.
    pub fn env(&self) -> Vec<(String, String)> {
        let home = self.home.display().to_string();
        let runtime = self.runtime.display().to_string();
        vec![
            ("HOME".into(), home.clone()),
            ("XDG_STATE_HOME".into(), format!("{home}/.local/state")),
            ("XDG_RUNTIME_DIR".into(), runtime.clone()),
            ("TMPDIR".into(), runtime),
            (
                "PATH".into(),
                format!("{}:/usr/bin:/bin", self.stub_bin().display()),
            ),
            ("SHELL".into(), "/bin/sh".into()),
        ]
    }

    /// First on every process's `PATH`: the stub `ssh` and the server's
    /// daemon live here.
    pub fn stub_bin(&self) -> PathBuf {
        self.home.join("stub-bin")
    }

    /// An `ssh` that logs its arguments and runs the remote command here.
    /// Destination `unreachable` fails as ssh does; `noisy` fails with a
    /// long message.
    pub fn install_ssh_stub(&self) {
        let script = format!(
            r#"#!/bin/sh
for arg in "$@"; do printf '%s\n' "$arg" >> '{log}'; done
printf -- '--\n' >> '{log}'
eval "destination=\${{$(($# - 1))}}"
eval "command=\${{$#}}"
case "$destination" in
unreachable)
  echo "ssh: Could not resolve hostname unreachable: nodename nor servname provided, or not known" >&2
  exit 255 ;;
noisy)
  i=0; message=""
  while [ $i -lt 20 ]; do message="${{message}}Permission denied (publickey). "; i=$((i + 1)); done
  echo "$message" >&2
  exit 255 ;;
esac
exec /bin/sh -c "$command"
"#,
            log = self.ssh_log().display()
        );
        write_executable(&self.stub_bin().join("ssh"), script.as_bytes());
    }

    /// Every `ssh` run so far, as its argument list.
    pub fn ssh_runs(&self) -> Vec<Vec<String>> {
        let text = std::fs::read_to_string(self.ssh_log()).unwrap_or_default();
        let mut runs = Vec::new();
        let mut run = Vec::new();
        for line in text.lines() {
            if line == "--" {
                runs.push(std::mem::take(&mut run));
            } else {
                run.push(line.to_string());
            }
        }
        runs
    }

    fn ssh_log(&self) -> PathBuf {
        self.home.join("ssh-args.log")
    }

    /// The daemon a user installed on the "server", on `PATH` as
    /// `bitplane-sessiond`. Written once: macOS kills a binary rewritten in
    /// place while it runs.
    pub fn install_server_daemon(&self) -> PathBuf {
        let binary = self.stub_bin().join("bitplane-sessiond");
        if !binary.exists() {
            write_executable(&binary, bitplane_gateway::DAEMON_PAYLOAD);
        }
        binary
    }

    /// `serve --instance <instance>` started by hand, as on a server; waits
    /// until it accepts connections; it takes its lock earlier.
    pub async fn start_user_daemon(&self, instance: &str) -> UserDaemon {
        let before = self.accepting_daemons();
        let child = Command::new(self.install_server_daemon())
            .args(["--instance", instance, "serve"])
            .env_clear()
            .envs(self.env())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while self.accepting_daemons() == before {
            assert!(Instant::now() < deadline, "the user's daemon did not start");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        UserDaemon(child)
    }

    pub fn config_file(&self) -> PathBuf {
        self.home.join(".bitplane/gateway/config.toml")
    }

    /// Where the gateway unpacks its local instances' daemon.
    pub fn local_binary(&self) -> PathBuf {
        self.home
            .join(".bitplane/bin")
            .join(DAEMON_VERSION)
            .join("bitplane-sessiond")
    }

    /// The state dir of `instance`'s daemon under `home`.
    pub fn instance_state(home: &Path, instance: &str) -> PathBuf {
        home.join(".bitplane/sessiond")
            .join(instance)
            .join(DAEMON_VERSION)
    }

    /// The pidfiles of every daemon under this runtime dir.
    pub fn daemon_pidfiles(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(self.runtime.join("bitplane/sessiond")) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("sessiond.pid"))
            .filter(|pidfile| pidfile.exists())
            .collect()
    }

    /// How many daemons under this runtime dir hold their lock.
    pub fn running_daemons(&self) -> usize {
        self.daemon_pidfiles()
            .iter()
            .filter(|pidfile| locked(pidfile))
            .count()
    }

    /// How many daemons under this runtime dir accept connections.
    fn accepting_daemons(&self) -> usize {
        self.daemon_pidfiles()
            .iter()
            .filter(|pidfile| UnixStream::connect(pidfile.with_file_name("sessiond.sock")).is_ok())
            .count()
    }

    /// Waits until no daemon under this runtime dir holds its lock.
    pub async fn wait_for_no_daemons(&self) {
        let deadline = Instant::now() + TIMEOUT;
        while self.running_daemons() > 0 {
            assert!(Instant::now() < deadline, "a daemon is still running");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn gateway(&self) -> GatewayBuilder {
        GatewayBuilder {
            config: None,
            args: Vec::new(),
            envs: Vec::new(),
            listen: Some("127.0.0.1:0".into()),
        }
    }
}

impl Drop for HostDirs {
    /// Stops any daemon still running under this test's own runtime dir,
    /// through its pidfile.
    fn drop(&mut self) {
        for pidfile in self.daemon_pidfiles() {
            let Ok(text) = std::fs::read_to_string(&pidfile) else {
                continue;
            };
            let Ok(pid) = text.trim().parse::<i32>() else {
                continue;
            };
            if !locked(&pidfile) {
                continue;
            }
            // SAFETY: kill has no memory effects; the lock proves the pid is live.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(5);
            while locked(&pidfile) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

impl GatewayBuilder {
    pub fn config(mut self, toml: &str) -> Self {
        self.config = Some(toml.into());
        self
    }

    pub fn arg(mut self, arg: &str) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn env(mut self, name: &str, value: &str) -> Self {
        self.envs.push((name.into(), value.into()));
        self
    }

    /// Leaves out `--listen`, so `config.toml` decides.
    pub fn no_listen_flag(mut self) -> Self {
        self.listen = None;
        self
    }

    /// A gateway that must exit at startup: its exit code and stderr.
    pub async fn start_failing(self, dirs: &HostDirs) -> (Option<i32>, String) {
        let output = tokio::time::timeout(TIMEOUT, self.command(dirs).output())
            .await
            .expect("bpg-server exited in time")
            .unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    fn command(&self, dirs: &HostDirs) -> Command {
        if let Some(config) = &self.config {
            let path = dirs.config_file();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, config).unwrap();
        }
        let mut command = Command::new(GATEWAY_EXE);
        if let Some(listen) = &self.listen {
            command.args(["--listen", listen]);
        }
        command
            .args(&self.args)
            .env_clear()
            .envs(dirs.env())
            .envs(self.envs.iter().cloned())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    pub async fn start(self, dirs: &HostDirs) -> Gateway {
        self.try_start(dirs)
            .await
            .unwrap_or_else(|log| panic!("bpg-server exited:\n{log}"))
    }

    /// [`Self::start`], with the log of a gateway that exited before listening.
    pub async fn try_start(self, dirs: &HostDirs) -> Result<Gateway, String> {
        let mut child = self.command(dirs).spawn().unwrap();
        let log = dirs.home.join("bpg-server.log");
        let mut lines = tokio::io::BufReader::new(child.stderr.take().unwrap()).lines();
        let mut file = tokio::fs::File::create(&log).await.unwrap();
        let address = tokio::time::timeout(TIMEOUT, async {
            while let Some(line) = lines.next_line().await.unwrap() {
                file.write_all(format!("{line}\n").as_bytes())
                    .await
                    .unwrap();
                // tokio's File writes in the background; log() reads the file at any time.
                file.flush().await.unwrap();
                if let Some(rest) = line.split("listening on ").nth(1) {
                    return Ok(rest.split_whitespace().next().unwrap().to_string());
                }
            }
            Err(std::fs::read_to_string(&log).unwrap())
        })
        .await
        .expect("bpg-server listened in time")?;
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = file.write_all(format!("{line}\n").as_bytes()).await;
                let _ = file.flush().await;
            }
        });
        Ok(Gateway {
            child,
            address,
            log,
        })
    }
}

impl Gateway {
    pub fn url(&self, path: &str) -> String {
        format!("ws://{}{path}", self.address)
    }

    /// A gateway connection, `gateway.hello` already answered.
    pub async fn gateway_connection(&self) -> Connection {
        let mut connection = self.connect("/ws").await.unwrap();
        let reply = connection.gateway_hello(1, 1).await;
        assert!(reply.get("result").is_some(), "{reply}");
        connection
    }

    pub async fn connect(&self, path: &str) -> Result<Connection, tungstenite::Error> {
        Connection::open(self.url(path).into_client_request().unwrap()).await
    }

    pub async fn connect_with_origin(
        &self,
        path: &str,
        origin: &str,
    ) -> Result<Connection, tungstenite::Error> {
        let mut request = self.url(path).into_client_request().unwrap();
        request
            .headers_mut()
            .insert("Origin", origin.parse().unwrap());
        Connection::open(request).await
    }

    /// A host connection with the daemon `hello` answered.
    pub async fn host(&self, id: &str) -> (Connection, Value) {
        let mut connection = self.connect(&format!("/ws/hosts/{id}")).await.unwrap();
        let hello = connection.hello().await;
        assert!(hello.get("result").is_some(), "{hello}");
        (connection, hello["result"].clone())
    }

    pub fn pid(&self) -> i32 {
        self.child.id().unwrap() as i32
    }

    /// CPU time used so far; `ps` on Linux rounds it down to whole seconds.
    pub async fn cpu_time(&self) -> Duration {
        let output = Command::new("ps")
            .args(["-o", "time=", "-p", &self.pid().to_string()])
            .output()
            .await
            .unwrap();
        let time = String::from_utf8(output.stdout).unwrap();
        let seconds = time.trim().split(':').fold(0.0, |total, part| {
            total * 60.0
                + part
                    .parse::<f64>()
                    .unwrap_or_else(|_| panic!("ps: {time:?}"))
        });
        Duration::from_secs_f64(seconds)
    }

    pub async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }

    /// Waits for the gateway to exit on its own.
    pub async fn exited_within(&mut self, within: Duration) -> bool {
        tokio::time::timeout(within, self.child.wait())
            .await
            .is_ok()
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Connection {
    async fn open(
        request: tungstenite::handshake::client::Request,
    ) -> Result<Self, tungstenite::Error> {
        let (ws, _) = tokio_tungstenite::connect_async(request).await?;
        Ok(Self {
            ws,
            next_id: 1,
            queued: Vec::new(),
        })
    }

    pub async fn gateway_hello(&mut self, min: u32, max: u32) -> Value {
        self.call(
            "gateway.hello",
            json!({
                "protocolVersion": max,
                "minProtocolVersion": min,
                "client": { "name": "harness", "version": "0" },
            }),
        )
        .await
    }

    pub async fn hello(&mut self) -> Value {
        self.call(
            "hello",
            json!({
                "protocolVersion": bitplane_protocol::PROTOCOL_VERSION,
                "minProtocolVersion": bitplane_protocol::MIN_PROTOCOL_VERSION,
                "client": { "name": "harness", "version": "0" },
            }),
        )
        .await
    }

    /// Sends a request and returns its whole response.
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send_request(method, params).await;
        self.response(id).await
    }

    /// The result of a request that must succeed.
    pub async fn result(&mut self, method: &str, params: Value) -> Value {
        let reply = self.call(method, params).await;
        assert!(reply.get("result").is_some(), "{method}: {reply}");
        reply["result"].clone()
    }

    pub async fn send_request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.send_text(&request.to_string()).await;
        id
    }

    pub async fn send_text(&mut self, text: &str) {
        self.ws.send(Message::text(text)).await.unwrap();
    }

    pub async fn send_binary(&mut self, bytes: Vec<u8>) {
        self.ws.send(Message::binary(bytes)).await.unwrap();
    }

    pub async fn response(&mut self, id: i64) -> Value {
        self.take(|message| match message {
            Message::Text(text) => {
                let value: Value = serde_json::from_str(text).ok()?;
                (value["id"] == json!(id)).then_some(value)
            }
            _ => None,
        })
        .await
    }

    /// The next notification named `method`.
    pub async fn event(&mut self, method: &str) -> Value {
        self.take(|message| match message {
            Message::Text(text) => {
                let value: Value = serde_json::from_str(text).ok()?;
                (value["method"] == method).then(|| value["params"].clone())
            }
            _ => None,
        })
        .await
    }

    /// The next binary message, as `u8 kind · body`.
    pub async fn binary(&mut self) -> Vec<u8> {
        self.take(|message| match message {
            Message::Binary(bytes) => Some(bytes.to_vec()),
            _ => None,
        })
        .await
    }

    /// The close code and reason, once the server closes.
    pub async fn closed(&mut self) -> (u16, String) {
        tokio::time::timeout(TIMEOUT, async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Close(frame))) => {
                        let frame = frame.expect("a close frame with a code");
                        return (u16::from(frame.code), frame.reason.to_string());
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => panic!("connection failed before closing: {error}"),
                    None => panic!("connection dropped without a close frame"),
                }
            }
        })
        .await
        .expect("closed in time")
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }

    async fn take<T>(&mut self, mut want: impl FnMut(&Message) -> Option<T>) -> T {
        if let Some(index) = self
            .queued
            .iter()
            .position(|message| want(message).is_some())
        {
            let message = self.queued.remove(index);
            return want(&message).unwrap();
        }
        tokio::time::timeout(TIMEOUT, async {
            loop {
                match self.ws.next().await {
                    Some(Ok(message)) => {
                        if let Some(found) = want(&message) {
                            return found;
                        }
                        if let Message::Close(frame) = &message {
                            panic!("closed while waiting: {frame:?}");
                        }
                        self.queued.push(message);
                    }
                    other => panic!("connection ended while waiting: {other:?}"),
                }
            }
        })
        .await
        .expect("message arrived in time")
    }
}

/// Watches `gateway.hosts.watch` until host `id` reaches `state`.
pub async fn wait_for_host(watcher: &mut Connection, id: &str, state: &str) -> Value {
    loop {
        let event = watcher.event("gateway.hosts.changed").await;
        let host = host_in(&event, id);
        if host["status"]["state"] == state {
            return host;
        }
    }
}

pub async fn wait_for_local(watcher: &mut Connection, state: &str) -> Value {
    wait_for_host(watcher, "local", state).await
}

pub fn host_in(hosts: &Value, id: &str) -> Value {
    hosts["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("{id} is not listed: {hosts}"))
}

pub fn local_host(hosts: &Value) -> Value {
    host_in(hosts, "local")
}

pub fn http_status(error: &tungstenite::Error) -> Option<u16> {
    match error {
        tungstenite::Error::Http(response) => Some(response.status().as_u16()),
        _ => None,
    }
}

pub fn close_code(code: u16) -> CloseCode {
    CloseCode::from(code)
}

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

pub fn locked(pidfile: &Path) -> bool {
    let Ok(file) = std::fs::File::open(pidfile) else {
        return false;
    };
    use std::os::fd::AsRawFd;
    // SAFETY: flock on an fd this function owns.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) != 0 }
}

/// Copied into place by a child process: a write fd open here could leak into
/// another test's fork, and Linux refuses to run a file open for writing.
fn write_executable(path: &Path, contents: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(source.path(), contents).unwrap();
    let status = std::process::Command::new("cp")
        .args([source.path(), path])
        .status()
        .unwrap();
    assert!(status.success(), "cp to {} failed", path.display());
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

//! A host connection (`/ws/hosts/<id>`): one daemon connection, relayed at
//! the byte level. WS text ↔ JSON frame, WS binary ↔ bare frame; the JSON is
//! never parsed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use bitplane_protocol::frame::MAX_FRAME_LEN;
use bitplane_protocol::gateway::{HostErrorPhase, close as codes};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStderr};

use crate::gateway_connection::close;
use crate::local::HostError;
use crate::server::Gateway;
use crate::ssh::{SSH_FAILED_EXIT, SshHost};

/// How much of the bridge's stderr is kept for a failure's message.
const STDERR_TAIL: usize = 16;

pub async fn serve(socket: WebSocket, id: String, gateway: Arc<Gateway>) {
    let _client = gateway.activity.enter();
    let mut attempt = gateway.hosts.attempt(&id);
    let (mut sink, mut stream) = socket.split();
    let mut shutdown = gateway.shutdown.clone();

    // The upgrade is already accepted: the client's frames wait here until
    // the upstream is live.
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let ssh = gateway.ssh_hosts.get(&id).cloned();
    let open = open_upstream(&gateway, &id, ssh.as_ref());
    tokio::pin!(open);
    let (mut child, generation) = loop {
        tokio::select! {
            opened = &mut open => match opened {
                Ok(opened) => break opened,
                Err((phase, message)) => {
                    tracing::warn!(host = %id, %message, "could not open the upstream");
                    attempt.failed(phase, message.clone());
                    let _ = sink.send(close(codes::CONNECT_FAILED, &message)).await;
                    return;
                }
            },
            message = stream.next() => match message.and_then(Result::ok) {
                Some(Message::Close(_)) | None => return,
                Some(message) => {
                    if let Some(envelope) = to_envelope(message) {
                        pending.push(envelope);
                    }
                }
            },
            () = crate::server::stopped(&mut shutdown) => {
                let _ = sink.send(close(codes::GATEWAY_SHUTTING_DOWN, "gateway shutting down")).await;
                return;
            }
        }
    };

    // Only a local instance restarts; elsewhere this never changes.
    let mut generations = gateway
        .instances
        .get(&id)
        .map(|instance| instance.generations())
        .unwrap_or_else(|| tokio::sync::watch::channel(generation).1);
    let restarted =
        |generations: &tokio::sync::watch::Receiver<u64>| *generations.borrow() != generation;
    let mut stdin = child.stdin.take().expect("piped");
    let mut stdout = child.stdout.take().expect("piped");
    let tail = Arc::new(Mutex::new(Vec::new()));
    let stderr = tokio::spawn(log_stderr(
        child.stderr.take().expect("piped"),
        gateway.host_log(&id),
        tail.clone(),
    ));
    for envelope in pending {
        let _ = stdin.write_all(&envelope).await;
    }
    let _ = stdin.flush().await;

    let mut buf = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        tokio::select! {
            message = stream.next() => match message.and_then(Result::ok) {
                Some(Message::Close(_)) | None => {
                    stop(&mut child).await;
                    return;
                }
                Some(message) => {
                    if let Some(envelope) = to_envelope(message) {
                        // A dead child shows up as EOF on its stdout.
                        let _ = stdin.write_all(&envelope).await;
                        let _ = stdin.flush().await;
                    }
                }
            },
            read = stdout.read(&mut chunk) => {
                let read = read.unwrap_or(0);
                if read == 0 {
                    let status = child.wait().await;
                    let _ = tokio::time::timeout(Duration::from_secs(1), stderr).await;
                    if restarted(&generations) {
                        let _ = sink.send(close(codes::DAEMON_RESTART, "the daemon is restarting")).await;
                    } else if attempt.is_live() {
                        tracing::info!(host = %id, ?status, "upstream ended");
                        let _ = sink.send(close(codes::UPSTREAM_ENDED, "the daemon connection ended")).await;
                    } else {
                        let ssh_failed = ssh.is_some()
                            && matches!(&status, Ok(status) if status.code() == Some(SSH_FAILED_EXIT));
                        let (phase, message) = if ssh_failed {
                            (HostErrorPhase::Ssh, ssh_message(&tail, &status))
                        } else {
                            (HostErrorPhase::Bridge, failure_message(&tail, &status))
                        };
                        tracing::warn!(host = %id, ?phase, %message, "bridge failed");
                        attempt.failed(phase, message.clone());
                        let _ = sink.send(close(codes::CONNECT_FAILED, &message)).await;
                    }
                    return;
                }
                attempt.live();
                buf.extend_from_slice(&chunk[..read]);
                loop {
                    match take_frame(&mut buf) {
                        Ok(Some(message)) => {
                            if sink.send(message).await.is_err() {
                                stop(&mut child).await;
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            tracing::warn!(host = %id, %error, "bad frame from the daemon");
                            stop(&mut child).await;
                            let _ = sink.send(close(codes::UPSTREAM_ENDED, &error)).await;
                            return;
                        }
                    }
                }
            }
            // Errs at once for an ssh host; handling that here would spin the loop.
            Ok(()) = generations.changed() => {
                if !restarted(&generations) {
                    continue;
                }
                stop(&mut child).await;
                let _ = sink.send(close(codes::DAEMON_RESTART, "the daemon is restarting")).await;
                return;
            }
            () = crate::server::stopped(&mut shutdown) => {
                stop(&mut child).await;
                let _ = sink.send(close(codes::GATEWAY_SHUTTING_DOWN, "gateway shutting down")).await;
                return;
            }
        }
    }
}

/// The upstream and the generation of the local instance it bridges to
/// (0 for a user-run host).
async fn open_upstream(
    gateway: &Gateway,
    id: &str,
    ssh: Option<&SshHost>,
) -> Result<(Child, u64), HostError> {
    match ssh {
        Some(ssh) => ssh
            .spawn()
            .map(|child| (child, 0))
            .map_err(|error| (HostErrorPhase::Ssh, format!("could not run ssh: {error}"))),
        None => {
            let instance = gateway
                .instances
                .get(id)
                .expect("only local instances and ssh hosts are served");
            let bridge = instance.bridge(&gateway.install).await?;
            Ok((bridge.child, bridge.generation))
        }
    }
}

/// The client's connection is gone: the daemon sees an ordinary disconnect.
async fn stop(child: &mut Child) {
    let _ = child.kill().await;
}

fn to_envelope(message: Message) -> Option<Vec<u8>> {
    let frame: Vec<u8> = match message {
        Message::Text(text) => {
            let mut frame = Vec::with_capacity(1 + text.len());
            frame.push(0x00);
            frame.extend_from_slice(text.as_bytes());
            frame
        }
        Message::Binary(bytes) if !bytes.is_empty() => bytes.to_vec(),
        _ => return None,
    };
    let mut envelope = Vec::with_capacity(4 + frame.len());
    envelope.extend_from_slice(&(frame.len() as u32).to_be_bytes());
    envelope.extend_from_slice(&frame);
    Some(envelope)
}

/// One envelope off the front of `buf` as a WS message.
fn take_frame(buf: &mut Vec<u8>) -> Result<Option<Message>, String> {
    let Some(header) = buf.get(..4) else {
        return Ok(None);
    };
    let len = u32::from_be_bytes(header.try_into().unwrap());
    if len == 0 || len > MAX_FRAME_LEN {
        return Err(format!("envelope length {len}"));
    }
    let end = 4 + len as usize;
    if buf.len() < end {
        return Ok(None);
    }
    let frame: Vec<u8> = buf.drain(..end).skip(4).collect();
    Ok(Some(if frame[0] == 0x00 {
        match String::from_utf8(frame[1..].to_vec()) {
            Ok(text) => Message::Text(text.into()),
            Err(_) => return Err("a JSON frame that is not UTF-8".into()),
        }
    } else {
        Message::Binary(frame.into())
    }))
}

/// Appends every line to the host's log and keeps the last few.
async fn log_stderr(stderr: ChildStderr, log: std::path::PathBuf, tail: Arc<Mutex<Vec<String>>>) {
    if let Some(dir) = log.parent() {
        let _ = tokio::fs::create_dir_all(dir).await;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .await
        .ok();
    let mut lines = tokio::io::BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(file) = file.as_mut() {
            let _ = file.write_all(format!("{line}\n").as_bytes()).await;
        }
        let mut tail = tail.lock().unwrap();
        tail.push(line);
        if tail.len() > STDERR_TAIL {
            tail.remove(0);
        }
    }
}

/// ssh's stderr, which names why it failed.
fn ssh_message(
    tail: &Mutex<Vec<String>>,
    status: &std::io::Result<std::process::ExitStatus>,
) -> String {
    let lines: Vec<String> = tail
        .lock()
        .unwrap()
        .iter()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return failure_message(tail, status);
    }
    lines.join("\n")
}

/// The bridge's last stderr line, which names why it failed.
fn failure_message(
    tail: &Mutex<Vec<String>>,
    status: &std::io::Result<std::process::ExitStatus>,
) -> String {
    let tail = tail.lock().unwrap();
    match tail.iter().rev().find(|line| !line.trim().is_empty()) {
        Some(line) => line.trim().to_string(),
        None => match status {
            Ok(status) => format!("the daemon bridge exited ({status})"),
            Err(error) => format!("the daemon bridge failed: {error}"),
        },
    }
}

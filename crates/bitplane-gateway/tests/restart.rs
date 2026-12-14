mod harness;

use std::time::Duration;

use harness::{Connection, DAEMON_VERSION, HostDirs, host_in, wait_for_local};
use serde_json::{Value, json};

#[tokio::test]
async fn a_restart_brings_the_local_instance_back_with_its_sessions() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let (mut host, before) = gateway.host("local").await;
    let root = tempfile::tempdir().unwrap();
    let session = open_session(&mut host, root.path()).await;
    let mut watcher = watching(&gateway).await;

    let mut requester = gateway.gateway_connection().await;
    let restart = requester
        .send_request("gateway.hosts.restart", json!({ "id": "local" }))
        .await;

    wait_for_local(&mut watcher, "restarting").await;
    assert_eq!(host.closed().await.0, 4004);
    let reply = requester.response(restart).await;
    assert_eq!(reply["result"], json!({}), "{reply}");
    let (mut host, after) = gateway.host("local").await;
    assert_ne!(after["daemon"]["instance"], before["daemon"]["instance"]);
    assert_eq!(after["daemon"]["version"], DAEMON_VERSION);
    let listed = host.result("session.list", json!({})).await;
    assert_eq!(listed["sessions"][0]["id"], session, "restored");
}

#[tokio::test]
async fn an_update_of_a_daemon_that_is_not_behind_is_a_plain_restart() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let (mut host, before) = gateway.host("local").await;
    let root = tempfile::tempdir().unwrap();
    let session = open_session(&mut host, root.path()).await;
    let mut requester = gateway.gateway_connection().await;

    let reply = requester
        .call(
            "gateway.hosts.restart",
            json!({ "id": "local", "update": true }),
        )
        .await;

    assert_eq!(reply["result"], json!({}), "{reply}");
    let (mut host, after) = gateway.host("local").await;
    assert_ne!(after["daemon"]["instance"], before["daemon"]["instance"]);
    assert_eq!(after["daemon"]["version"], DAEMON_VERSION);
    let listed = host.result("session.list", json!({})).await;
    assert_eq!(listed["sessions"][0]["id"], session);
}

#[tokio::test]
async fn a_restart_requested_while_one_runs_joins_it() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    gateway.host("local").await;
    let mut first = gateway.gateway_connection().await;
    let mut second = gateway.gateway_connection().await;

    let one = first
        .send_request("gateway.hosts.restart", json!({ "id": "local" }))
        .await;
    let two = second
        .send_request(
            "gateway.hosts.restart",
            json!({ "id": "local", "update": true }),
        )
        .await;

    assert_eq!(first.response(one).await["result"], json!({}));
    assert_eq!(second.response(two).await["result"], json!({}));
    assert_eq!(
        gateway.log().matches("restarting the local daemon").count(),
        1,
        "{}",
        gateway.log()
    );
    assert_eq!(dirs.running_daemons(), 1);
}

#[tokio::test]
async fn an_idle_instance_restarts_too() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut requester = gateway.gateway_connection().await;

    let reply = requester
        .call("gateway.hosts.restart", json!({ "id": "local" }))
        .await;

    assert_eq!(reply["result"], json!({}), "{reply}");
    gateway.host("local").await;
}

#[tokio::test]
async fn a_shutdown_that_times_out_is_a_shutdown_error_and_the_daemon_keeps_running() {
    let dirs = HostDirs::new();
    let gateway = dirs
        .gateway()
        .arg("--shutdown-timeout=1")
        .start(&dirs)
        .await;
    gateway.host("local").await;
    let pid = daemon_pid(&dirs);
    let mut watcher = watching(&gateway).await;
    // SAFETY: kill has no memory effects; the pid is this test's daemon.
    unsafe { libc::kill(pid, libc::SIGSTOP) };

    let reply = watcher
        .call("gateway.hosts.restart", json!({ "id": "local" }))
        .await;

    // SAFETY: as above.
    unsafe { libc::kill(pid, libc::SIGCONT) };
    assert!(reply["error"]["message"].is_string(), "{reply}");
    let current = watcher.result("gateway.hosts.watch", json!({})).await;
    let local = host_in(&current, "local");
    assert_eq!(local["status"]["state"], "error", "{local}");
    assert_eq!(local["status"]["phase"], "shutdown");
    assert_eq!(daemon_pid(&dirs), pid, "never killed");
}

#[tokio::test]
async fn a_restarted_daemon_still_stops_with_its_gateway() {
    let dirs = HostDirs::new();
    let mut gateway = dirs.gateway().start(&dirs).await;
    let mut requester = gateway.gateway_connection().await;
    requester
        .result("gateway.hosts.restart", json!({ "id": "local" }))
        .await;
    gateway.host("local").await;

    gateway.kill().await;

    dirs.wait_for_no_daemons().await;
}

#[tokio::test]
async fn restarting_an_unknown_host_is_refused() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut requester = gateway.gateway_connection().await;

    let reply = requester
        .call("gateway.hosts.restart", json!({ "id": "nope" }))
        .await;

    assert_eq!(reply["error"]["data"]["code"], "NOT_FOUND", "{reply}");
}

#[tokio::test]
async fn an_on_demand_gateway_shuts_down_when_asked() {
    let dirs = HostDirs::new();
    let mut gateway = dirs.gateway().arg("--on-demand").start(&dirs).await;
    gateway.host("local").await;
    let mut requester = gateway.gateway_connection().await;

    let reply = requester.call("gateway.shutdown", json!(null)).await;

    assert_eq!(reply["result"], json!({}), "{reply}");
    assert!(gateway.exited_within(Duration::from_secs(10)).await);
    dirs.wait_for_no_daemons().await;
}

#[tokio::test]
async fn an_explicit_gateway_refuses_to_shut_down() {
    let dirs = HostDirs::new();
    let mut gateway = dirs.gateway().start(&dirs).await;
    let mut requester = gateway.gateway_connection().await;

    let reply = requester.call("gateway.shutdown", json!(null)).await;

    assert!(reply["error"]["message"].is_string(), "{reply}");
    assert!(!gateway.exited_within(Duration::from_secs(1)).await);
}

async fn watching(gateway: &harness::Gateway) -> Connection {
    let mut watcher = gateway.gateway_connection().await;
    watcher.result("gateway.hosts.watch", json!({})).await;
    watcher
}

async fn open_session(host: &mut Connection, root: &std::path::Path) -> Value {
    host.result("session.open", json!({ "root": root })).await["session"]["id"].clone()
}

/// The pid of the only daemon running under this test's runtime dir.
fn daemon_pid(dirs: &HostDirs) -> i32 {
    let pidfiles: Vec<_> = dirs
        .daemon_pidfiles()
        .into_iter()
        .filter(|pidfile| harness::locked(pidfile))
        .collect();
    assert_eq!(pidfiles.len(), 1);
    std::fs::read_to_string(&pidfiles[0])
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

mod harness;

use std::time::Duration;

use harness::{DAEMON_VERSION, HostDirs, host_in, wait_for_host};
use serde_json::json;

const BOX: &str = r#"
[hosts.box]
destination = "me@box"
ssh_args = ["-p", "2222"]
"#;

#[tokio::test]
async fn a_user_run_host_is_listed_idle_until_connected() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().config(BOX).start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;

    let hosts = watcher.result("gateway.hosts.watch", json!({})).await;

    assert_eq!(
        host_in(&hosts, "box"),
        json!({ "id": "box", "run": "user", "transport": "system", "status": { "state": "idle" } })
    );
    assert_eq!(hosts["hosts"].as_array().unwrap().len(), 1, "{hosts}");
}

#[tokio::test]
async fn a_host_connection_runs_ssh_with_the_defaults_and_bridges_to_the_users_daemon() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    let _daemon = dirs.start_user_daemon("local").await;
    let gateway = dirs.gateway().config(BOX).start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    watcher.result("gateway.hosts.watch", json!({})).await;

    let (host, hello) = gateway.host("box").await;

    assert_eq!(hello["daemon"]["version"], DAEMON_VERSION);
    wait_for_host(&mut watcher, "box", "ready").await;
    assert_eq!(
        dirs.ssh_runs(),
        [[
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-p",
            "2222",
            "me@box",
            "bitplane-sessiond stdio --no-start",
        ]]
    );
    host.close().await;
    wait_for_host(&mut watcher, "box", "idle").await;
}

#[tokio::test]
async fn each_host_connection_runs_its_own_ssh() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    let _daemon = dirs.start_user_daemon("local").await;
    let gateway = dirs.gateway().config(BOX).start(&dirs).await;

    let (_first, _) = gateway.host("box").await;
    let (_second, _) = gateway.host("box").await;

    assert_eq!(dirs.ssh_runs().len(), 2);
}

#[tokio::test]
async fn a_quiet_ssh_host_connection_does_not_spin() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    let _daemon = dirs.start_user_daemon("local").await;
    let gateway = dirs.gateway().config(BOX).start(&dirs).await;
    let (_host, _) = gateway.host("box").await;

    let before = gateway.cpu_time().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let used = gateway.cpu_time().await - before;

    assert!(used < Duration::from_millis(1500), "used {used:?} in 3s");
}

#[tokio::test]
async fn command_and_ssh_args_override_the_defaults() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    let daemon = dirs.install_server_daemon();
    let _running = dirs.start_user_daemon("work").await;
    let command = format!("{} --instance work stdio --no-start", daemon.display());
    let config = format!(
        r#"
        [hosts.box]
        transport = "system"
        destination = "box"
        ssh_args = ["-o", "ServerAliveInterval=60", "-o", "Compression=yes"]
        command = "{command}"
        "#
    );
    let gateway = dirs.gateway().config(&config).start(&dirs).await;

    gateway.host("box").await;

    let run = &dirs.ssh_runs()[0];
    assert_eq!(
        run[..],
        [
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "ServerAliveInterval=60",
            "-o",
            "Compression=yes",
            "box",
            &command,
        ]
    );
}

#[tokio::test]
async fn an_ssh_failure_is_an_ssh_error_with_its_stderr() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    let config = "[hosts.box]\ndestination = \"unreachable\"\n";
    let gateway = dirs.gateway().config(config).start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    watcher.result("gateway.hosts.watch", json!({})).await;

    let mut host = gateway.connect("/ws/hosts/box").await.unwrap();
    let (code, reason) = host.closed().await;

    assert_eq!(code, 4001);
    assert!(reason.contains("Could not resolve hostname"), "{reason}");
    let failed = wait_for_host(&mut watcher, "box", "error").await;
    assert_eq!(failed["status"]["phase"], "ssh");
    assert!(
        failed["status"]["message"]
            .as_str()
            .unwrap()
            .starts_with("ssh: Could not resolve hostname unreachable")
    );
}

#[tokio::test]
async fn a_long_message_is_truncated_in_the_close_reason_only() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    let config = "[hosts.box]\ndestination = \"noisy\"\n";
    let gateway = dirs.gateway().config(config).start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    watcher.result("gateway.hosts.watch", json!({})).await;

    let mut host = gateway.connect("/ws/hosts/box").await.unwrap();
    let (code, reason) = host.closed().await;

    assert_eq!(code, 4001);
    assert_eq!(reason.len(), 123);
    let failed = wait_for_host(&mut watcher, "box", "error").await;
    let message = failed["status"]["message"].as_str().unwrap();
    assert!(message.len() > 123);
    assert!(message.starts_with(&reason));
}

#[tokio::test]
async fn no_daemon_running_on_the_host_is_a_bridge_error() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    dirs.install_server_daemon();
    let gateway = dirs.gateway().config(BOX).start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    watcher.result("gateway.hosts.watch", json!({})).await;

    let mut host = gateway.connect("/ws/hosts/box").await.unwrap();
    let (code, reason) = host.closed().await;

    assert_eq!(code, 4001);
    assert!(
        reason.ends_with("no compatible daemon running (found: none)"),
        "{reason}"
    );
    let failed = wait_for_host(&mut watcher, "box", "error").await;
    assert_eq!(failed["status"]["phase"], "bridge");
    assert_eq!(failed["status"]["message"], reason);
}

#[tokio::test]
async fn the_next_success_clears_the_error() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    dirs.install_server_daemon();
    let gateway = dirs.gateway().config(BOX).start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    watcher.result("gateway.hosts.watch", json!({})).await;
    let mut failing = gateway.connect("/ws/hosts/box").await.unwrap();
    failing.closed().await;
    wait_for_host(&mut watcher, "box", "error").await;

    let _daemon = dirs.start_user_daemon("local").await;
    let (_host, _) = gateway.host("box").await;

    wait_for_host(&mut watcher, "box", "ready").await;
}

#[tokio::test]
async fn restarting_a_user_run_host_is_refused() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().config(BOX).start(&dirs).await;
    let mut connection = gateway.gateway_connection().await;

    let reply = connection
        .call("gateway.hosts.restart", json!({ "id": "box" }))
        .await;

    assert_eq!(
        reply["error"]["message"],
        "This daemon is run on the host; restart it there"
    );
}

#[tokio::test]
async fn ssh_hosts_and_local_instances_are_served_side_by_side() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    let _daemon = dirs.start_user_daemon("remote").await;
    let daemon = dirs.install_server_daemon();
    let config = format!(
        "[hosts.local]\ntransport = \"local\"\n[hosts.box]\ndestination = \"box\"\ncommand = \"{} --instance remote stdio --no-start\"\n",
        daemon.display()
    );
    let gateway = dirs.gateway().config(&config).start(&dirs).await;

    let (mut local, _) = gateway.host("local").await;
    let (mut remote, _) = gateway.host("box").await;
    let root = tempfile::tempdir().unwrap();
    local
        .result("session.open", json!({ "root": root.path() }))
        .await;

    let local_sessions = local.result("session.list", json!({})).await;
    let remote_sessions = remote.result("session.list", json!({})).await;
    assert_eq!(local_sessions["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(remote_sessions["sessions"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn a_non_loopback_listen_warns_that_there_is_no_auth() {
    let dirs = HostDirs::new();
    let gateway = dirs
        .gateway()
        .config(BOX)
        .no_listen_flag()
        .arg("--listen")
        .arg("0.0.0.0:0")
        .start(&dirs)
        .await;

    assert!(gateway.log().contains("no auth"), "{}", gateway.log());
}

#[tokio::test]
async fn a_host_connection_whose_daemon_stops_after_it_was_ready_closes_with_4000() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    let daemon = dirs.start_user_daemon("local").await;
    let gateway = dirs.gateway().config(BOX).start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    watcher.result("gateway.hosts.watch", json!({})).await;
    let (mut host, _) = gateway.host("box").await;
    wait_for_host(&mut watcher, "box", "ready").await;

    drop(daemon);

    assert_eq!(host.closed().await.0, 4000);
    wait_for_host(&mut watcher, "box", "idle").await;
}

#[tokio::test]
async fn shutting_down_closes_a_user_run_hosts_connections_with_4003() {
    let dirs = HostDirs::new();
    dirs.install_ssh_stub();
    let _daemon = dirs.start_user_daemon("local").await;
    let gateway = dirs.gateway().config(BOX).start(&dirs).await;
    let (mut host, _) = gateway.host("box").await;

    // SAFETY: the gateway is this test's child.
    unsafe { libc::kill(gateway.pid(), libc::SIGTERM) };

    assert_eq!(host.closed().await.0, 4003);
}

mod harness;

use std::time::Duration;

use harness::{
    Connection, DAEMON_VERSION, HostDirs, host_in, local_host, wait_for_host, wait_for_local,
};
use serde_json::json;

#[tokio::test]
async fn the_local_host_relays_the_daemon_protocol() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;

    let (_host, hello) = gateway.host("local").await;

    assert_eq!(hello["daemon"]["name"], "bitplane-sessiond");
    assert_eq!(hello["daemon"]["version"], DAEMON_VERSION);
}

#[tokio::test]
async fn a_missing_local_binary_is_unpacked_from_the_embedded_daemon() {
    let dirs = HostDirs::new();
    assert!(!dirs.local_binary().exists());
    let gateway = dirs.gateway().start(&dirs).await;

    gateway.host("local").await;

    assert!(dirs.local_binary().exists());
    let output = std::process::Command::new(dirs.local_binary())
        .arg("version")
        .output()
        .unwrap();
    let line: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(line["version"], DAEMON_VERSION);
}

#[tokio::test]
async fn binary_frames_are_relayed_both_ways() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let (mut host, _) = gateway.host("local").await;
    let root = tempfile::tempdir().unwrap();
    let session = host
        .result("session.open", json!({ "root": root.path() }))
        .await["session"]["id"]
        .clone();

    let opened = host
        .result(
            "session.attachment.open",
            json!({ "session": session, "cols": 80, "rows": 24 }),
        )
        .await;
    let attachment = opened["attachment"].as_u64().unwrap() as u32;
    let snapshot = host.binary().await;
    assert_eq!(snapshot[0], 0x01, "a SNAPSHOT frame");
    assert_eq!(&snapshot[1..5], &attachment.to_be_bytes());

    let mut input = vec![0x03];
    input.extend_from_slice(&attachment.to_be_bytes());
    input.extend_from_slice(b"echo relayed-$((40+2))\n");
    host.send_binary(input).await;
    let mut seen = Vec::new();
    while !String::from_utf8_lossy(&seen).contains("relayed-42") {
        let output = host.binary().await;
        assert_eq!(output[0], 0x02, "an OUTPUT frame");
        seen.extend_from_slice(&output[13..]);
    }
}

#[tokio::test]
async fn frames_sent_before_the_upstream_is_live_are_buffered() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut host = gateway.connect("/ws/hosts/local").await.unwrap();

    // Sent at once, while the daemon is still being unpacked and started.
    let hello = host.send_request("hello", hello_params()).await;
    let list = host.send_request("session.list", json!({})).await;

    assert!(host.response(hello).await.get("result").is_some());
    assert_eq!(host.response(list).await["result"]["sessions"], json!([]));
}

#[tokio::test]
async fn the_local_status_follows_its_host_connections() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    let initial = watcher.result("gateway.hosts.watch", json!({})).await;
    assert_eq!(local_host(&initial)["status"]["state"], "idle");

    let (host, _) = gateway.host("local").await;
    wait_for_local(&mut watcher, "ready").await;

    host.close().await;
    wait_for_local(&mut watcher, "idle").await;
}

#[tokio::test]
async fn a_connection_reports_connecting_until_the_daemon_answers() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    watcher.result("gateway.hosts.watch", json!({})).await;

    let mut host = gateway.connect("/ws/hosts/local").await.unwrap();
    wait_for_local(&mut watcher, "connecting").await;
    host.hello().await;

    wait_for_local(&mut watcher, "ready").await;
}

#[tokio::test]
async fn a_failed_install_is_an_install_error() {
    let dirs = HostDirs::new();
    let bin = dirs.home.join(".bitplane/bin");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    std::fs::write(&bin, "not a directory").unwrap();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;

    let mut host = gateway.connect("/ws/hosts/local").await.unwrap();

    let (code, reason) = host.closed().await;
    assert_eq!(code, 4001);
    assert!(reason.contains("could not unpack"), "{reason}");
    assert!(reason.len() <= 123);
    let local = status_reaching(&mut watcher, "local", "error").await;
    assert_eq!(local["status"]["phase"], "install");
}

#[tokio::test]
async fn sessions_keep_running_when_the_client_drops() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let (mut first, _) = gateway.host("local").await;
    let root = tempfile::tempdir().unwrap();
    let session = first
        .result("session.open", json!({ "root": root.path() }))
        .await["session"]["id"]
        .clone();
    let mut watcher = gateway.gateway_connection().await;
    watcher.result("gateway.hosts.watch", json!({})).await;

    assert_eq!(stdio_children(&dirs), 1);
    first.close().await;
    wait_for_local(&mut watcher, "idle").await;
    assert_eq!(stdio_children(&dirs), 0, "the bridge is killed at once");

    let (mut second, _) = gateway.host("local").await;
    let listed = second.result("session.list", json!({})).await;
    assert_eq!(listed["sessions"][0]["id"], session);
}

#[tokio::test]
async fn a_killed_gateway_stops_its_instances_with_restore() {
    let dirs = HostDirs::new();
    let mut gateway = dirs.gateway().start(&dirs).await;
    let (mut host, hello) = gateway.host("local").await;
    let root = tempfile::tempdir().unwrap();
    let session = host
        .result("session.open", json!({ "root": root.path() }))
        .await["session"]["id"]
        .clone();

    gateway.kill().await;

    dirs.wait_for_no_daemons().await;
    let gateway = dirs.gateway().start(&dirs).await;
    let (mut host, again) = gateway.host("local").await;
    assert_ne!(again["daemon"]["instance"], hello["daemon"]["instance"]);
    let listed = host.result("session.list", json!({})).await;
    assert_eq!(listed["sessions"][0]["id"], session, "restored");
}

#[tokio::test]
async fn shutting_down_closes_host_connections_with_4003_and_stops_the_instances() {
    let dirs = HostDirs::new();
    let gateway = dirs
        .gateway()
        .arg("--on-demand")
        .arg("--idle-timeout=1")
        .start(&dirs)
        .await;
    let (mut host, _) = gateway.host("local").await;
    let pid = gateway.pid();

    // SAFETY: the gateway is this test's child.
    unsafe { libc::kill(pid, libc::SIGTERM) };

    assert_eq!(host.closed().await.0, 4003);
    dirs.wait_for_no_daemons().await;
}

#[tokio::test]
async fn each_local_instance_is_its_own_host_with_its_own_sessions() {
    let dirs = HostDirs::new();
    let config = "[hosts.a]\ntransport = \"local\"\n[hosts.b]\ntransport = \"local\"\n";
    let gateway = dirs.gateway().config(config).start(&dirs).await;
    let (mut a, a_hello) = gateway.host("a").await;
    let (mut b, b_hello) = gateway.host("b").await;
    let root = tempfile::tempdir().unwrap();

    a.result("session.open", json!({ "root": root.path() }))
        .await;

    assert_ne!(a_hello["daemon"]["instance"], b_hello["daemon"]["instance"]);
    let listed = b.result("session.list", json!({})).await;
    assert_eq!(listed["sessions"], json!([]));
    assert_eq!(dirs.running_daemons(), 2);
    assert!(HostDirs::instance_state(&dirs.home, "a").is_dir());
    assert!(HostDirs::instance_state(&dirs.home, "b").is_dir());
}

#[tokio::test]
async fn a_home_dir_roots_the_instance_elsewhere() {
    let dirs = HostDirs::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let config = format!(
        "[hosts.work]\ntransport = \"local\"\nhome_dir = \"{}\"\n",
        elsewhere.path().display()
    );
    let gateway = dirs.gateway().config(&config).start(&dirs).await;
    let (mut host, _) = gateway.host("work").await;
    let root = tempfile::tempdir().unwrap();
    let session = host
        .result("session.open", json!({ "root": root.path() }))
        .await["session"]["id"]
        .clone();
    let attachment = host
        .result(
            "session.attachment.open",
            json!({ "session": session, "cols": 80, "rows": 24 }),
        )
        .await["attachment"]
        .as_u64()
        .unwrap() as u32;
    host.binary().await;

    let mut input = vec![0x03];
    input.extend_from_slice(&attachment.to_be_bytes());
    input.extend_from_slice(b"echo \"<$BITPLANE_HOME_DIR>\"\n");
    host.send_binary(input).await;

    let expected = format!("<{}>", elsewhere.path().display());
    let mut seen = Vec::new();
    while !String::from_utf8_lossy(&seen).contains(&expected) {
        seen.extend_from_slice(&host.binary().await[13..]);
    }
    assert!(HostDirs::instance_state(elsewhere.path(), "work").is_dir());
    assert!(!HostDirs::instance_state(&dirs.home, "work").exists());
}

#[tokio::test]
async fn an_instance_running_outside_the_gateway_is_owned_and_left_alone() {
    let dirs = HostDirs::new();
    let mut installer = dirs.gateway().start(&dirs).await;
    installer.host("local").await;
    installer.kill().await;
    dirs.wait_for_no_daemons().await;
    let mut by_hand = tokio::process::Command::new(dirs.local_binary())
        .args(["--instance", "local", "serve"])
        .env_clear()
        .envs(dirs.env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    while dirs.running_daemons() == 0 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let mut gateway = dirs.gateway().start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    let local = status_reaching(&mut watcher, "local", "error").await;

    assert_eq!(local["status"]["phase"], "owned");
    let mut host = gateway.connect("/ws/hosts/local").await.unwrap();
    assert_eq!(host.closed().await.0, 4001);
    gateway.kill().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        dirs.running_daemons(),
        1,
        "the daemon started by hand runs on"
    );
    assert!(by_hand.try_wait().unwrap().is_none());
    // SAFETY: the daemon is this test's child.
    unsafe { libc::kill(by_hand.id().unwrap() as i32, libc::SIGTERM) };
    by_hand.wait().await.unwrap();
}

#[tokio::test]
async fn another_version_of_the_instance_running_is_owned_and_keeps_running() {
    let dirs = HostDirs::new();
    let own_runtime = installed_runtime(&dirs).await;
    let key = own_runtime
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_suffix(&format!("-{DAEMON_VERSION}"))
        .unwrap()
        .to_string();
    let mut other = tokio::process::Command::new(dirs.local_binary())
        .args(["--instance", "local", "serve", "--runtime-dir"])
        .arg(own_runtime.with_file_name(format!("{key}-9.0.0")))
        .arg("--state-dir")
        .arg(dirs.home.join(".bitplane/sessiond/local/9.0.0"))
        .env_clear()
        .envs(dirs.env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    while dirs.running_daemons() == 0 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let mut gateway = dirs.gateway().start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    let local = status_reaching(&mut watcher, "local", "error").await;

    assert_eq!(local["status"]["phase"], "owned");
    gateway.kill().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        other.try_wait().unwrap().is_none(),
        "the other version is never handed over"
    );
    assert_eq!(dirs.running_daemons(), 1);
}

#[tokio::test]
async fn a_hung_daemon_holding_the_instance_lock_is_owned() {
    let dirs = HostDirs::new();
    let own_runtime = installed_runtime(&dirs).await;
    let pidfile = std::fs::File::create(own_runtime.join("sessiond.pid")).unwrap();
    // SAFETY: flock on a file this test owns.
    assert_eq!(
        unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&pidfile), libc::LOCK_EX) },
        0
    );

    let mut gateway = dirs.gateway().start(&dirs).await;
    let mut watcher = gateway.gateway_connection().await;
    let local = status_reaching(&mut watcher, "local", "error").await;

    assert_eq!(local["status"]["phase"], "owned");
    gateway.kill().await;
}

#[tokio::test]
async fn an_owned_daemon_with_busy_agents_never_keeps_the_gateway_running() {
    let dirs = HostDirs::new();
    installed_runtime(&dirs).await;
    let mut by_hand = tokio::process::Command::new(dirs.local_binary())
        .args(["--instance", "local", "serve"])
        .env_clear()
        .envs(dirs.env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    while dirs.running_daemons() == 0 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let busy = dirs.home.join("busy");
    report_busy_agents_while(&dirs, &busy);
    std::fs::write(&busy, "").unwrap();

    let mut gateway = dirs
        .gateway()
        .arg("--on-demand")
        .arg("--idle-timeout=1")
        .arg("--busy-poll=1")
        .start(&dirs)
        .await;
    let mut host = gateway.connect("/ws/hosts/local").await.unwrap();
    assert_eq!(host.closed().await.0, 4001);

    assert!(gateway.exited_within(Duration::from_secs(5)).await);
    assert!(by_hand.try_wait().unwrap().is_none());
}

#[tokio::test]
async fn busy_agents_keep_an_idle_on_demand_gateway_running() {
    let dirs = HostDirs::new();
    let mut gateway = dirs
        .gateway()
        .arg("--on-demand")
        .arg("--idle-timeout=1")
        .arg("--busy-poll=1")
        .start(&dirs)
        .await;
    let (host, _) = gateway.host("local").await;
    let busy = dirs.home.join("busy");
    report_busy_agents_while(&dirs, &busy);
    std::fs::write(&busy, "").unwrap();

    host.close().await;

    assert!(
        !gateway.exited_within(Duration::from_secs(4)).await,
        "a busy agent keeps it running"
    );
    std::fs::remove_file(&busy).unwrap();
    assert!(gateway.exited_within(Duration::from_secs(5)).await);
    dirs.wait_for_no_daemons().await;
}

/// Runs a gateway once so `local` is installed and has run, then stops it;
/// returns that daemon's runtime dir.
async fn installed_runtime(dirs: &HostDirs) -> std::path::PathBuf {
    let mut installer = dirs.gateway().start(dirs).await;
    installer.host("local").await;
    installer.kill().await;
    dirs.wait_for_no_daemons().await;
    let pidfiles = dirs.daemon_pidfiles();
    assert_eq!(pidfiles.len(), 1);
    pidfiles[0].parent().unwrap().to_path_buf()
}

/// Swaps the installed daemon for a script whose `status` reports a busy
/// agent while `flag` exists; the running daemon keeps its inode.
fn report_busy_agents_while(dirs: &HostDirs, flag: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let binary = dirs.local_binary();
    let real = binary.with_extension("real");
    std::fs::rename(&binary, &real).unwrap();
    std::fs::write(
        &binary,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = status ] && [ -e '{flag}' ]; then\n    echo '{{\"sessions\":1,\"busyAgents\":1}}'; exit 0\n  fi\ndone\nexec '{real}' \"$@\"\n",
            flag = flag.display(),
            real = real.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Host `id` from the current list, or the first change that puts it in
/// `state`.
async fn status_reaching(watcher: &mut Connection, id: &str, state: &str) -> serde_json::Value {
    let current = watcher.result("gateway.hosts.watch", json!({})).await;
    let host = host_in(&current, id);
    if host["status"]["state"] == state {
        return host;
    }
    wait_for_host(watcher, id, state).await
}

fn hello_params() -> serde_json::Value {
    json!({
        "protocolVersion": bitplane_protocol::PROTOCOL_VERSION,
        "minProtocolVersion": bitplane_protocol::MIN_PROTOCOL_VERSION,
        "client": { "name": "harness", "version": "0" },
    })
}

/// Running `stdio` bridges of this test's local binary.
fn stdio_children(dirs: &HostDirs) -> usize {
    let pattern = format!("{} --instance local stdio", dirs.local_binary().display());
    let output = std::process::Command::new("pgrep")
        .args(["-f", &pattern])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).lines().count()
}

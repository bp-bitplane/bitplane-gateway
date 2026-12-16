mod harness;

use std::time::Duration;

use harness::{DAEMON_VERSION, HostDirs, free_port, host_in, http_status};
use serde_json::json;

#[tokio::test]
async fn gateway_hello_reports_the_gateway_and_its_daemon_version() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut connection = gateway.connect("/ws").await.unwrap();

    let reply = connection.gateway_hello(1, 1).await;

    let result = &reply["result"];
    assert_eq!(result["protocolVersion"], 1);
    assert_eq!(result["gateway"]["name"], "bpg-server");
    assert_eq!(result["gateway"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(result["gateway"]["mode"], "explicit");
    assert!(result["gateway"]["instance"].as_str().unwrap().len() > 8);
    assert_eq!(result["daemonVersion"], DAEMON_VERSION);
}

#[tokio::test]
async fn an_on_demand_gateway_says_so() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().arg("--on-demand").start(&dirs).await;
    let mut connection = gateway.connect("/ws").await.unwrap();

    let reply = connection.gateway_hello(1, 1).await;

    assert_eq!(reply["result"]["gateway"]["mode"], "onDemand");
}

#[tokio::test]
async fn gateway_hello_must_come_first() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut connection = gateway.connect("/ws").await.unwrap();

    let reply = connection.call("gateway.hosts.watch", json!({})).await;

    assert_eq!(reply["error"]["data"]["code"], "HELLO_REQUIRED");
    connection.closed().await;
}

#[tokio::test]
async fn non_overlapping_protocol_ranges_are_refused() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut connection = gateway.connect("/ws").await.unwrap();

    let reply = connection.gateway_hello(90, 99).await;

    assert_eq!(reply["error"]["data"]["code"], "VERSION_MISMATCH");
    assert_eq!(reply["error"]["data"]["detail"]["protocolVersion"], 1);
    connection.closed().await;
}

#[tokio::test]
async fn the_gateway_connection_speaks_only_gateway_methods() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut connection = gateway.gateway_connection().await;

    let reply = connection.call("session.list", json!({})).await;

    assert_eq!(reply["error"]["code"], -32601);
}

#[tokio::test]
async fn a_missing_config_is_written_with_one_local_instance() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut connection = gateway.gateway_connection().await;

    let hosts = connection.result("gateway.hosts.watch", json!({})).await;

    assert_eq!(
        hosts,
        json!({
            "hosts": [{ "id": "local", "run": "gateway", "transport": "local", "status": { "state": "idle" } }],
        })
    );
    let written = std::fs::read_to_string(dirs.config_file()).unwrap();
    assert!(
        written.contains("[hosts.local]\ntransport = \"local\""),
        "{written}"
    );
}

#[tokio::test]
async fn an_existing_config_is_never_rewritten() {
    let dirs = HostDirs::new();
    let config = "# mine\n[hosts.work]\ntransport = \"local\"\n";
    let gateway = dirs.gateway().config(config).start(&dirs).await;
    let mut connection = gateway.gateway_connection().await;

    let hosts = connection.result("gateway.hosts.watch", json!({})).await;

    assert_eq!(hosts["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(host_in(&hosts, "work")["transport"], "local");
    assert_eq!(std::fs::read_to_string(dirs.config_file()).unwrap(), config);
}

#[tokio::test]
async fn a_hosts_configured_icon_is_reported_and_an_unset_one_is_absent() {
    let dirs = HostDirs::new();
    let config = "[hosts.work]\ntransport = \"local\"\nicon = \"boxes\"\n[hosts.box]\ndestination = \"me@box\"\n";
    let gateway = dirs.gateway().config(config).start(&dirs).await;
    let mut connection = gateway.gateway_connection().await;

    let hosts = connection.result("gateway.hosts.watch", json!({})).await;

    assert_eq!(host_in(&hosts, "work")["icon"], "boxes");
    assert!(host_in(&hosts, "box").get("icon").is_none());
}

#[tokio::test]
async fn an_invalid_config_makes_the_gateway_exit_with_its_error() {
    let dirs = HostDirs::new();

    let (code, stderr) = dirs
        .gateway()
        .config("[hosts.local]\ntransport = \"mosh\"\n")
        .start_failing(&dirs)
        .await;

    assert_ne!(code, Some(0));
    assert!(stderr.contains("config.toml"), "{stderr}");
    assert!(stderr.contains("unsupported transport"), "{stderr}");
}

#[tokio::test]
async fn a_config_without_a_local_host_starts_no_daemon() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().config("").start(&dirs).await;
    let mut connection = gateway.gateway_connection().await;

    let hosts = connection.result("gateway.hosts.watch", json!({})).await;

    assert_eq!(hosts, json!({ "hosts": [] }));
    let error = gateway.connect("/ws/hosts/local").await.err().unwrap();
    assert_eq!(http_status(&error), Some(404), "local is not implicit");
    assert_eq!(dirs.running_daemons(), 0);
    assert!(!dirs.local_binary().exists());
}

#[tokio::test]
async fn listen_comes_from_config_unless_the_flag_overrides_it() {
    let dirs = HostDirs::new();
    let mut attempts = 0;
    // free_port() lets the port go before the gateway binds it, and a parallel test may take it.
    let (port, from_config) = loop {
        let port = free_port();
        let started = dirs
            .gateway()
            .config(&format!("listen = \"127.0.0.1:{port}\""))
            .no_listen_flag()
            .try_start(&dirs)
            .await;
        match started {
            Ok(gateway) => break (port, gateway),
            Err(log) if log.contains("Address already in use") && attempts < 5 => attempts += 1,
            Err(log) => panic!("bpg-server exited:\n{log}"),
        }
    };
    assert_eq!(from_config.address, format!("127.0.0.1:{port}"));
    drop(from_config);

    let overridden = dirs.gateway().start(&dirs).await;
    assert_ne!(overridden.address, format!("127.0.0.1:{port}"));
}

#[tokio::test]
async fn requests_with_an_origin_are_refused_on_both_endpoints() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;

    for path in ["/ws", "/ws/hosts/local"] {
        let error = gateway.connect_with_origin(path).await.err().unwrap();
        assert_eq!(http_status(&error), Some(403), "{path}");
    }
}

#[tokio::test]
async fn unknown_hosts_get_404_before_the_upgrade() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;

    let error = gateway.connect("/ws/hosts/nope").await.err().unwrap();

    assert_eq!(http_status(&error), Some(404));
}

#[tokio::test]
async fn an_on_demand_gateway_exits_after_its_last_client() {
    let dirs = HostDirs::new();
    let mut gateway = dirs
        .gateway()
        .arg("--on-demand")
        .arg("--idle-timeout=1")
        .start(&dirs)
        .await;
    let connection = gateway.gateway_connection().await;

    assert!(
        !gateway.exited_within(Duration::from_secs(2)).await,
        "a connected client keeps it running"
    );
    connection.close().await;

    assert!(gateway.exited_within(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn an_explicit_gateway_keeps_running_without_clients() {
    let dirs = HostDirs::new();
    let mut gateway = dirs.gateway().arg("--idle-timeout=1").start(&dirs).await;

    assert!(!gateway.exited_within(Duration::from_secs(3)).await);
}

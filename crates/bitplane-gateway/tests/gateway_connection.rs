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
            "pendingRestart": false,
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
async fn a_saved_icon_waits_in_the_config_for_the_next_start() {
    let dirs = HostDirs::new();
    let config = "[hosts.work]\ntransport = \"local\"\nicon = \"boxes\"\n[hosts.box]\ndestination = \"me@box\"\n";
    let gateway = dirs.gateway().config(config).start(&dirs).await;
    let mut connection = gateway.gateway_connection().await;
    let hosts = connection.result("gateway.hosts.watch", json!({})).await;
    assert_eq!(hosts["pendingRestart"], false);

    connection
        .result("gateway.hosts.setIcon", json!({"id": "box", "icon": "bug"}))
        .await;
    let hosts = connection.event("gateway.hosts.changed").await;
    assert!(host_in(&hosts, "box").get("icon").is_none());
    assert_eq!(host_in(&hosts, "box")["savedIcon"], "bug");
    assert_eq!(hosts["pendingRestart"], true);

    connection
        .result("gateway.hosts.setIcon", json!({"id": "work"}))
        .await;
    let hosts = connection.event("gateway.hosts.changed").await;
    assert_eq!(host_in(&hosts, "work")["icon"], "boxes");
    assert_eq!(host_in(&hosts, "work")["savedIcon"], "");
    assert_eq!(
        std::fs::read_to_string(dirs.config_file()).unwrap(),
        "[hosts.work]\ntransport = \"local\"\n[hosts.box]\ndestination = \"me@box\"\nicon = \"bug\"\n"
    );

    drop(connection);
    let mut gateway = gateway;
    gateway.kill().await;
    let gateway = dirs.gateway().start(&dirs).await;
    let mut connection = gateway.gateway_connection().await;
    let hosts = connection.result("gateway.hosts.watch", json!({})).await;
    assert_eq!(host_in(&hosts, "box")["icon"], "bug");
    assert!(host_in(&hosts, "work").get("icon").is_none());
    assert!(host_in(&hosts, "box").get("savedIcon").is_none());
    assert_eq!(hosts["pendingRestart"], false);
}

#[tokio::test]
async fn an_unknown_icon_or_host_is_refused() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;
    let mut connection = gateway.gateway_connection().await;

    let unknown_icon = connection
        .call(
            "gateway.hosts.setIcon",
            json!({"id": "local", "icon": "rocket"}),
        )
        .await;
    let unknown_host = connection
        .call(
            "gateway.hosts.setIcon",
            json!({"id": "nope", "icon": "bug"}),
        )
        .await;

    assert_eq!(unknown_icon["error"]["message"], "unknown icon \"rocket\"");
    assert_eq!(unknown_host["error"]["message"], "no host nope");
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

    assert_eq!(hosts, json!({ "hosts": [], "pendingRestart": false }));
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
async fn requests_with_an_origin_are_refused_on_both_endpoints_by_default() {
    let dirs = HostDirs::new();
    let gateway = dirs.gateway().start(&dirs).await;

    for path in ["/ws", "/ws/hosts/local"] {
        let error = gateway
            .connect_with_origin(path, "https://example.com")
            .await
            .err()
            .unwrap();
        assert_eq!(http_status(&error), Some(403), "{path}");
    }
}

#[tokio::test]
async fn allowed_origins_connect_on_both_endpoints_and_others_are_refused() {
    let dirs = HostDirs::new();
    let gateway = dirs
        .gateway()
        .config(
            "allowed_origins = [\"http://localhost:5173\"]\n[hosts.local]\ntransport = \"local\"\n",
        )
        .start(&dirs)
        .await;

    let mut connection = gateway
        .connect_with_origin("/ws", "http://localhost:5173")
        .await
        .unwrap();
    let reply = connection.gateway_hello(1, 1).await;
    assert!(reply.get("result").is_some(), "{reply}");
    gateway
        .connect_with_origin("/ws/hosts/local", "http://localhost:5173")
        .await
        .unwrap();

    for origin in [
        "http://localhost:5174",
        "https://localhost:5173",
        "http://localhost:5173/",
    ] {
        let error = gateway
            .connect_with_origin("/ws", origin)
            .await
            .err()
            .unwrap();
        assert_eq!(http_status(&error), Some(403), "{origin}");
    }
    gateway.connect("/ws").await.unwrap();
}

#[tokio::test]
async fn the_desktop_apps_origin_connects_whatever_origins_are_allowed() {
    let dirs = HostDirs::new();
    let gateway = dirs
        .gateway()
        .env("BPG_ALLOWED_ORIGINS", "http://from-env:1")
        .start(&dirs)
        .await;

    for path in ["/ws", "/ws/hosts/local"] {
        gateway
            .connect_with_origin(path, "tauri://localhost")
            .await
            .unwrap();
    }
    for origin in ["http://tauri.localhost", "tauri://localhost:1"] {
        let error = gateway
            .connect_with_origin("/ws", origin)
            .await
            .err()
            .unwrap();
        assert_eq!(http_status(&error), Some(403), "{origin}");
    }
}

#[tokio::test]
async fn the_environment_replaces_the_configured_origins() {
    let dirs = HostDirs::new();
    let gateway = dirs
        .gateway()
        .config("allowed_origins = [\"http://from-config:1\"]\n")
        .env("BPG_ALLOWED_ORIGINS", "http://from-env:1,http://from-env:2")
        .start(&dirs)
        .await;

    for origin in ["http://from-env:1", "http://from-env:2"] {
        gateway.connect_with_origin("/ws", origin).await.unwrap();
    }
    let error = gateway
        .connect_with_origin("/ws", "http://from-config:1")
        .await
        .err()
        .unwrap();
    assert_eq!(http_status(&error), Some(403));
}

#[tokio::test]
async fn an_environment_listing_no_origins_keeps_the_configured_ones() {
    let dirs = HostDirs::new();
    let gateway = dirs
        .gateway()
        .config("allowed_origins = [\"http://from-config:1\"]\n")
        .env("BPG_ALLOWED_ORIGINS", " , ")
        .start(&dirs)
        .await;

    gateway
        .connect_with_origin("/ws", "http://from-config:1")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_malformed_origin_stops_the_gateway_at_startup() {
    let dirs = HostDirs::new();

    let (code, stderr) = dirs
        .gateway()
        .env("BPG_ALLOWED_ORIGINS", "not a url")
        .start_failing(&dirs)
        .await;

    assert_eq!(code, Some(1));
    assert!(stderr.contains("BPG_ALLOWED_ORIGINS"), "{stderr}");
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

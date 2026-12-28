//! `bpg-server`: plain WebSocket, no TLS, no auth. `/ws` is the gateway
//! connection, `/ws/hosts/<id>` a host connection. `allowed_origins` is no
//! auth: any client that isn't a browser can set its own `Origin`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::{Path, Request, State, WebSocketUpgrade};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bitplane_protocol::gateway::{GatewayInfo, GatewayMode, HostTransport};
use tokio::sync::{Notify, watch};

use crate::config::{Config, HostKind, Origin, Paths};
use crate::hosts::Hosts;
use crate::local::{HostError, Install, LocalInstance};
use crate::ssh::SshHost;

/// How long an on-demand gateway outlives its last client.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How often an idle on-demand gateway asks its local instances for busy
/// agents, which keep it running.
pub const BUSY_POLL: Duration = Duration::from_secs(60);

pub struct Options {
    pub listen: String,
    pub mode: GatewayMode,
    pub idle_timeout: Duration,
    pub busy_poll: Duration,
    /// How long a restart's shutdown may take.
    pub shutdown_timeout: Duration,
    pub paths: Paths,
    pub config: Config,
}

/// What every connection shares.
pub struct Gateway {
    pub info: GatewayInfo,
    pub hosts: Arc<Hosts>,
    pub install: Install,
    /// Every `transport = "local"` host, by id.
    pub instances: BTreeMap<String, LocalInstance>,
    /// Every user-run host, by id.
    pub ssh_hosts: BTreeMap<String, SshHost>,
    pub activity: Activity,
    /// Turns `true` once; every connection then closes.
    pub shutdown: watch::Receiver<bool>,
    /// `gateway.shutdown` on an on-demand gateway.
    stop_requested: Notify,
    shutdown_timeout: Duration,
    paths: Paths,
    /// Serialises edits of the config file.
    config_edit: std::sync::Mutex<()>,
}

/// Counts open connections, for the on-demand idle exit.
pub struct Activity(watch::Sender<usize>);

pub struct ActiveClient<'a>(&'a Activity);

impl Gateway {
    pub fn host_log(&self, id: &str) -> PathBuf {
        host_log(&self.paths, id)
    }

    /// Restarts the local instance `id`, or joins its running restart;
    /// `None` when `id` is no local instance. The restart runs to the end
    /// even if the caller goes away.
    pub async fn restart(
        self: &Arc<Self>,
        id: &str,
        update: bool,
    ) -> Option<Result<(), HostError>> {
        let instance = self.instances.get(id)?;
        let (mut done, lead) = instance.join_restart(update);
        if lead {
            let (gateway, id) = (self.clone(), id.to_string());
            tokio::spawn(async move {
                gateway.instances[&id]
                    .restart(&gateway.install, &gateway.hosts, gateway.shutdown_timeout)
                    .await;
            });
        }
        let result = done.wait_for(Option::is_some).await.ok()?;
        result.clone()
    }

    /// Saves host `id`'s icon to the config file, for the next start.
    pub fn set_icon(&self, id: &str, icon: Option<String>) -> Result<(), String> {
        let _edit = self.config_edit.lock().unwrap();
        crate::config::set_icon(&self.paths.config, id, icon.as_deref())?;
        self.hosts.icon_saved(id, icon);
        Ok(())
    }

    /// Stops an on-demand gateway as its idle exit would; `false` for an
    /// explicit one, which runs until its user stops it.
    pub fn request_stop(&self) -> bool {
        if self.info.mode != GatewayMode::OnDemand {
            return false;
        }
        self.stop_requested.notify_one();
        true
    }

    /// Whether a daemon this gateway started reports a busy agent.
    async fn any_busy(&self) -> bool {
        let binary = self.install.binary();
        for (id, instance) in &self.instances {
            if !instance.is_running().await {
                continue;
            }
            if let Some(status) = instance.status(&binary).await
                && status.busy_agents > 0
            {
                tracing::info!(host = %id, busy = status.busy_agents, "busy agents keep the gateway running");
                return true;
            }
        }
        false
    }
}

impl Activity {
    pub fn enter(&self) -> ActiveClient<'_> {
        self.0.send_modify(|count| *count += 1);
        ActiveClient(self)
    }
}

impl Drop for ActiveClient<'_> {
    fn drop(&mut self) {
        self.0.0.send_modify(|count| *count -= 1);
    }
}

/// Serves until `stop` resolves or, in on-demand mode, the gateway has
/// been idle for `idle_timeout`.
pub async fn run(
    options: Options,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let Options {
        listen,
        mode,
        idle_timeout,
        busy_poll,
        shutdown_timeout,
        paths,
        config,
    } = options;
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() {
        tracing::warn!(%address, "listening on a non-loopback address: the gateway has no auth, so anyone who can reach it controls your hosts");
    }
    let allowed_origins: Arc<[Origin]> = config.allowed_origins.into();
    let mut instances = BTreeMap::new();
    let mut ssh_hosts = BTreeMap::new();
    let mut icons = BTreeMap::new();
    for entry in config.hosts {
        icons.insert(entry.id.clone(), entry.icon.clone());
        match entry.kind {
            HostKind::Local { home_dir } => {
                let home = home_dir.unwrap_or_else(|| paths.home.clone());
                let log = host_log(&paths, &entry.id);
                instances.insert(entry.id.clone(), LocalInstance::new(entry.id, home, log));
            }
            HostKind::Ssh {
                destination,
                ssh_args,
                command,
            } => {
                ssh_hosts.insert(
                    entry.id,
                    SshHost {
                        destination,
                        ssh_args,
                        command,
                    },
                );
            }
        }
    }

    let (stopping, shutdown) = watch::channel(false);
    let gateway = Arc::new(Gateway {
        info: GatewayInfo {
            name: crate::GATEWAY_NAME.into(),
            version: crate::GATEWAY_VERSION.into(),
            instance: uuid::Uuid::new_v4().to_string(),
            mode,
        },
        hosts: Hosts::new(
            instances
                .keys()
                .map(|id| {
                    (
                        id.clone(),
                        HostTransport::Local,
                        icons.get(id).cloned().flatten(),
                    )
                })
                .chain(ssh_hosts.keys().map(|id| {
                    (
                        id.clone(),
                        HostTransport::System,
                        icons.get(id).cloned().flatten(),
                    )
                })),
        ),
        install: Install::new(
            paths.install.clone(),
            crate::DAEMON_VERSION,
            crate::DAEMON_PAYLOAD,
        ),
        instances,
        ssh_hosts,
        activity: Activity(watch::Sender::new(0)),
        shutdown,
        stop_requested: Notify::new(),
        shutdown_timeout,
        paths,
        config_edit: std::sync::Mutex::new(()),
    });

    let app = Router::new()
        .route("/ws", get(gateway_connection))
        .route("/ws/hosts/{id}", get(host_connection))
        .layer(middleware::from_fn_with_state(
            allowed_origins,
            check_origin,
        ))
        .with_state(gateway.clone());

    tracing::info!(%address, ?mode, instance = %gateway.info.instance, "listening on {address}");
    for id in gateway.instances.keys() {
        let (gateway, id) = (gateway.clone(), id.clone());
        tokio::spawn(async move {
            let instance = &gateway.instances[&id];
            if let Err((phase, message)) = instance.ensure_running(&gateway.install).await {
                tracing::warn!(host = %id, %message, "could not start the local instance");
                gateway.hosts.set_error(&id, phase, message);
            }
        });
    }
    let idle = idle_exit(gateway.clone(), mode, idle_timeout, busy_poll);
    let requested = gateway.clone();
    let stopped = async move {
        tokio::select! {
            () = stop => {}
            () = idle => tracing::info!("no clients for {}s; exiting", idle_timeout.as_secs()),
            () = requested.stop_requested.notified() => tracing::info!("asked to shut down; exiting"),
        }
        stopping.send_replace(true);
    };
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(stopped)
    .await?;
    // Upgraded connections outlive the server; let them send their close.
    let mut activity = gateway.activity.0.subscribe();
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        wait_until(&mut activity, |count| count == 0),
    )
    .await;
    Ok(())
}

async fn gateway_connection(
    State(gateway): State<Arc<Gateway>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade.on_upgrade(move |socket| crate::gateway_connection::serve(socket, gateway))
}

/// Unknown host ids are refused before the upgrade.
async fn host_connection(
    State(gateway): State<Arc<Gateway>>,
    Path(id): Path<String>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if !gateway.hosts.contains(&id) {
        return (StatusCode::NOT_FOUND, format!("no host {id}")).into_response();
    }
    match upgrade {
        Ok(upgrade) => upgrade.on_upgrade(move |socket| crate::relay::serve(socket, id, gateway)),
        Err(rejection) => rejection.into_response(),
    }
}

/// The page of the Command Center's desktop app. No website can have this
/// origin.
const APP_ORIGIN: &[u8] = b"tauri://localhost";

/// A browser always sends `Origin`; only the desktop app's page and those in
/// `allowed_origins` may drive the gateway.
async fn check_origin(
    State(allowed): State<Arc<[Origin]>>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(origin) = request.headers().get(header::ORIGIN)
        && origin.as_bytes() != APP_ORIGIN
        && !allowed
            .iter()
            .any(|entry| entry.as_str().as_bytes() == origin.as_bytes())
    {
        return (StatusCode::FORBIDDEN, "this Origin isn't allowed").into_response();
    }
    next.run(request).await
}

/// Resolves once no client has been connected for `timeout` and no local
/// instance has a busy agent, checked every `busy_poll`; never in explicit
/// mode.
async fn idle_exit(
    gateway: Arc<Gateway>,
    mode: GatewayMode,
    timeout: Duration,
    busy_poll: Duration,
) {
    if mode != GatewayMode::OnDemand {
        return std::future::pending().await;
    }
    let mut activity = gateway.activity.0.subscribe();
    'idle: loop {
        wait_until(&mut activity, |count| count == 0).await;
        tokio::select! {
            () = tokio::time::sleep(timeout) => {}
            () = wait_until(&mut activity, |count| count > 0) => continue,
        }
        loop {
            if !gateway.any_busy().await {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep(busy_poll) => {}
                () = wait_until(&mut activity, |count| count > 0) => continue 'idle,
            }
        }
    }
}

fn host_log(paths: &Paths, id: &str) -> PathBuf {
    paths.state.join("hosts").join(format!("{id}.log"))
}

/// Resolves once the gateway is shutting down.
pub async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stopping| *stopping).await;
}

async fn wait_until(activity: &mut watch::Receiver<usize>, done: impl Fn(usize) -> bool) {
    let _ = activity.wait_for(|count| done(*count)).await;
}

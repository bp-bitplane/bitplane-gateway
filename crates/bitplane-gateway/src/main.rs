use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;

use bitplane_gateway::config::{self, Paths};
use bitplane_gateway::local::SHUTDOWN_TIMEOUT;
use bitplane_gateway::server::{BUSY_POLL, IDLE_TIMEOUT, Options, run};
use bitplane_protocol::gateway::GatewayMode;
use clap::Parser;

/// Reaches hosts and relays each host's daemon protocol over a WebSocket.
/// Runs in the foreground.
#[derive(Parser)]
#[command(name = "bpg-server", version)]
struct Cli {
    /// The address to listen on; overrides `listen` in config.toml.
    #[arg(long)]
    listen: Option<String>,
    /// Started by cc: exit a while after the last client.
    #[arg(long, hide = true)]
    on_demand: bool,
    /// Seconds an on-demand gateway outlives its last client.
    #[arg(long, hide = true)]
    idle_timeout: Option<u64>,
    /// Seconds between busy-agent checks once an on-demand gateway is idle.
    #[arg(long, hide = true)]
    busy_poll: Option<u64>,
    /// Seconds a restart's shutdown may take.
    #[arg(long, hide = true)]
    shutdown_timeout: Option<u64>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
    let paths = Paths::from_env(&|name| std::env::var(name).ok());
    let mut config = match config::load_or_create(&paths.config) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("bpg-server: {error}");
            return ExitCode::FAILURE;
        }
    };
    match origins_from_env() {
        Ok(Some(origins)) => config.allowed_origins = origins,
        Ok(None) => {}
        Err(error) => {
            eprintln!("bpg-server: {error}");
            return ExitCode::FAILURE;
        }
    }
    let listen = cli
        .listen
        .or_else(|| config.listen.clone())
        .unwrap_or_else(|| config::DEFAULT_LISTEN.into());
    let options = Options {
        listen,
        mode: if cli.on_demand {
            GatewayMode::OnDemand
        } else {
            GatewayMode::Explicit
        },
        idle_timeout: cli
            .idle_timeout
            .map(Duration::from_secs)
            .unwrap_or(IDLE_TIMEOUT),
        busy_poll: cli.busy_poll.map(Duration::from_secs).unwrap_or(BUSY_POLL),
        shutdown_timeout: cli
            .shutdown_timeout
            .map(Duration::from_secs)
            .unwrap_or(SHUTDOWN_TIMEOUT),
        paths,
        config,
    };
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    match runtime.block_on(run(options, shutdown_signal())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("bpg-server: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

fn origins_from_env() -> Result<Option<Vec<config::Origin>>, String> {
    match std::env::var(config::ALLOWED_ORIGINS_ENV) {
        Ok(value) => config::origins_from_env(&value),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(format!("{}: not UTF-8", config::ALLOWED_ORIGINS_ENV))
        }
    }
}

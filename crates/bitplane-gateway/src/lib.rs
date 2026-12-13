pub mod config;
pub mod gateway_connection;
pub mod hosts;
pub mod local;
pub mod relay;
pub mod server;
pub mod ssh;

pub const GATEWAY_NAME: &str = "bpg-server";
pub const GATEWAY_VERSION: &str = env!("CARGO_PKG_VERSION");
/// The version of the daemon embedded for the local host.
pub const DAEMON_VERSION: &str = env!("BPG_DAEMON_VERSION");
/// The embedded daemon; empty when built without `BPG_DAEMON`.
pub const DAEMON_PAYLOAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/daemon"));

//! The host list and each host's status, published to every
//! `gateway.hosts.watch`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bitplane_protocol::gateway::{
    GatewayHost, GatewayHosts, HostErrorPhase, HostRun, HostStatus, HostTransport,
};
use tokio::sync::watch;

pub struct Hosts {
    state: Mutex<State>,
    published: watch::Sender<GatewayHosts>,
}

/// One host connection's progress, counted in its host's status until
/// dropped.
pub struct Attempt {
    hosts: Arc<Hosts>,
    id: String,
    stage: Stage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Connecting,
    Live,
    Done,
}

struct State {
    hosts: BTreeMap<String, Counters>,
}

struct Counters {
    run: HostRun,
    transport: HostTransport,
    icon: Option<String>,
    /// Saved to the config file since the gateway started; `Some(None)` removed it.
    saved_icon: Option<Option<String>>,
    connecting: usize,
    live: usize,
    restarting: bool,
    error: Option<(HostErrorPhase, String)>,
}

impl Hosts {
    /// `hosts` are the served hosts' ids, transports and configured icons.
    pub fn new(
        hosts: impl IntoIterator<Item = (String, HostTransport, Option<String>)>,
    ) -> Arc<Self> {
        let hosts = hosts
            .into_iter()
            .map(|(id, transport, icon)| (id, Counters::new(transport, icon)))
            .collect();
        let state = State { hosts };
        let published = watch::Sender::new(state.snapshot());
        Arc::new(Self {
            state: Mutex::new(state),
            published,
        })
    }

    pub fn contains(&self, id: &str) -> bool {
        self.state.lock().unwrap().hosts.contains_key(id)
    }

    pub fn subscribe(&self) -> watch::Receiver<GatewayHosts> {
        self.published.subscribe()
    }

    /// Counts a new host connection as `connecting` on `id`.
    pub fn attempt(self: &Arc<Self>, id: &str) -> Attempt {
        self.update(id, |counters| counters.connecting += 1);
        Attempt {
            hosts: self.clone(),
            id: id.to_string(),
            stage: Stage::Connecting,
        }
    }

    /// A failure outside any host connection, e.g. starting a local
    /// instance; cleared by the next live connection.
    pub fn set_error(&self, id: &str, phase: HostErrorPhase, message: String) {
        self.update(id, |counters| counters.error = Some((phase, message)));
    }

    /// `restarting` until [`Hosts::restarted`] or [`Hosts::restart_failed`].
    pub fn restarting(&self, id: &str) {
        self.update(id, |counters| counters.restarting = true);
    }

    pub fn restarted(&self, id: &str) {
        self.update(id, |counters| {
            counters.restarting = false;
            counters.error = None;
        });
    }

    pub fn restart_failed(&self, id: &str, phase: HostErrorPhase, message: String) {
        self.update(id, |counters| {
            counters.restarting = false;
            counters.error = Some((phase, message));
        });
    }

    /// `icon` is in the config file now and takes effect when the gateway restarts.
    pub fn icon_saved(&self, id: &str, icon: Option<String>) {
        self.update(id, |counters| {
            counters.saved_icon = (icon != counters.icon).then_some(icon);
        });
    }

    fn update(&self, id: &str, change: impl FnOnce(&mut Counters)) {
        let mut state = self.state.lock().unwrap();
        let Some(counters) = state.hosts.get_mut(id) else {
            return;
        };
        change(counters);
        let snapshot = state.snapshot();
        self.published.send_if_modified(|current| {
            let changed = *current != snapshot;
            *current = snapshot;
            changed
        });
    }
}

impl Attempt {
    /// The upstream answered; clears the host's error.
    pub fn live(&mut self) {
        if self.stage != Stage::Connecting {
            return;
        }
        self.stage = Stage::Live;
        self.hosts.update(&self.id, |counters| {
            counters.connecting -= 1;
            counters.live += 1;
            counters.error = None;
        });
    }

    pub fn is_live(&self) -> bool {
        self.stage == Stage::Live
    }

    /// The upstream could not be opened.
    pub fn failed(&mut self, phase: HostErrorPhase, message: String) {
        if self.stage != Stage::Connecting {
            return;
        }
        self.stage = Stage::Done;
        self.hosts.update(&self.id, |counters| {
            counters.connecting -= 1;
            counters.error = Some((phase, message));
        });
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let stage = self.stage;
        self.hosts.update(&self.id, |counters| match stage {
            Stage::Connecting => counters.connecting -= 1,
            Stage::Live => counters.live -= 1,
            Stage::Done => {}
        });
    }
}

impl Counters {
    fn new(transport: HostTransport, icon: Option<String>) -> Self {
        let run = match transport {
            HostTransport::Local => HostRun::Gateway,
            _ => HostRun::User,
        };
        Self {
            run,
            transport,
            icon,
            saved_icon: None,
            connecting: 0,
            live: 0,
            restarting: false,
            error: None,
        }
    }

    fn status(&self) -> HostStatus {
        if self.restarting {
            HostStatus::Restarting
        } else if self.live > 0 {
            HostStatus::Ready
        } else if self.connecting > 0 {
            HostStatus::Connecting
        } else if let Some((phase, message)) = &self.error {
            HostStatus::Error {
                phase: *phase,
                message: message.clone(),
            }
        } else {
            HostStatus::Idle
        }
    }
}

impl State {
    fn snapshot(&self) -> GatewayHosts {
        GatewayHosts {
            hosts: self
                .hosts
                .iter()
                .map(|(id, counters)| GatewayHost {
                    id: id.clone(),
                    run: counters.run,
                    transport: counters.transport,
                    status: counters.status(),
                    icon: counters.icon.clone(),
                    saved_icon: counters
                        .saved_icon
                        .as_ref()
                        .map(|icon| icon.clone().unwrap_or_default()),
                })
                .collect(),
            pending_restart: Some(self.hosts.values().any(|c| c.saved_icon.is_some())),
        }
    }
}

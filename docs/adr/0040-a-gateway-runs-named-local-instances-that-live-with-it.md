---
status: accepted
date: 2026-12-13
---

# A gateway runs named local daemon instances that live with it

A gateway runs exactly the hosts its `config.toml` lists, and any number of them can be gateway-run **local instances**: daemons on the gateway's own machine, each its own host with its own sessions, jobs and settings. A local instance lives and dies with the gateway that started it. Nothing in the stack treats a host id as special.

**Config.** The gateway reads `config.toml` once at startup; there is no live reload, and any change takes a gateway restart. When the file is missing at startup the gateway writes a default with `[hosts.local] transport = "local"`, a commented `listen` and a commented SSH host example; it never writes it otherwise. A config without a local entry starts no local daemon. An invalid config makes the gateway exit non-zero with the error on stderr. A host entry is either `transport = "local"` (gateway-run, optional `home_dir`) or an SSH entry (`destination`, `ssh_args`, optional `command`; user-run, as in ADR 0039). `local` is no longer reserved or implicit. `gateway.hosts.watch` reports `{ id, run, transport, status }` per host and loses `configError`.

**Instances.** A local instance's name is its host id. sessiond keys everything by instance first, then version: state in `$BITPLANE_HOME_DIR/.bitplane/sessiond/<instance>/<version>/`, settings in `$BITPLANE_HOME_DIR/.bitplane/sessiond/<instance>/settings.toml`, socket and pidfile in `$TMPDIR` (macOS) or `$XDG_RUNTIME_DIR` under `bitplane/sessiond/<10-hex sha256(home + instance)>-<version>/`. The runtime directory is hashed because macOS leaves about 9 bytes of the 104-byte `sun_path` for a readable name. Every sessiond subcommand takes `--instance <name>`, default `local`. A version handover (sessiond ADR 0035) stays within one instance.

**The gateway owns the whole lifecycle.** For a local host it spawns `<install_dir>/<version>/bitplane-sessiond serve --instance <id> --exclusive --lifeline-fd 3 --ready-fd 4` itself, holding the write end of the lifeline pipe, waits for the ready byte on fd 4 and bridges each host connection through `stdio --no-start --instance <id>`. When the pipe reaches EOF, whether the gateway exited cleanly or crashed, the daemon runs its own `shutdown --restore`. A restart is `shutdown --restore --instance <id>` (30 s, never SIGKILL), then the gateway starts the same version again; an update starts the gateway's version, which hands over the old one. `home_dir`, when set, is passed as `BITPLANE_HOME_DIR` to every sessiond process the gateway runs for that instance, and sessiond exports it into its sessions.

**A local host uses only an instance it started.** If any version's pidfile lock of the instance is already held when the gateway starts it (`serve --exclusive` exits with code 4), the host goes to `error { phase: owned }` and the running instance is left alone, whether a user or another gateway started it. A daemon started by hand on the local machine is reached as an SSH host on `localhost` with `--instance`, and is then user-run: never stopped, never restarted.

**Lifetime.** An on-demand gateway exits about 5 minutes after its last client, but only while `bitplane-sessiond status --instance <id>` (one JSON line, `{ sessions, busyAgents }`, polled every 60 s) reports `busyAgents == 0` for every local instance. Idle shells don't keep it alive; working agents do. An explicit gateway and its instances run until the user stops it; `gateway.shutdown` stays on-demand only.

**`BITPLANE_HOME_DIR`** roots every path bitplane owns, as `CLAUDE_CONFIG_DIR` does for Claude; it defaults to `$HOME`. Planes live in `$BITPLANE_HOME_DIR/planes`, everything else under `$BITPLANE_HOME_DIR/.bitplane/` (`projects/`, `bin/<version>/`, `gateway/config.toml`, `gateway/state/`, `sessiond/`). XDG paths are dropped, except the runtime directory. The bp CLI resolves planes by flag, then `BITPLANE_PLANES_DIR`, then `$BITPLANE_HOME_DIR/planes`, and projects the same way. `bitplane/config.toml` and `BITPLANE_CONFIG` are deprecated: the CLI still reads them with a warning on stderr, sessiond no longer does.

**M1 migration.** Only the instance named `local` looks for the M1 sidecar's `$XDG_STATE_HOME/bitplane/sessiond/1/` at its old path, sends `SIGTERM` to the pid in its locked pidfile and adopts its `sessions.json`.

**cc** keys nothing on a host id: every host shows by its id, long form `<id> · via <gateway name>`. A host is on this machine when it is `transport: "local"` on a gateway whose WebSocket URL is loopback; only then is "Open in VS Code" offered. An SSH port-forward to a remote gateway also looks loopback; that is documented, not detected.

## Considered Options

- **One implicit `local` host per gateway** (ADR 0039 as written). Rejected: one gateway could run only one local daemon, and cc relied on a reserved id.
- **Instances shared between gateways, stopped when the last one lets go.** Rejected: "stops with its gateway" would then depend on other gateways, and an owner lock adds state the lifeline already gives.
- **Adopting a running instance the gateway didn't start.** Rejected: a daemon the user started by hand must never be stopped by a gateway.
- **Stopping instances with the on-demand gateway's plain idle exit.** Rejected: closing cc would stop working agents five minutes later.
- **Parsing `session.*` on the relay to see busy agents.** Rejected: host connections stay a byte relay; a subcommand answers instead.
- **Live reload of `config.toml`.** Rejected: starting and stopping instances on an edit makes a typo cost sessions; a restart is explicit.
- **A general `env` table per host.** Rejected for `home_dir`: every sessiond process for the instance needs the same paths, and one variable covers it.
- **Readable runtime directories, or capping local host ids at 8 characters.** Rejected for the hash: runtime directories are throwaway, and state stays readable.

## Consequences

- Amends ADR 0039: local hosts are declared in `config.toml`, any number per gateway, and a gateway may have none; the local bridge is `stdio --no-start` behind a gateway-spawned `serve`; adds the `owned` error phase.
- Amends ADR 0037: a local restart is `shutdown --restore` plus a gateway-spawned start, not the host-side `restart [--update]`, which stays for daemons run by hand.
- Amends sessiond ADR 0022 and protocol ADR 0020: an OS account can hold several hosts, one per instance name; instances share the user's environment and are separate only in what bitplane owns, and `home_dir` separates planes too. Paths move under `BITPLANE_HOME_DIR`, the runtime directory is hashed.
- Amends sessiond ADR 0035: handover and adoption stay within one instance; only `local` runs the M1 migration.
- Drops from M2: live reload, `configError`, close code `4002`, the reserved `local` id, and the gateway's promise never to write `config.toml`.
- Decided while reviewing [Map: M2 — personal gateway over system SSH](https://github.com/bp-bitplane/bitplane-protocol/issues/44).

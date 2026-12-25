# Dev gateway in Docker

A `bpg-server` in a container, for driving a dev cc against a gateway that isn't cc's own. It serves two hosts:

- `local`: a local instance (`transport = "local"`), gateway-run: the gateway unpacks its embedded `bitplane-sessiond`, starts it and stops it on exit.
- `box`: a user-run host. The entrypoint starts `bitplane-sessiond --instance box serve` by hand, and the gateway reaches it over ssh to `dev@localhost` inside the container, as it would a real server.

The image builds `bitplane-sessiond`, `bp` and `bpg-server` from the plane's sibling checkouts (`bitplane-protocol`, `bitplane-sessiond`, `bitplane-cli`, `bitplane-gateway`), so it runs your working trees, uncommitted changes included.

## Before the first build

- Docker with BuildKit (Docker Desktop has it).
- The four checkouts side by side in one plane; the build context is the plane root.
- ghostty vendored in the sessiond checkout: `bitplane-sessiond/scripts/vendor-ghostty.sh`. The build compiles it with Zig inside the image and never fetches it.
- To build against the sibling protocol rather than the pinned rev, the gitignored `.cargo/config.toml` `[patch]` in `bitplane-sessiond` and `bitplane-gateway` (see their AGENTS.md). Without it, the pinned revs must be pushed.

## Run

From `bitplane-gateway`:

```zsh
setopt interactivecomments
# build the image and start the gateway on 127.0.0.1:7421
docker compose -f dev/docker/compose.yaml up --build
```

Only the gateway is published, on `127.0.0.1:7421`; sshd and both daemons stay inside the container.

Point a dev cc at it from `bitplane-cc`:

```zsh
setopt interactivecomments
# a dev cc that uses only this gateway: it starts, replaces and stops no gateway of its own
BITPLANE_CC_GATEWAY=http://127.0.0.1:7421 pnpm dev
```

With `BITPLANE_CC_GATEWAY` set, cc ignores its saved gateways, keeps its saved planes, tabs and sessions apart from the normal cc's, and refuses edits in the Gateways dialog, so it runs beside an installed cc without touching its gateway on `127.0.0.1:7420`. Its hosts `local` and `box` appear in the host filter. An installed cc can instead add `http://127.0.0.1:7421` in its Gateways dialog.

The port is not 7420: that is cc's own on-demand gateway. `BPG_DEV_PORT` picks another.

### Web pages

The gateway refuses requests from web pages unless their origin is allowed. `BPG_ALLOWED_ORIGINS` (comma-separated origins) lets a page served elsewhere, such as a browser cc on Vite, connect:

```zsh
setopt interactivecomments
# let a page on the Vite dev server connect
BPG_ALLOWED_ORIGINS=http://localhost:5173 docker compose -f dev/docker/compose.yaml up --build
```

### Loopback and "on this machine"

The gateway has no auth, so the port is published on loopback only. Because the URL is loopback, cc counts the `local` host as this machine and offers Open in VS Code for paths that only exist in the container (the spec's documented port-forward case). To see `local` the way a remote gateway's host looks, publish on all interfaces and add the gateway by your machine's name, on a network you trust:

```zsh
setopt interactivecomments
# publish on every interface; add http://<your-mac>.local:7421 in cc
BPG_DEV_BIND=0.0.0.0 docker compose -f dev/docker/compose.yaml up --build
```

## Day to day

```zsh
setopt interactivecomments
# rebuild after changing sessiond, bp, the gateway or the protocol
docker compose -f dev/docker/compose.yaml up --build
# a shell in the container as dev
docker compose -f dev/docker/compose.yaml exec -u dev gateway bash
# the user-run daemon's log
docker compose -f dev/docker/compose.yaml exec -u dev gateway tail -f /home/dev/.bitplane-dev/box.log
# start from an empty home: planes, sessions, settings and config.toml go
docker compose -f dev/docker/compose.yaml down -v
```

- **Hosts:** `~/.bitplane/gateway/config.toml` in the container, written from `config.toml` here on the first start only. Edit it there and restart the container; the gateway reads it once at startup.
- **Planes:** `~/planes` in the container (`bp` uses `BITPLANE_HOME_DIR`, which is `$HOME`). Create planes from cc, or with `bp` in the container shell.
- **Logs:** the gateway logs to the container's output; each host's bridge and daemon log to `~/.bitplane/gateway/state/hosts/<id>.log`.
- **`box` without a daemon:** `pkill -TERM -f 'instance box serve'` in the container shell; cc shows the `bridge` error ("no compatible daemon running") in its error boxes.
- **Starting `box` again by hand,** as a user would on a server: `bitplane-sessiond --instance box serve >>~/.bitplane-dev/box.log 2>&1 &`. cc sees a new instance. (`restart` and `shutdown --restore` subcommands come with protocol#59.)
- **State survives restarts** in the `home` volume, except the unpacked `local` daemon: the entrypoint clears `~/.bitplane/bin`, so a rebuild runs the new one. `docker stop` stops the local instance through its lifeline and sends `box` SIGTERM, so both save their sessions.

Rebuilds are incremental: cargo's registry, the target dir and Zig's cache live in BuildKit cache mounts.

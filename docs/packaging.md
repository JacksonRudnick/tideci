# Packaging notes (M15)

What M15 added and how it was checked. For user-facing setup, see the README.

## Image

- `Dockerfile`: `rust:1-bookworm` builder, `debian:bookworm-slim` runtime.
- Runtime packages: `git`, `openssh-client` (includes `ssh-keygen`), `ca-certificates`, `bash`, `coreutils`, `curl`, `procps` (for `uptime` and friends), `passwd`, `util-linux` (`setpriv`), `tini`.
- Lua and SQLite are vendored; the build sets `SQLX_OFFLINE=true` and uses the checked-in `.sqlx` data.
- Image defaults: `TIDE_DATA_DIR=/data`, `TIDE_LISTEN=0.0.0.0:8080`. The listen address differs from a host run (127.0.0.1:8080) because Docker published ports reach the container's own address, not its loopback. Because `TIDE_LISTEN` is set in the image, `listen` in `tideci.toml` has no effect in the container.
- Entrypoint is `tini --`, command `tide serve`. `tini` reaps processes orphaned by jobs running as children.
- The binary is stripped in the builder before copying to the runtime stage.

## Non-root user

`docker/tide-shim.sh` is installed as `/usr/local/bin/tide`; the binary lives at `/usr/local/libexec/tide`.

- Runs as root, reads `PUID`/`PGID` (default `1000:1000`), creates the group/user if missing, then drops with `setpriv` and execs the real binary.
- Ownership of `/data` is only fixed when the app user cannot write the data folder, `jobs/`, `ssh/`, or `tideci.db`. This avoids a recursive `chown` on every `docker exec` on filesystems like Colima's virtiofs, which report fixed owners.
- Because the shim is in `PATH`, both container start and `docker compose exec tideci tide ...` run as the app user. Other `docker compose exec` commands (not `tide`) run as root.

## Examples

- `compose.example.yml`: build + image `tideci:latest`, `127.0.0.1:8080:8080`, `./data:/data`, `PUID`/`PGID`, `stop_grace_period: 70s`, `restart: unless-stopped`.
- `nginx.example.conf`: HTTP→HTTPS redirect, TLS server block, `Host $http_host`, `X-Forwarded-Proto`, `X-Forwarded-For $remote_addr`, `proxy_buffering off` and a long read timeout on `/runs/` for the SSE log stream, `client_max_body_size 16m`.
- `Dockerfile.custom.example`: `FROM tideci:latest` plus `nodejs`/`npm`/`build-essential`, with a commented Rust toolchain block. The PUID/PGID shim still applies.

## Local tooling (this machine)

- Installed via Homebrew: `colima`, `docker`, `docker-buildx`, `docker-compose`.
- `~/.docker/config.json` has `cliPluginsExtraDirs` pointing at `/opt/homebrew/lib/docker/cli-plugins`.
- Colima started with `colima start --cpu 4 --memory 8 --disk 60 --vm-type vz --vz-rosetta` (aarch64 host, Rosetta for amd64 builds).

## Verified

- arm64: image build, compose up with an empty data folder, setup code from logs, setup in browser, job creation and run, live SSE logs, `docker compose exec` through the shim, custom `PUID`/`PGID`, clean stop while a run was active (stopped immediately, run recorded `cancelled`), custom image build and `node --version`/`gcc --version`.
- nginx: config tested with a self-signed cert on a non-default port; login and pages through the proxy worked; SSE events arrived once per second during a 5-second run, confirming `proxy_buffering off`.
- linux/amd64: `docker buildx build --platform linux/amd64 --load .` succeeded.
- On Colima, host-created files in `./data` appear root-owned inside the container and tideci-created files appear as the host user; the shim's writability check handles writing, but cloning a bare repo that lives inside `./data` with `git` fails ownership checks inside the container. Use a remote or served repo for jobs.

## Not done yet

- No registry publishing or GitHub Actions image workflow; compose builds locally.
- amd64 was build-checked only, not smoke-run.
- Screenshots are light theme because the current UI has no dark theme.
- Notifications and retention cleanup remain open milestones.

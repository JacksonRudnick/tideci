# tideci

A self-hosted automation and build runner. Jobs are written in Lua, kept in git repos, and run by a Rust daemon. The command is `tide`.

Jobs, runs, live logs, folders, settings, scheduling, notifications, and export/import work in the web UI. Retention cleanup is still planned. See `docs/design.md` for the design, `docs/roadmap.md` for the plan, and `docs/ui-concepts.html` for the UI concepts.

![Jobs and folders](docs/screenshots/jobs.png)

![A running job with live logs](docs/screenshots/run.png)

![Job configuration](docs/screenshots/job-config.png)

## Quick start

You need Docker with Compose.

1. Copy the example compose file, and set `PUID` and `PGID` to your host user's IDs (`id -u` and `id -g`):

   ```sh
   cp compose.example.yml compose.yml
   mkdir -p data
   docker compose up -d --build
   ```

2. Find the one-time setup code in the log:

   ```sh
   docker compose logs tideci
   ```

3. Open `http://localhost:8080` and enter the setup code. Setup creates one account and asks for the base URL, timezone, and limits.

On a remote server, forward the port to reach setup from your machine: `ssh -L 8080:127.0.0.1:8080 server`, then open `http://localhost:8080`.

The image (`tideci:latest`) is Debian slim with tideci, `git`, `ssh`, and basic shell tools. It runs as a non-root user with the `PUID`/`PGID` you set (the container starts as root, and the `tide` command drops to that user). Everything lives in `./data`: the database, jobs, workspaces, logs, and SSH key. The server waits up to 60 seconds for running jobs to stop; `stop_grace_period: 70s` in the compose file covers that.

Without Compose:

```sh
docker build -t tideci:latest .
docker run -d --name tideci --restart unless-stopped \
  -p 127.0.0.1:8080:8080 -v "$PWD/data:/data" \
  -e PUID=1000 -e PGID=1000 \
  --stop-timeout 70 tideci:latest
```

## Reverse proxy

Tideci serves HTTP internally; put HTTPS in front of it. `nginx.example.conf` has a server block to copy: it redirects HTTP to HTTPS, sets the forwarded headers, and turns off buffering for `/runs/` so live logs arrive as lines are written.

Replace `tide.home.lan` and the certificate paths, reload nginx, then set Base URL in **Settings** to the public HTTPS address, such as `https://tide.home.lan`. **Restrict direct access to tideci's listener:** the compose file binds it to localhost.

Only set `TIDE_TRUST_PROXY=true` when requests can reach tideci only through your trusted proxy; the compose example leaves it off. Configure the proxy to set `Host`, `X-Forwarded-Proto`, and `X-Forwarded-For` from the actual request. Do not forward untrusted client-supplied values. Forwarded addresses control login throttling.

## Configuration

| Setting | Default | Env var |
|---|---|---|
| Listen address | `127.0.0.1:8080` (`0.0.0.0:8080` in the image, so published ports work) | `TIDE_LISTEN` |
| Data folder | `/data` | `TIDE_DATA_DIR` |
| Scheduled queue cap (per job) | `10` | `TIDE_QUEUE_CAP` |
| Trust proxy | off | `TIDE_TRUST_PROXY` |

These settings can also be set in `tideci.toml` in the data folder; environment variables take precedence. The image sets `TIDE_LISTEN` as an environment variable, so `listen` in `tideci.toml` has no effect in the container. The per-job queue cap override is on the job page.

Base URLs must use HTTPS except for localhost development.

## Notifications

Set an ntfy server URL and topic in **Settings** to turn on notifications; the token is optional and stored as a secret. The server needs `curl` on its `PATH` (the base image includes it).

Failure alerts are sent only for the first failure of a streak. A job alerts when a run ends `failed`, `timed_out`, or `config_error`; `cancelled` and `interrupted` runs do not alert. Further failures stay quiet until a run passes. Each alert links to the run and includes the failed step, the error, and the last log lines. Turn off **Notify on failure** on a job to suppress its alerts.

Lua `notify("message")` sends a custom message through the same notifier, even when the job's failure alerts are off. Use **Send test notification** in Settings to check the setup.

## Maintenance

Run commands inside the running container. The `tide` command goes through the shim, so it runs as the same non-root user as the server and sees the same data folder. Other exec commands run as root:

```sh
docker compose exec tideci tide reset-password
docker compose exec tideci tide set-base-url https://tide.home.lan
docker compose exec tideci tide public-key
```

- `tide reset-password` needs an interactive terminal and revokes every existing session.
- `tide public-key` prints the server's SSH public key for private repositories. You can also see it in **Settings**.
- `tide set-base-url` fixes the base URL without opening the UI.

Back up the data folder (or use export/import in **Settings**, which encrypts secrets with a passphrase). It holds `tideci.db`, the jobs and their workspaces, logs, and the SSH key.

## Custom image

Jobs run inside the tideci container, so any tool a job calls must be in the image. `Dockerfile.custom.example` starts `FROM tideci:latest` and adds Node.js and a C toolchain as examples.

```sh
docker build -t tideci:latest .
docker build -f Dockerfile.custom.example -t tideci-custom .
```

Then replace `build: .` with `image: tideci-custom` in `compose.yml`, and run `docker compose up -d`. The `PUID`/`PGID` handling works the same way.

To let jobs run Docker commands, install the Docker CLI in your custom image and mount `/var/run/docker.sock` into the container. That is effectively root on the host, so do it only knowingly.

## Run a job file locally

```sh
tide run examples/jobs/hello.lua
tide run --check examples/jobs/hello.lua
tide run --param name=value examples/jobs/hello.lua
```

A job file returns a table with `steps`, and optional `params` and `always`:

```lua
return {
  params = { who = "world" },

  steps = {
    { name = "greet", run = { "echo", "hello {{who}}" } },
    { name = "check", run = function(ctx)
        log("running as " .. ctx.job.name)
      end },
  },
}
```

See `examples/jobs/` for complete jobs and `docs/design.md` section 4 for the file format, placeholders, sandbox, and injected functions.

To create a job in the UI, open **Jobs**, choose **New job**, and enter the repo URL, branch, and file path, such as `examples/jobs/fortune.lua`. Use **Refresh job file** on the Configuration tab to fetch and validate it without running it.

For repositories over SSH, add the public key from Settings, or run `tide public-key` with the same `TIDE_DATA_DIR`, and add it to GitHub. Public repositories can use their HTTPS URL without a key.

## Development

Run the server directly with cargo:

```sh
TIDE_DATA_DIR="$HOME/.local/share/tideci" cargo run -- serve
```

Open `http://localhost:8080` and enter the one-time setup code printed in the server log. Setup creates one account without changing existing jobs or runs.

The web UI provides:

- **Overview** with the folder tree and running jobs
- **Running** with active and queued runs, current step, elapsed time, and Cancel
- **Jobs** with folder and job management, job configuration, Run job, run history, and live run logs
- **Job file** with the current Lua file fetched from git in a read-only view
- **Settings** with server limits, the SSH public key, and TOML export/import with passphrase-encrypted secrets

`tide dev` reads and writes the database directly, so it works whether or not `tide serve` is running:

```sh
tide dev create-job "sites/build" --repo git@github.com:you/repo.git --file build.lua
tide dev list-jobs
tide dev run sites/build
tide dev list-runs sites/build
tide dev show-run sites/build 1
tide dev cancel 1
```

Use `tide dev --help` for all commands, including env vars, param overrides, pins, and queue caps.

## Exit codes

`tide run` exits with a code for the run's final status:

| Code | Status |
|------|--------|
| 0 | `passed` |
| 1 | `failed` |
| 2 | `config_error` |
| 3 | `timed_out` |
| 4 | `cancelled` (Ctrl+C or SIGTERM, including a second one that kills the run) |

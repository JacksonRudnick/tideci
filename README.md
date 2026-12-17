# tideci

A self-hosted automation and build runner. Jobs are written in Lua, kept in git repos, and run by a Rust daemon. The command is `tide`.

Jobs, runs, live logs, folders, settings, scheduling, and export/import work in the web UI. Notifications, retention cleanup, and packaging are still planned. See `docs/design.md` for the design, `docs/roadmap.md` for the plan, and `docs/ui-concepts.html` for the UI concepts.

## Run the server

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

To create a job, open **Jobs**, choose **New job**, and enter the repo URL, branch, and file path, such as `examples/jobs/fortune.lua`. Use **Refresh job file** on the Configuration tab to fetch and validate it without running it.

For repositories over SSH, add the public key from Settings, or run `tide public-key` with the same `TIDE_DATA_DIR`, and add it to GitHub. Public repositories can use their HTTPS URL without a key.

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

## Configuration

The server listens on localhost by default. Set `TIDE_LISTEN` to change the address, and `TIDE_DATA_DIR` to change the data folder. The default data folder is `/data`.

These settings, the per-job scheduled queue cap (`queue_cap`), and `trust_proxy` can also be set in `tideci.toml` in the data folder. Environment variables take precedence.

For access outside localhost, use HTTPS through a reverse proxy and set the base URL to its public HTTPS address. Tideci serves HTTP internally. **Restrict direct access to its listener.**

Only set `TIDE_TRUST_PROXY=true` or `trust_proxy = true` when requests can reach tideci only through your trusted proxy. Configure the proxy to set `Host`, `X-Forwarded-Proto`, and `X-Forwarded-For` from the actual request. Do not forward untrusted client-supplied values. Forwarded addresses control login throttling.

Live logs use server-sent events. Set `proxy_buffering off` for the log stream route in nginx so lines arrive immediately.

If you cannot sign in, run `tide reset-password` in an interactive terminal. It revokes every existing session. To fix an incorrect base URL without the UI, run `tide set-base-url https://tide.example.com` with the same `TIDE_DATA_DIR` as the server.

## Development CLI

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

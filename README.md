# tideci

A self-hosted automation and build runner. Jobs are written in Lua, kept in git repos, and run by a Rust daemon. The command is `tide`.

Early development. See `docs/design.md` for the design, `docs/roadmap.md` for the plan, and `docs/ui-concepts.html` for the agreed UI concepts.

## Run the server

```sh
TIDE_DATA_DIR="$HOME/.local/share/tideci" cargo run -- serve
```

Open `http://localhost:8080` and enter the one-time setup code printed in the server log. Setup creates one account without changing existing jobs or runs. The web UI provides setup, login, settings, folders and jobs, Run job, run history, and live run logs.

For repositories over SSH, add the public key from Settings (or `tide public-key` with the same `TIDE_DATA_DIR`) to GitHub. Public repositories can use their HTTPS URL without a key.

The server listens on localhost by default. Set `TIDE_LISTEN` to change the address, and `TIDE_DATA_DIR` to change the data folder (default `/data`). These settings, the per-job scheduled queue cap (`queue_cap`), and `trust_proxy` can also be set in `tideci.toml` in the data folder. Environment variables take precedence.

For access outside localhost, use HTTPS through a reverse proxy and set the base URL to its public HTTPS address. Tideci serves HTTP internally. **Restrict direct access to its listener.** Only set `TIDE_TRUST_PROXY=true` (or `trust_proxy = true`) when requests can reach tideci only through your trusted proxy. Configure the proxy to set `Host`, `X-Forwarded-Proto`, and `X-Forwarded-For` from the actual request; do not forward untrusted client-supplied values. Forwarded addresses control login throttling.

If you cannot sign in, run `tide reset-password` in an interactive terminal. It revokes every existing session. To fix an incorrect base URL without the UI, run `tide set-base-url https://tide.example.com` with the same `TIDE_DATA_DIR` as the server.

## Exit codes

`tide run` exits with a code for the run's final status:

| Code | Status |
|------|--------|
| 0 | `passed` |
| 1 | `failed` |
| 2 | `config_error` |
| 3 | `timed_out` |
| 4 | `cancelled` (Ctrl+C or SIGTERM, including a second one that kills the run) |

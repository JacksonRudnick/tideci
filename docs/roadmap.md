# tideci — Roadmap

Each milestone ends with something you can run and test. Don't start the next one until the "done when" list passes. Section numbers (§) refer to design.md, which is the source of truth for behavior.

Size: **S** = an evening or two, **M** = about a week of evenings, **L** = more than that.

---

## Phase 1 — The engine (no database, no web)

Goal: a job file runs correctly from the command line. Everything later builds on this, so it's worth getting it solid.

### M0 — Repo setup (S)
- [x] Cargo project: package `tideci`, binary `tide`
- [x] `rust-toolchain.toml`, `.gitignore`, `.dockerignore`, LICENSE, README stub
- [x] CLI skeleton with `clap`: `tide run <file>`, `tide serve` (empty for now)
- [x] CI: fmt, clippy, test

**Done when:** `cargo test` and CI pass on an empty project.

### M1 — Load and validate job files (M)
- [x] Lua state with sandbox (§4.6): only allowed libraries, memory limit
- [x] `required()` marker as Rust userdata
- [x] Loader (§4.7): result must be a table, known keys only, check `params`, `steps`, `always`
- [x] Steps read in order as a proper list. Gaps and non-list tables are errors
- [x] Placeholder parsing (§4.3): split arguments into text and param references, unknown names are errors
- [x] Collect all errors, with file and line where Lua gives one
- [x] `tide run --check <file>` prints the parsed job or all errors
- [x] Test fixtures: valid files, each kind of mistake, a file with 3 mistakes

**Done when:** every fixture gives the expected result, and error messages are readable without looking at the code.

**Watch out:** reading tables with `pairs` gives random order. Use list-style reading for `steps`.

### M2 — Run steps (M)
- [x] Fresh Lua state per run, with `ctx` built from file defaults
- [x] Command-list steps: fill placeholders, run without a shell
- [x] Function steps: call with `ctx`
- [x] `cmd` (with `opts.capture`), `log`, `notify` (stub that just logs) as globals, erroring during load
- [x] `ctx.job` (not `ctx.task`)
- [x] Run-level info stored as Lua app data (§7.5)
- [x] First failed step stops the run. `always` runs at the end with `ctx.status` and `ctx.failed_step`
- [x] `tide run <file>` runs in the current folder, logs to the terminal
- [x] `--param name=value` flag to override params

**Done when:** `examples/jobs/hello.lua` and a fake build job run end to end, failures stop at the right step, and `always` sees the right status.

### M3 — Solid process handling (M)
- [x] Pipes for stdout and stderr, read on two threads at the same time
- [x] Line handling: number and timestamp each line, one shared `mask` function for every outward path
- [x] Scrubbed child environment (`PATH`, `LANG`, and a fresh temporary `HOME` per run; the job's own folder from M4; job env vars come with M4 and M8)
- [x] Per-run log size cap that keeps draining the pipes
- [x] Each child in its own process group
- [x] Deadline and cancel flag, checked in the `cmd` wait loop
- [x] Lua instruction hook checking the deadline and cancel flag (§4.6)
- [x] Kill the whole process group on timeout or cancel, reap it
- [x] `always` grace period after a timeout
- [x] Ctrl+C in `tide run` acts as cancel

**Done when these tests pass:**
- a process printing a lot to both stdout and stderr finishes (no hang)
- `sleep 100` with a 1s timeout ends as `timed_out`
- a script that starts background children leaves **nothing** running after a timeout (check with `ps`)
- `while true do end` in a function step ends as `timed_out`
- a secret param value never appears in output

**Watch out:** this is the milestone where subtle bugs hide. The hang and leftover-process tests are the important ones.

---

## Phase 2 — Server core (database, git, queue)

Goal: tideci runs as a service, stores jobs and runs, and fetches job files from git. Still no web UI; use a small dev CLI to create jobs.

### M4 — Database (M)
- [x] sqlx with SQLite, WAL mode, migrations in `src/db/migrations/`
- [x] Tables from §12
- [x] Query modules per table group
- [x] `cargo sqlx prepare` and commit `.sqlx/`. Add a CI check that it's up to date
- [x] Data folder layout (§3.1) created on startup
- [x] Dev CLI: `tide dev create-job`, `tide dev list-jobs`

**Done when:** jobs and folders can be created, listed, and nested, and survive restarts.

### M5 — Git (M)
- [x] `GIT_SSH_COMMAND` in the child environment, pointing at the key and `known_hosts`
- [x] Generate the ed25519 key on first start. Command to print the public key
- [x] `known_hosts` with GitHub's published keys built in, strict checking
- [x] Partial clone with sparse checkout into `.gitcache/` (§5.2)
- [x] Fetch newest or pinned commit, compare commit and content hash, save new versions
- [x] Fetch failure: fall back to the saved copy with a warning (pinned jobs use their commit's saved copy, found in `job_commits`), fail if that row is missing
- [x] Record the version on each run

**Done when:** a job pointed at a real private repo fetches only its Lua file, editing and pushing the file creates a new version, and unplugging the network falls back correctly.

**Watch out:** check what `.gitcache` actually downloads on a big repo. If it pulls everything, the clone flags are wrong.

### M6 — Dispatcher and run lifecycle (L)
- [x] `tide serve` starts tokio and the dispatcher
- [x] Run rows and the full lifecycle (§7.4): fetch → load → params → steps → always → status
- [x] Per-job run numbers
- [x] Each run on its own blocking thread, talking over channels
- [x] Queue in the database: every trigger is its own run, oldest first, one running per job, concurrency limit. No folding
- [x] Scheduled-trigger queue cap per job (default 10, `tideci.toml`, per-job override)
- [x] Logs written to `jobs/<id>/runs/<n>.log`
- [x] Params merge with saved overrides (§4.2), required check, saved per run
- [x] Startup recovery: `running` → `interrupted`
- [x] Shutdown: stop new runs, cancel running jobs and run `always` within the grace period (60s total), kill, mark interrupted
- [x] Dev CLI: `tide dev run <job>`, `tide dev cancel <run>`

**Done when:** 5 jobs queued at once with a limit of 2 run correctly, killing the daemon mid-run leaves `interrupted` runs after restart, and `docker stop`-style shutdown works.

---

## Phase 3 — Web UI

Goal: you can do everything from the browser.

### M7 — Auth and setup (M)
- [x] axum app, askama templates, embedded static files (htmx deferred until an interaction needs it; setup uses a small JS file)
- [x] Setup code printed on first start, setup page (account + §2.1 settings)
- [x] argon2id passwords, session cookies with hashed tokens
- [x] `tide reset-password` (also deletes all sessions)
- [x] Login and logout, with per-IP failed-login throttling. Every other page requires a login
- [x] Setup code is single-use, and `/setup` returns 404 once setup is complete

**Done when:** a fresh data folder walks you through setup, the setup page refuses a wrong code, and a reset password works.

### M8 — Jobs and runs in the browser (L)
- [x] Responsive app shell and navigation: Overview, Running, Jobs, Settings; Overview is the landing page
- [x] Overview with folder directory and Running now side by side on desktop, stacked on mobile
- [x] Expandable terminal-style folder tree with latest job statuses; folders optional, jobs may sit at the top level
- [x] Create, rename, move, and delete folders and jobs (delete blocked while running, non-empty folders refused)
- [x] Create job form with tideci folder selector modal: searchable expandable tree plus "No folder" / top-level choice
- [x] Running view with active and queued runs, current step, elapsed time, live-log link, and Cancel
- [x] Job page with Runs tab first (history + prominent Run job action) and Configuration second tab (all settings, env and param overrides with secret toggles, orphaned overrides, config errors)
- [x] Refresh button (fetch + validate without running)
- [x] Dedicated Run job page with prefilled editable params and optional job file version
- [x] Run history and run page with static log and step list (live log in M9)

**Done when:** you can set up and run your Game of Life job entirely from the browser.

### M9 — Live logs (M)
- [ ] Broadcast registry keyed by run ID
- [ ] SSE route: subscribe, send the file, then live lines, skipping duplicate line numbers
- [ ] End event when the run finishes
- [ ] Run log follows new output and pauses when scrolled up, with a Resume following control
- [ ] nginx config with `proxy_buffering off`, tested behind the proxy

**Done when:** opening a run halfway through shows the full log with no gaps or duplicates, and it works through nginx.

---

## Phase 4 — Automation

Goal: jobs run on their own and tell you when something breaks. **After this phase tideci is usable day to day.** Switch your real jobs over here.

### M10 — Scheduler (M)
- [ ] Cron parsing with a timezone-aware crate
- [ ] Global timezone setting
- [ ] Next 5 run times shown in the editor and on the job page
- [ ] Enqueue on schedule up to the per-job queue cap, recording skipped triggers on the job page
- [ ] Catch-up on startup for jobs with it turned on

**Done when:** an every-minute job runs every minute, and a daylight saving change doesn't double-run or skip anything unexpected. Test this by faking the clock, not by waiting until March.

### M11 — Notifications (S)
- [ ] `Notifier` trait, ntfy backend, settings page
- [ ] Notify-on-failure checkbox, failure alert content (§9), sent only on the first failure of a streak (no recovery alert)
- [ ] Real `notify()` in Lua
- [ ] "Send test notification" button

**Done when:** a failing job pings your phone once with a working link, and further failures stay quiet until it passes.

### M12 — Move real jobs over (S)
- [ ] Game of Life README job on tideci, cron job removed
- [ ] At least one build job
- [ ] Run it for a week. Write down everything that annoys you

---

## Phase 5 — Polish

### M13 — Run details (M)
- [ ] Step timing and failure details on the run page
- [ ] "View job file" for the version used, diff against the previous version
- [ ] Workspace browser: read-only, path checks (§10.2), wipe button
- [ ] Retention cleanup task (age or last 10 runs per job, prune unreferenced file versions)

**Done when:** a path like `../../etc/passwd` in the workspace browser is refused (write a test for it).

### M14 — Export / import (M)
- [ ] TOML export, secrets encrypted with `age`
- [ ] Import with passphrase, preview, merge

**Done when:** export, wipe the data folder, set up fresh, import, and every job and secret comes back.

### M15 — Packaging (S)
- [ ] Multi-stage Dockerfile: compile in a Rust image, copy the binary + `git` + `ssh` into a Debian slim runtime image, built for linux/amd64 and linux/arm64
- [ ] Non-root user with configurable user/group IDs
- [ ] `Dockerfile.custom.example`, `compose.example.yml` (with stop timeout), `nginx.example.conf`
- [ ] README quick start, screenshots

**Done when:** someone could run it from the README alone.

### M16 — tideci builds itself (S)
- [ ] `tide.lua` in the tideci repo: fmt, clippy, test, build image

---

## After v1 (see §16)

Webhooks first, since the trigger columns already support them. Then polling for code commits, typed params, and the rest of §16, based on what M12 showed you actually need.

---

## Rules for staying on track

- **Phase 1 is the foundation.** If M3's tests are flaky, fix that before touching the web UI.
- **Use it as soon as possible.** M12 is the real test. Things you think you need before it can usually wait until after it.
- **New ideas go to §16 in DESIGN.md,** not into the current milestone.

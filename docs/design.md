# tideci design

A self-hosted automation and build runner. Jobs are written in Lua, kept in git repos, and run by a Rust daemon. You manage everything through a web UI.

Package and repo: `tideci`. Binary and command: `tide`.

---

## 1. Goals and non-goals

**Goals (v1)**
- Run scheduled scripts and build jobs on a home server.
- Jobs are Lua files in git; *when* and *how* they run is set in the UI.
- Live logs, run history, failure alerts.
- Small enough for one person to build and maintain.

**Non-goals (v1)**
- Multiple users or permissions.
- Running jobs in their own containers.
- Webhooks (planned, see §16).
- Distributed workers.

---

## 2. Deployment

- Ships as a Docker image. The image is Debian slim so images built `FROM` it can use apt. It contains tideci, `git`, `ssh`, and basic shell tools. Published for linux/amd64 and linux/arm64. Lua and SQLite are vendored so there are no system library dependencies.
- **Tools for jobs:** you build your own image `FROM` the tideci image and add what your jobs need, such as cargo and node.
- **Optional:** mount the Docker socket so jobs can `docker run` other images. This is effectively root on the host, so it's off unless you set it up.
- **Data:** one bind-mounted host folder, for example `/srv/tideci` mounted at `/data`. It holds the database, job folders, logs, and the SSH key.
- **User:** runs as a non-root user. User and group IDs are set by env vars so permissions on the bind mount work.
- **Reverse proxy:** served behind nginx on a subdomain, for example `tide.home.lan`. The log stream route needs `proxy_buffering off`.
- **Stopping:** Docker's stop timeout should be set to at least the shutdown wait (§7.7), for example `stop_grace_period: 70s`.

### 2.1 Startup config

Only settings needed before the web server starts live outside the database:

| Setting | Default | Env var |
|---|---|---|
| Listen address | `0.0.0.0:8080` | `TIDE_LISTEN` |
| Data folder | `/data` | `TIDE_DATA_DIR` |
| Scheduled queue cap (per job, see §6) | `10` | `TIDE_QUEUE_CAP` (`queue_cap` in toml) |
| Trust proxy (use `X-Forwarded-For` for login throttling, §10.1) | off | `TIDE_TRUST_PROXY` |

An optional `tideci.toml` in the data folder can set these too. Environment variables take precedence. The queue cap can be overridden per job on the job page.

Everything else is stored in the database and set in the UI. First-time setup asks for these with defaults filled in:

| Setting | Default |
|---|---|
| Base URL (for links in alerts) | none, asked |
| Timezone | `UTC` |
| Max concurrent runs | `2` |
| Log retention | 30 days (or the last 10 runs per job, whichever keeps more) |
| Max log size per run | 50 MB |

---

## 3. Concepts

- **Folder:** organizes jobs in the UI. Can nest without limit. No settings of its own.
- **Job:** points at one Lua file in one git repo, plus its UI settings.
- **Run:** one execution of a job. Has a global ID and a per-job number (`build #14`).
- **Trigger:** what started a run. v1: `schedule`, `manual`. Later: `webhook`.

### 3.1 Data folder layout

```
/data/
  tideci.db
  tideci.toml          (optional)
  ssh/
    id_ed25519
    id_ed25519.pub
    known_hosts
  jobs/
    <job_id>/
      job.lua          (cache of the version in use; the source of truth is job_file_versions)
      .gitcache/       (partial clone, hidden in UI)
      workspace/       (steps run here; persists between runs)
      runs/
        <run_number>.log
```

Job folders are named by internal ID, not by UI path, so renaming or moving a job in the UI never touches the disk.

---

## 4. Job files (Lua)

### 4.1 Format

A job file returns one table with three keys:

| Key | Required | What it is |
|---|---|---|
| `params` | no | Table of param name to default string, or `required()` |
| `steps` | yes | Ordered list of steps |
| `always` | no | Function run at the end of every run, pass or fail |

Each step is a table with:
- `name`: string, unique within the job
- `run`: either a **command list** (list of strings) or a **function** taking `ctx`

Example:

```lua
return {
  params = {
    commit = "main",
    out_dir = "/srv/site",
    api_key = required(),
  },

  steps = {
    { name = "clone", run = function(ctx)
        cmd({ "git", "-C", "site", "fetch", "origin" }, { ignore_failure = true })
        cmd({ "git", "clone", "git@github.com:me/site.git", "site" }, { ignore_failure = true })
        cmd({ "git", "-C", "site", "checkout", ctx.params.commit })
      end },
    { name = "build", run = { "make", "-C", "site", "OUT={{out_dir}}" } },
    { name = "deploy", run = function(ctx)
        cmd({ "cp", "-r", "site/dist", ctx.params.out_dir })
        log("deployed " .. ctx.params.commit)
      end },
  },

  always = function(ctx)
    if ctx.status ~= "passed" then
      notify(ctx.job.name .. " ended with " .. ctx.status)
    end
  end,
}
```

### 4.2 Params

- **Strings only** in v1.
- `required()` marks a param with no default. A run with a required param still unset refuses to start and names the missing param.
- **Final value, lowest to highest priority:**
  1. file default
  2. trigger value (none in v1)
  3. saved UI override
  4. Run job value (one run only)
- A param removed from the file leaves its saved override **orphaned**. The UI shows it as unused with a delete button.
- Params can be marked **secret** in the UI: hidden after saving, masked in logs.
- The code commit a job builds is a param the job uses itself. tideci does not check out code.

### 4.3 Placeholders

- In command lists only: `{{name}}` is replaced with the param's final value.
- Replacement happens **inside each argument separately**. Arguments are never joined into a shell string, so values with spaces or `;` stay one harmless argument.
- Arguments are split into text pieces and param references at load time.
- Unknown param names are a load-time error.
- No escape syntax. If you need a literal `{{`, use a function step.

### 4.4 `ctx`

| Field | Meaning |
|---|---|
| `ctx.params` | Final merged params |
| `ctx.job` | Job info: `name`, `path` (UI folder path), `schedule` |
| `ctx.git` | `repo`, `branch`, `commit` of the **job file version** |
| `ctx.run_id`, `ctx.run_number` | Run identifiers |
| `ctx.status` | In `always` only: `passed`, `failed`, `timed_out`, `cancelled` |
| `ctx.failed_step` | In `always` only: name of the failed step, or nil |

### 4.5 Injected functions

| Function | Usable at load | What it does |
|---|---|---|
| `required()` | yes | Returns a marker value (Rust userdata) meaning "no default" |
| `cmd(argv, opts?)` | no | Runs a process. See §7.5 |
| `log(...)` | no | Writes a line to the run log, joining arguments with spaces |
| `notify(message)` | no | Sends through the configured notifier. Does nothing if none is configured |

Functions marked "no" error with "only usable inside a step" if called while the file is loading.

### 4.6 Sandbox

Allowed: `string`, `table`, `math`, and `os.time`, `os.date`, `os.getenv`.
Not allowed: `io`, `require`, the rest of `os`, `load`/`dofile`.

Anything that touches files or the system goes through `cmd`, so it shows up in the run log.

The sandbox is not a security boundary (see §15): `cmd` runs arbitrary processes as the tideci user.

Limits on every Lua state:
- Memory limit, for example 64 MB.
- Instruction hook every ~10,000 instructions that checks the run's deadline and cancel flag and raises an error if either is hit. During loading, the hook enforces a short load deadline, for example 2s.

### 4.7 Loading and validation

Run on every fetch, both to validate and to update the UI.

1. Create a fresh Lua state with the sandbox and limits.
2. Inject `required` plus the other globals (in their "not usable yet" form).
3. Run the file with the chunk named after its path, so errors read `tide/build.lua:7: ...`.
4. The result must be a table with only the keys `params`, `steps`, and `always`. Unknown keys are errors, with a "did you mean" hint.
5. `params`: string keys, values either strings or the `required()` marker.
6. `steps`: a proper list (keys 1..n, no gaps), read in order. Each step has a unique string `name` and a `run` that is a list of strings or a function. Command lists are split into placeholder pieces, and every reference must exist in `params`.
7. `always`: missing or a function.
8. **Collect every error**, not only the first.

**On success:** save the params list (name, default, required) as the job's "last good" params, which the UI uses.
**On failure:** the run ends with status `config_error` and the errors are shown. The UI keeps the last good params.

At run time the file is loaded again in a fresh state on the run's thread (§7.1). Step functions are called from that state.

---

## 5. Git

### 5.1 Access

- On first start, tideci generates an ed25519 key in `/data/ssh/`. The settings page shows the public key to add to GitHub.
- The key can read every repo your account can. Deploy keys are a possible later upgrade.
- **Host keys:** GitHub's published host keys ship with tideci and are written to `known_hosts`. `StrictHostKeyChecking=yes` is always on. Settings has a field for adding other hosts.
- git runs as the `git` command (shelled out), using `GIT_SSH_COMMAND` to point at the key and known_hosts.

### 5.2 Fetching the job file

- Each job has: repo URL, branch, file path, and an optional pinned commit.
- `.gitcache/` is a partial clone (`--filter=blob:none --sparse --no-checkout`) with sparse checkout set to only the job file. Only that file's contents are downloaded.
- **When it's fetched:** at the start of every run, and when you press Refresh on the job page. No polling in v1.
- **What gets used:**
  - Not pinned: the newest commit on the branch.
  - Pinned: that commit.
  - Run job can set a one-time job file version (commit).
- **Change detection:** compare the commit hash and a SHA-256 of the file contents with the saved copy. If they're unchanged, use the saved `job.lua`.
- **Fetch fails** (network, GitHub down): use the saved copy and write a warning at the top of the run log. Unpinned jobs use their current version; pinned jobs use the saved copy of their commit, found in `job_commits`. Only a fetch of the newest commit moves the current version: a pinned or one-off run's commit does not. If there is no saved copy, the run fails with a clear message.
- Each fetched version is stored once in `job_file_versions` (only when the content changed), and each commit it was fetched at is recorded in `job_commits`. Every run points at the version it used, so the run page can show the file and a diff against the previous version.

---

## 6. Scheduling

- Cron expressions use a crate that handles timezones and daylight saving. The chosen crate must pass fake-clock tests for spring-forward and fall-back: run once right after the spring gap, and once at the first fall occurrence. Swap the crate if it fails.
- One global timezone (default UTC). The UI shows next run times in that zone.
- The schedule editor previews the next 5 run times as you type.
- **Missed runs** (tideci was down at a scheduled time): per-job "catch up" checkbox, off by default. When on, the job runs once on startup no matter how many times were missed.
- **Overlap:** triggers are never folded. Every trigger creates its own run, and a job's runs execute one at a time in run order.
- **Queue cap:** at most 10 queued runs per job from **scheduled** triggers (default; global in `tideci.toml`, overridable per job). A scheduled trigger over the cap is skipped: it is recorded as a run with status `skipped` (it takes a run number, and the error says why), and shown on the job page. The cap is the job's own `queue_cap`, else `TIDE_QUEUE_CAP`, else `queue_cap` in `tideci.toml`, else 10. Manual runs are always queued. Catch-up enqueues exactly one run.

---

## 7. Runs

### 7.1 Threading

- tokio runs the web server, scheduler, and dispatcher.
- Each run gets its own blocking thread (`spawn_blocking`). The thread fetches and validates the job file and supervises the run, but the steps run in a supervised job process (`tide exec-job`) in their own process group, so a stop can always end them. The supervisor follows the job's events and writes the run log. Lua never crosses threads.
- Parts talk over channels:
  - scheduler or UI to dispatcher: "enqueue run"
  - dispatcher to runner thread: start
  - runner to dispatcher: status changes
  - runner to log broadcast: lines (§8)

### 7.2 Dispatcher

- The queue is the runs with status `queued` in the database, so it survives restarts.
- Starts queued runs oldest first, up to max concurrent runs.
- One run per job at a time. This also keeps runs from fighting over the workspace.

### 7.3 Statuses

`queued` to `running`, then one of:
`passed`, `failed`, `timed_out`, `cancelled`, `config_error`, `interrupted`, `skipped`

A scheduled trigger over the queue cap is recorded directly as `skipped` and never runs (§6). A queued run that is cancelled becomes `cancelled` without starting.

### 7.4 Lifecycle of one run

1. Create the run row (`queued`), with its trigger type and details.
2. Dispatcher picks it up and sets `running`. Create the log file.
3. Fetch the job file (§5.2) and record which version was used.
4. Load and validate (§4.7). On errors, set `config_error`, notify, and stop.
5. Merge params (§4.2). If a required param is missing, set `failed` with a clear message.
6. Save the final params on the run, with secret values masked.
7. Set the deadline = now + job timeout (default 30 min).
8. Run the steps in order inside `workspace/`. Record each step's start, end, and status. The first failed step stops the run.
9. Run `always` if it exists. It gets its own short grace period, for example 60s, even after a timeout.
10. Set the final status. Send notifications (§9). Drop the Lua state.

### 7.5 `cmd`

- `cmd(argv, opts?)`: `argv` is a list. The first item is the program, the rest are arguments. No shell. For shell features, write `cmd({ "sh", "-c", "..." })` explicitly.
- `opts.ignore_failure` (default false).
- `opts.capture` (default false): when true, `cmd` also returns the captured stdout as `out`. Output is still written to the log, masked.
- Started with: working dir = the job's `workspace/`, stdin = null, its own process group. Env is **scrubbed**, not inherited: `PATH`, `LANG`, `HOME` (the job's own folder; a fresh temporary folder per run until jobs have folders, removed when the run ends), the job's UI env vars, and `GIT_SSH_COMMAND` (tideci's key and `known_hosts`, `StrictHostKeyChecking=yes`). A job's own env vars can override these.
- **Output:** stdout and stderr are piped and read on two threads at the same time. Each line goes through the single `mask` function (secret values replaced with `***`), is written to the log file, and sent to the run's broadcast channel. Every outward path (log, SSE, ntfy payloads, `runs.error`, `fetch_warning`, `run_params`) uses the same function.
- **Log cap:** after the per-run log size cap (default 50 MB) is hit, one "log truncated" line is written and further lines are dropped, but the pipes are still drained so the process never blocks.
- **Waiting:** poll every 50ms. Check the deadline and the cancel flag. On either, kill the whole process group with SIGKILL, reap the process, and raise an error.
- **Result:** a non-zero exit (or being killed by a signal) raises an error unless `ignore_failure` is set. Otherwise it returns `{ ok = bool, code = int|nil, out = string|nil }` (`out` only with `capture`).
- `cmd` echoes `$ <argv>` to the log before running.

### 7.6 Timeout and cancel

- One deadline per run.
- Cancel sets a flag on the run.
- Both are checked in the `cmd` wait loop and in the Lua instruction hook.
- Result: `timed_out` or `cancelled`. `always` still runs.

### 7.7 Crash recovery and shutdown

- **Startup:** any run still `running` becomes `interrupted` (it was killed by a crash). `always` cannot run for these; it is best-effort. Queued runs stay queued.
- **Shutdown on SIGTERM:**
  1. Stop starting new runs.
  2. Cancel running jobs and let `always` run within a grace period of 60s total.
  3. Kill the remaining process groups.
  4. Mark runs that didn't finish as `interrupted`, with a note.
- There are no per-step timeouts; the run deadline is the only one.

### 7.8 Workspace

- `workspace/` persists between runs.
- The UI has a "wipe workspace" button, disabled while the job is running.

---

## 8. Logs

- One file per run: `jobs/<id>/runs/<number>.log`. Every line is prefixed with a line number and timestamp.
- Each running run has an in-memory broadcast channel (a registry keyed by run ID).
- **Live view over SSE:**
  1. Subscribe to the channel.
  2. Read the file and send its lines.
  3. Send channel lines, skipping any with a line number already sent.
  4. When the run ends, send an end event and close.
- A finished run's log is read from the file.
- **Retention:** runs older than the retention setting (default 30 days) are deleted along with their log files, but the last 10 runs per job are always kept. File versions that no remaining run references, and that aren't the job's current or pinned version, are pruned. A daily cleanup task does this.

---

## 9. Notifications

- A `Notifier` trait with one method: send `{ title, message, priority, link }`.
- v1 backend: **ntfy**, optional. Settings: server URL, topic, optional token (secret). The URL may be http or https; the topic is up to 64 letters, numbers, dashes or underscores. Blank token keeps the saved one; a "Clear saved token" checkbox removes it. If URL or topic is empty, nothing is sent.
- Configured once, globally. The Settings page has a "Send test notification" button that uses the saved settings.
- Per-job "notify on failure" checkbox, on by default.
- **Failure alert:** sent only for the **first failure of a streak**. Only `failed`, `timed_out`, and `config_error` alert; `cancelled`, `interrupted`, and `skipped` never alert. Only a `passed` run resets the streak; the other non-failure outcomes leave it unchanged. Further consecutive failures stay quiet until a run passes. Contents: job path and name, run number, status, failed step, error message, the last ~10 log lines, and a link (needs the base URL). The title is `tideci: <job path> <status>`. ntfy gets `Title`, `Priority` (3), optional `Click`, and an optional `Authorization: Bearer` token.
- The alert is sent after the final status is recorded. If sending fails, one masked warning line is written to the run log and the run status is unchanged.
- There is no recovery alert.
- Lua `notify(message)` logs a masked `notify:` line and sends a custom message through the same notifier, ignoring the per-job failure checkbox. A failed send logs a warning and does not fail the step.

---

## 10. Web UI

Stack: axum + askama templates, with small plain JavaScript files where needed. htmx is deferred until an interactive screen needs it. SSE for live logs.

The UI follows the **Compact library** concept in `docs/ui-concepts.html`: the palette, dense rows, sidebar layout, terminal-style folder tree, and status badges shown there. It must work on desktop and mobile. `docs/ui-concepts.html` contains static mockups, not the running app.

### 10.1 Auth

- One user, with multiple simultaneous browser sessions allowed.
- **First start:** tideci prints a one-time setup code to its log. The code rotates on restart until setup completes. Setup is two steps: account first, then server settings. Existing jobs and runs are preserved. The code is single-use, and `/setup` returns 404 once setup is complete. If setup fails validation on the server, non-secret values are kept and passwords must be re-entered.
- Failed login and setup attempts are throttled with an increasing delay per source IP (`X-Forwarded-For` is used only when trust proxy is on).
- Passwords are hashed with argon2id and must be at least 12 characters, with no composition rules.
- Sessions use a random token in an `HttpOnly`, `SameSite=Lax` cookie (`Secure` when the configured base URL uses HTTPS), with a fixed 30-day expiry from login. Only the token's hash is stored. Logout revokes the current session.
- State-changing requests require a matching `Origin` header and a CSRF token bound to the session. The CSRF cookie follows the same `Secure` rule as the session cookie.
- The server listens on localhost by default. Base URLs must use HTTPS except for localhost development. Forwarded addresses and protocol are trusted only when `trust_proxy` is enabled; restrict direct access to the listener when using a proxy.
- `tide reset-password`, run with `docker exec -it`, prompts in an interactive terminal, resets the password and deletes all existing sessions.
- `tide set-base-url`, run locally, corrects an incorrect base URL without signing in.

### 10.2 Pages

Navigation is a sidebar with **Overview**, **Running**, **Jobs**, and **Settings**. After login the user lands on Overview. On mobile the sidebar becomes a top navigation and sections stack.

- **Overview:** the folder directory and currently running jobs together. On desktop they sit side by side; on mobile they stack. Includes job search, New job, and running entries with status, current step, elapsed time, and a link to the run.
- **Folder tree:** expandable terminal-style tree with folders optional; jobs can also sit at the top level. Shows each job's latest status. The Jobs page adds search and New folder / New job actions.
- **Create job:** form for job name, tideci folder, repo URL, branch, and job file. Choosing a folder opens a searchable folder-selector modal with the same expandable tree and a "No folder" / top-level choice. This selects a tideci folder, not a directory in the Git repository.
- **Job page:** opens on the **Runs** tab with recent runs (number, status, trigger, commit, duration) and a prominent **Run job** action. **Configuration** is a second tab containing repo, branch, file path, schedule, timeout, env vars, param overrides, catch-up, notify, pin, queue cap override, config errors, and workspace actions. Save and Refresh live there.
- **Job and folder delete:** blocked while the job is running. A confirm dialog shows the run count. Queued runs are discarded, and database rows and `jobs/<id>/` are removed. Non-empty folders can't be deleted.
- **Run job:** a dedicated page, not a modal, even for jobs with no parameters. Shows prefilled, editable params for this run (secret fields masked), an optional job file version, Start run, and Cancel.
- **Running:** active runs and queued jobs. Each active entry shows the current step, elapsed time, a link to the live log, and Cancel.
- **Run page:** step list with statuses, live or finished log, params used, a "view job file" link, and a diff against the previous version. The log follows new output and pauses when the user scrolls up, with a Resume following control.
- **Workspace browser:** read-only tree and text file viewer. Every requested path is resolved (including `..` and symlinks) and must stay inside the job's `workspace/`. Text files only, capped at 1 MiB; larger files show only their size, binary files show "binary file". Files are shown as written, with no secret masking.
- **Settings:** base URL, SSH public key, timezone, max concurrent runs, max log size, retention, ntfy, export, and import. The timezone is used for scheduling; retention cleanup is not built yet. Future: known hosts.

---

## 11. Export / import

- **Format:** TOML. Contains folders, jobs, settings, env vars, and param overrides. Your login, run history, logs, file versions, and workspaces are not included.
- **Secrets:** env secrets, secret param overrides, and the ntfy token are encrypted with a passphrase you type at export, using the `age` crate in passphrase mode. Everything else stays readable.
- **Import:**
  1. Ask for the passphrase.
  2. Show a preview of what will be added and what will be updated.
  3. Merge adds new jobs and folders and fully overwrites matches by folder path and job name, as shown in the preview. Leave everything else alone.

---

## 12. Data model (SQLite)

Uses sqlx, WAL mode, and numbered migration files.

**users**
| column | type | notes |
|---|---|---|
| id | integer pk | |
| username | text unique | |
| password_hash | text | argon2id |
| created_at | timestamp | |

**sessions**
| column | type | notes |
|---|---|---|
| token_hash | text pk | |
| user_id | integer fk | |
| expires_at | timestamp | |

**settings**
| column | type | notes |
|---|---|---|
| key | text pk | such as `base_url`, `timezone`, `max_concurrent`, `retention_days`, `ntfy_url`, `ntfy_topic`, `ntfy_token`, `max_log_mb`, `setup_complete` |
| value | text | |
| is_secret | bool | |

**known_hosts**
| column | type | notes |
|---|---|---|
| id | integer pk | |
| host | text | |
| key_line | text | |
| builtin | bool | GitHub's keys |

**folders**
| column | type | notes |
|---|---|---|
| id | integer pk | |
| parent_id | integer fk null | null = top level |
| name | text | unique per parent |

**jobs**
| column | type | notes |
|---|---|---|
| id | integer pk | also the disk folder name |
| folder_id | integer fk null | |
| name | text | unique per folder |
| repo_url | text | |
| branch | text | |
| file_path | text | default `tide.lua` |
| schedule | text null | cron |
| timeout_secs | integer | default 1800 |
| catch_up | bool | default false |
| notify_on_failure | bool | default true |
| queue_cap | integer null | null = global default (10) |
| next_due_at | timestamp null | next scheduled trigger, UTC seconds |
| pinned_commit | text null | |
| current_version_id | integer fk null | last good job file version |
| last_config_error | text null | |
| next_run_number | integer | |
| created_at | timestamp | |

**job_params** (from the last good load)
| column | type | notes |
|---|---|---|
| job_id | integer fk | |
| name | text | |
| default_value | text null | null = required |

**job_param_overrides**
| column | type | notes |
|---|---|---|
| job_id | integer fk | |
| name | text | may be orphaned |
| value | text | |
| is_secret | bool | |

**job_env**
| column | type | notes |
|---|---|---|
| job_id | integer fk | |
| key | text | |
| value | text | |
| is_secret | bool | |

**job_file_versions**
| column | type | notes |
|---|---|---|
| id | integer pk | |
| job_id | integer fk | |
| commit_sha | text | the commit the file came from |
| content_hash | text | unique per job |
| content | text | |
| fetched_at | timestamp | |

**job_commits**
| column | type | notes |
|---|---|---|
| job_id | integer fk | with commit_sha, the primary key |
| commit_sha | text | every commit the job was fetched at |
| version_id | integer fk | the version that commit's file matched |

**runs**
| column | type | notes |
|---|---|---|
| id | integer pk | global ID |
| job_id | integer fk | |
| number | integer | unique per job |
| status | text | §7.3 |
| trigger_type | text | `schedule`, `manual`, later `webhook` |
| trigger_detail | text (JSON) | manual runs: `{"version": commit, "params": {...}}`, each optional |
| version_id | integer fk null | job file version used |
| fetch_warning | text null | |
| failed_step | text null | |
| error | text null | |
| cancel_requested | integer | 1 once `tide dev cancel` asks for the run to stop |
| queued_at / started_at / finished_at | timestamp | Unix seconds |

**run_params**
| column | type | notes |
|---|---|---|
| run_id | integer fk | |
| name | text | |
| value | text | secret values stored as `***` |

**run_steps**
| column | type | notes |
|---|---|---|
| run_id | integer fk | |
| idx | integer | |
| name | text | |
| status | text | |
| started_at / finished_at | timestamp | |

---

## 13. Module layout

As built after M11. Retention is still to come.

```
src/
  main.rs            module declarations
  cli.rs             `tide run`, `tide serve`, `tide dev`, recovery commands, exit codes
  config.rs          data folder, layout folders, listen/proxy settings, queue cap (env, tideci.toml)
  server.rs          `tide serve`: startup, shutdown signals, web server, dispatcher, scheduler
  dispatcher.rs      queue, concurrency limit, one run per job, cancel, shutdown
  scheduler.rs       cron, timezone, next due times, catch-up, skipped triggers
  lifecycle.rs       one run from fetch to final status (§7.4)
  supervisor.rs      follows the job process: stops, kills, step events, the log
  log.rs             run log: numbering, timestamps, masking, size cap
  logs.rs            live run log broadcast registry and numbered log reading
  mask.rs            secret masking
  notify.rs          Notifier trait, ntfy through curl, notification settings validation
  protocol.rs        messages between supervisor and job process, outcomes
  runner.rs          the job process: loads and runs the Lua steps
  globals.rs         cmd, log and notify inside a step
  process.rs         one command: spawn in its own group, stream output, kill
  loader.rs          job file loading, validation, sandbox (§4.6, §4.7)
  params.rs          param merge
  stop.rs            stop requests and the per-run Cancel signal
  poll.rs            channel polling shared by supervisor and job process
  git.rs             partial sparse clone, fetch of the job file (§5.2)
  ssh.rs             tideci's key, built-in known_hosts, GIT_SSH_COMMAND
  dev.rs             `tide dev` commands
  recovery.rs        `tide reset-password` and `tide set-base-url`
  export.rs          TOML export, age passphrase secrets, import preview and merge
  web.rs             web server: setup, login/logout, settings, folders/jobs/runs pages, CSRF, throttling
  db/
    mod.rs           pool, WAL, migrations, time helper
    migrations/      0001_init.sql (§12 tables), 0002_cancel.sql, 0003_job_commits.sql,
                     0004_schedule.sql
    jobs.rs          folders, jobs, env, overrides, params, job file versions
    runs.rs          queue, claims, run steps and params, cancel requests
    settings.rs      settings table (concurrency and server settings)
.sqlx/               committed query data, checked in CI
templates/            Askama templates, CSS, and small page scripts
```

Not yet built: log retention.

## 14. Build order

Each milestone ends with something you can run.

1. **Local runner.** `tide run job.lua` loads, validates, and runs a file in the current folder, printing logs to the terminal. Covers `loader`, `template`, `params` (file defaults only), `cmd`, `log`, `required`, and the sandbox.
2. **Solid execution.** Pipes with two reader threads, masking, `cmd` capture mode, process groups, the deadline, the cancel flag, the instruction hook, and `always` with the grace period.
3. **Database and jobs.** Migrations, folders, jobs, env, overrides. A dev-only way to create jobs.
4. **Git.** Key generation, known_hosts, partial clone, fetch on run, versions, pinning, fetch-fail fallback.
5. **Dispatcher.** Queue in the database, concurrency limit, run lifecycle, statuses, crash recovery, shutdown.
6. **Web basics.** Setup code, login, folder tree, job page, Run job page, run history.
7. **Live logs.** Broadcast registry and SSE.
8. **Scheduler.** Cron, timezone, next run preview, catch-up, queue cap.
9. **Notifications.** Notifier trait, ntfy, first-failure-of-streak alerts.
10. **Run details.** Steps view, job file viewer and diff, workspace browser.
11. **Export/import.**
12. **Packaging.** Docker image, example `FROM` image, nginx example config, retention cleanup.

---

## 15. Risks and things to watch

- **Jobs are trusted code.** v1 assumes every job file is yours. The Lua sandbox and scrubbed environment limit mistakes but are not a security boundary. `cmd` runs arbitrary processes as the tideci user, which can read the database and the SSH key. Both are mode 0600, but the same user owns them. There is no uid separation in v1.
- **The SSH key reads every repo on your account.** If the server is compromised, so is your code.
- **Docker socket mount = root on the host.** Only enable it knowingly.
- **Secrets are stored in plain text in SQLite.** Protect the data folder. Exports are encrypted; the live database is not.
- **Masking only catches exact matches** of known secret values. A secret that gets base64'd or split across lines will leak into logs.
- **The pipe reader threads must both run** or a process that prints a lot will hang. This is easy to break in §7.5.
- **Scope creep.** This can grow into a full CI system. Keep to the §1 non-goals until v1 works.

---

## 16. Later

- Webhooks: a GitHub push starts a run, with an HMAC signature check. The `trigger_type` and `trigger_detail` columns already support it.
- Polling for code commits.
- Deploy keys per repo.
- Typed params (numbers, booleans).
- Folder-level settings.
- More notifiers (Discord, email).
- Per-job containers.
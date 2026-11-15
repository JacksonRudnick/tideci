-- The tables of design §12. Timestamps are Unix seconds. `commit_sha` is `commit` in the design,
-- which is a SQL keyword.

CREATE TABLE users (
    id INTEGER PRIMARY KEY,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users (id),
    expires_at INTEGER NOT NULL
);

CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    is_secret INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE known_hosts (
    id INTEGER PRIMARY KEY,
    host TEXT NOT NULL,
    key_line TEXT NOT NULL,
    builtin INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE folders (
    id INTEGER PRIMARY KEY,
    parent_id INTEGER REFERENCES folders (id),
    name TEXT NOT NULL
);

-- A NULL parent is the top level. COALESCE makes the uniqueness hold there too.
CREATE UNIQUE INDEX folders_name_per_parent ON folders (COALESCE(parent_id, 0), name);

CREATE TABLE job_file_versions (
    id INTEGER PRIMARY KEY,
    job_id INTEGER NOT NULL REFERENCES jobs (id),
    commit_sha TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    content TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    UNIQUE (job_id, content_hash)
);

CREATE TABLE jobs (
    id INTEGER PRIMARY KEY,
    folder_id INTEGER REFERENCES folders (id),
    name TEXT NOT NULL,
    repo_url TEXT NOT NULL,
    branch TEXT NOT NULL,
    file_path TEXT NOT NULL DEFAULT 'tide.lua',
    schedule TEXT,
    timeout_secs INTEGER NOT NULL DEFAULT 1800,
    catch_up INTEGER NOT NULL DEFAULT 0,
    notify_on_failure INTEGER NOT NULL DEFAULT 1,
    queue_cap INTEGER,
    pinned_commit TEXT,
    current_version_id INTEGER REFERENCES job_file_versions (id),
    last_config_error TEXT,
    next_run_number INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX jobs_name_per_folder ON jobs (COALESCE(folder_id, 0), name);

CREATE TABLE job_params (
    job_id INTEGER NOT NULL REFERENCES jobs (id),
    name TEXT NOT NULL,
    default_value TEXT,
    PRIMARY KEY (job_id, name)
);

CREATE TABLE job_param_overrides (
    job_id INTEGER NOT NULL REFERENCES jobs (id),
    name TEXT NOT NULL,
    value TEXT NOT NULL,
    is_secret INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (job_id, name)
);

CREATE TABLE job_env (
    job_id INTEGER NOT NULL REFERENCES jobs (id),
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    is_secret INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (job_id, key)
);

CREATE TABLE runs (
    id INTEGER PRIMARY KEY,
    job_id INTEGER NOT NULL REFERENCES jobs (id),
    number INTEGER NOT NULL,
    status TEXT NOT NULL,
    trigger_type TEXT NOT NULL,
    trigger_detail TEXT,
    version_id INTEGER REFERENCES job_file_versions (id),
    fetch_warning TEXT,
    failed_step TEXT,
    error TEXT,
    queued_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    UNIQUE (job_id, number)
);

CREATE TABLE run_params (
    run_id INTEGER NOT NULL REFERENCES runs (id),
    name TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (run_id, name)
);

CREATE TABLE run_steps (
    run_id INTEGER NOT NULL REFERENCES runs (id),
    idx INTEGER NOT NULL,
    name TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    PRIMARY KEY (run_id, idx)
);

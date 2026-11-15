# tideci

A self-hosted automation and build runner. Jobs are written in Lua, kept in git repos, and run by a Rust daemon. The command is `tide`.

Early development. See `docs/design.md` for the design and `docs/roadmap.md` for the plan.

## Exit codes

`tide run` exits with a code for the run's final status:

| Code | Status |
|------|--------|
| 0 | `passed` |
| 1 | `failed` |
| 2 | `config_error` |
| 3 | `timed_out` |
| 4 | `cancelled` (Ctrl+C or SIGTERM, including a second one that kills the run) |

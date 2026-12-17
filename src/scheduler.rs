//! Scheduling runs (design §6): cron expressions in the global timezone, missed runs, catch-up.

use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use croner::Cron;
use sqlx::SqlitePool;

use crate::config;
use crate::db::Result as DbResult;
use crate::db::jobs;
use crate::db::runs;

/// The global timezone setting, `UTC` when not set.
pub async fn timezone(pool: &SqlitePool) -> std::result::Result<Tz, String> {
    let value = sqlx::query_scalar!("SELECT value FROM settings WHERE key = 'timezone'")
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| "UTC".into());
    value
        .parse()
        .map_err(|_| "Enter a valid IANA timezone, such as UTC.".to_string())
}

/// A wall-clock gap this much bigger than the monotonic gap means the clock jumped or the
/// machine was suspended.
const CLOCK_JUMP_TOLERANCE_MS: i64 = 2_000;

pub enum TickAction {
    Queued { path: String, number: i64 },
    Skipped { path: String, number: i64 },
    Missed { path: String },
}

/// One scheduler pass as of `now`. With `missed`, due times passed while not ticking (startup or
/// a clock jump) and follow the catch-up rule; otherwise every occurrence since the last tick
/// fires as a live trigger.
pub async fn tick(
    pool: &SqlitePool,
    data_dir: &Path,
    now: DateTime<Utc>,
    missed: bool,
) -> DbResult<Vec<TickAction>> {
    let tz = timezone(pool).await?;
    let now_secs = now.timestamp();
    let default_cap = config::queue_cap(data_dir, None)?;
    let mut actions = Vec::new();
    for (path, job) in jobs::ui_paths(pool).await? {
        let Some(schedule) = job
            .schedule
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let cap = match job.queue_cap {
            Some(cap) => config::queue_cap(data_dir, Some(cap))?,
            None => default_cap,
        };
        let Ok(next) = next_after(schedule, tz, now) else {
            continue;
        };
        match job.next_due_at {
            None => {
                // A schedule saved before the scheduler existed starts from now, with no catch-up.
                jobs::set_next_due_at(pool, job.id, Some(next.timestamp())).await?;
            }
            Some(due) if due <= now_secs => {
                if missed {
                    if job.catch_up {
                        let (number, queued) =
                            runs::enqueue_scheduled(pool, job.id, cap, Some(next.timestamp()))
                                .await?;
                        actions.push(if queued {
                            TickAction::Queued {
                                path: path.clone(),
                                number,
                            }
                        } else {
                            TickAction::Skipped {
                                path: path.clone(),
                                number,
                            }
                        });
                    } else {
                        actions.push(TickAction::Missed { path: path.clone() });
                        jobs::set_next_due_at(pool, job.id, Some(next.timestamp())).await?;
                    }
                } else {
                    let mut cursor = DateTime::from_timestamp(due, 0).unwrap_or(now);
                    while cursor <= now {
                        let Ok(next_cursor) = next_after(schedule, tz, cursor) else {
                            break;
                        };
                        let (number, queued) = runs::enqueue_scheduled(
                            pool,
                            job.id,
                            cap,
                            Some(next_cursor.timestamp()),
                        )
                        .await?;
                        actions.push(if queued {
                            TickAction::Queued {
                                path: path.clone(),
                                number,
                            }
                        } else {
                            TickAction::Skipped {
                                path: path.clone(),
                                number,
                            }
                        });
                        cursor = next_cursor;
                    }
                }
            }
            Some(_) => {}
        }
    }
    Ok(actions)
}

fn clock_jumped(wall_elapsed_ms: i64, mono_elapsed_ms: i64) -> bool {
    (wall_elapsed_ms - mono_elapsed_ms).abs() > CLOCK_JUMP_TOLERANCE_MS
}

fn parse(schedule: &str) -> Result<Cron, String> {
    let fields: Vec<&str> = schedule.split_whitespace().collect();
    if fields.len() != 5 {
        return Err("Use a 5-field cron expression, like `0 3 * * *`.".into());
    }
    let month_names = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    let day_names = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    for (index, field) in fields.iter().enumerate() {
        let names: &[&str] = match index {
            3 => &month_names,
            4 => &day_names,
            _ => &[],
        };
        standard_field(field, names)?;
    }
    Cron::from_str(schedule).map_err(|e| format!("Invalid cron expression: {e}"))
}

fn standard_field(field: &str, names: &[&str]) -> Result<(), String> {
    for part in field.split([',', '-', '/']) {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '*') {
            return Err(format!(
                "Invalid cron expression: `{field}` is not standard 5-field cron."
            ));
        }
        if part.chars().any(|c| c.is_ascii_alphabetic())
            && !names.iter().any(|name| name.eq_ignore_ascii_case(part))
        {
            return Err(format!(
                "Invalid cron expression: `{part}` is not standard cron syntax."
            ));
        }
    }
    Ok(())
}

pub fn next_after(schedule: &str, tz: Tz, after: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let cron = parse(schedule)?;
    next_with(&cron, tz, after)
}

fn next_with(cron: &Cron, tz: Tz, after: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let local = after.with_timezone(&tz);
    let next = cron
        .find_next_occurrence(&local, false)
        .map_err(|e| format!("Invalid cron expression: {e}"))?;
    Ok(next.with_timezone(&Utc))
}

pub fn next_n(
    schedule: &str,
    tz: Tz,
    after: DateTime<Utc>,
    n: usize,
) -> Result<Vec<DateTime<Utc>>, String> {
    let cron = parse(schedule)?;
    let mut times = Vec::with_capacity(n);
    let mut cursor = after;
    for _ in 0..n {
        let next = next_with(&cron, tz, cursor)?;
        times.push(next);
        cursor = next;
    }
    Ok(times)
}

pub fn validate(schedule: &str) -> Result<(), String> {
    let cron = parse(schedule)?;
    next_with(&cron, chrono_tz::UTC, Utc::now()).map(|_| ())
}

/// The next `count` runs formatted in `tz`, for the preview endpoint and pages.
pub fn format_preview(
    schedule: &str,
    tz: Tz,
    now: DateTime<Utc>,
    count: usize,
) -> Result<Vec<String>, String> {
    let schedule = schedule.trim();
    if schedule.is_empty() {
        return Ok(Vec::new());
    }
    Ok(next_n(schedule, tz, now, count)?
        .into_iter()
        .map(|at| format_time(at, tz))
        .collect())
}

pub fn format_time(at: DateTime<Utc>, tz: Tz) -> String {
    let local = at.with_timezone(&tz);
    format!("{} {}", local.format("%Y-%m-%d %H:%M"), local.format("%Z"))
}

/// Recomputes every scheduled job's next due time from `now`, after a timezone change.
pub async fn recompute_all(
    pool: &SqlitePool,
    now: DateTime<Utc>,
) -> std::result::Result<(), String> {
    let tz = timezone(pool).await?;
    let jobs = jobs::jobs(pool).await.map_err(|e| e.to_string())?;
    for job in jobs {
        let Some(schedule) = job
            .schedule
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let due = next_after(schedule, tz, now)
            .ok()
            .map(|next| next.timestamp());
        jobs::set_next_due_at(pool, job.id, due)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The daemon's scheduler task: an immediate startup tick, then one per second.
pub async fn run(
    pool: SqlitePool,
    data_dir: std::path::PathBuf,
    shutdown: impl std::future::Future<Output = ()>,
) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
    tokio::pin!(shutdown);
    let mut recover = true;
    let mut last: Option<(DateTime<Utc>, std::time::Instant)> = None;
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = ticker.tick() => {}
        }
        let now = Utc::now();
        let mono = std::time::Instant::now();
        if let Some((wall, instant)) = last {
            let wall_ms = (now - wall).num_milliseconds();
            let mono_ms =
                i64::try_from(mono.duration_since(instant).as_millis()).unwrap_or(i64::MAX);
            if clock_jumped(wall_ms, mono_ms) {
                recover = true;
            }
        }
        last = Some((now, mono));
        match tick(&pool, &data_dir, now, recover).await {
            Ok(_) => recover = false,
            Err(e) => eprintln!("scheduler: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn berlin() -> Tz {
        "Europe/Berlin".parse().unwrap()
    }

    #[test]
    fn clock_jumps_are_detected_against_monotonic_time() {
        assert!(!clock_jumped(1_000, 1_000));
        assert!(!clock_jumped(12_000, 12_000));
        assert!(clock_jumped(3_600_000, 1_000));
        assert!(clock_jumped(-60_000, 1_000));
    }

    #[test]
    fn next_five_run_times_are_strictly_after_the_given_instant() {
        let tz = chrono_tz::UTC;
        let got = next_n("*/15 * * * *", tz, utc("2026-01-01T00:00:00Z"), 5).unwrap();
        let want = vec![
            utc("2026-01-01T00:15:00Z"),
            utc("2026-01-01T00:30:00Z"),
            utc("2026-01-01T00:45:00Z"),
            utc("2026-01-01T01:00:00Z"),
            utc("2026-01-01T01:15:00Z"),
        ];
        assert_eq!(got, want);

        let got = next_after("*/15 * * * *", tz, utc("2026-01-01T00:00:30Z")).unwrap();
        assert_eq!(got, utc("2026-01-01T00:15:00Z"));
    }

    #[test]
    fn spring_gap_fires_once_at_the_first_valid_instant_after_the_gap() {
        // Berlin jumps from 02:00 CET (01:00 UTC) to 03:00 CEST (01:00 UTC) on 2026-03-29.
        let got = next_n("30 2 * * *", berlin(), utc("2026-03-29T00:00:00Z"), 2).unwrap();
        assert_eq!(
            got,
            vec![utc("2026-03-29T01:00:00Z"), utc("2026-03-30T00:30:00Z")]
        );
    }

    #[test]
    fn fall_overlap_fires_once_at_the_first_occurrence() {
        // Berlin repeats 02:00-02:59 on 2026-10-25: first CEST (UTC+2), then CET (UTC+1).
        let got = next_n("30 2 * * *", berlin(), utc("2026-10-24T12:00:00Z"), 2).unwrap();
        assert_eq!(
            got,
            vec![utc("2026-10-25T00:30:00Z"), utc("2026-10-26T01:30:00Z")]
        );
    }

    #[test]
    fn only_standard_five_field_expressions_are_accepted() {
        let now = utc("2026-01-01T00:00:00Z");
        assert!(next_after("0 30 2 * * *", chrono_tz::UTC, now).is_err());
        assert!(next_after("not a cron", chrono_tz::UTC, now).is_err());
        assert!(next_after("", chrono_tz::UTC, now).is_err());
        assert!(next_after("0 0 L * *", chrono_tz::UTC, now).is_err());
        assert!(next_after("0 0 ? * *", chrono_tz::UTC, now).is_err());
        assert!(next_after("0 0 * * 5#2", chrono_tz::UTC, now).is_err());
        assert!(next_after("0 0 15W * *", chrono_tz::UTC, now).is_err());
        assert!(next_after("0 0 * * *", chrono_tz::UTC, now).is_ok());
        assert!(next_after("0 0 1 JUL *", chrono_tz::UTC, now).is_ok());
        assert!(next_after("0 0 * * MON-FRI", chrono_tz::UTC, now).is_ok());
    }
}

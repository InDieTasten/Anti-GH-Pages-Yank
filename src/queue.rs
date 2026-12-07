//! Postgres-backed job queue. One dispatcher per job kind claims jobs with `FOR UPDATE SKIP LOCKED` and runs them
//! in-process. Pause, rate (token bucket) and concurrency come from `queue_controls` and are re-read on every
//! loop, so changes from the UI apply within a second, without a restart.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::Ctx;

pub const KINDS: [&str; 5] = [
    "discover",
    "fetch_cname",
    "resolve_dns",
    "check_pages",
    "check_repo",
];
const JOB_TIMEOUT: Duration = Duration::from_secs(300);
const IDLE_POLL: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub key: String,
    pub payload: Value,
    pub attempts: i32,
    pub max_attempts: i32,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Control {
    pub kind: String,
    pub paused: bool,
    pub rate_per_minute: i32,
    pub concurrency: i32,
    pub blocked_until: Option<DateTime<Utc>>,
    pub blocked_reason: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub updated_by: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum JobError {
    /// Upstream rate limit: the job is put back without using up an attempt and the whole kind waits.
    #[error("rate limited until {until}: {reason}")]
    RateLimited {
        until: DateTime<Utc>,
        reason: String,
    },
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

impl From<sqlx::Error> for JobError {
    fn from(e: sqlx::Error) -> Self {
        JobError::Failed(e.into())
    }
}

impl From<crate::github::GhError> for JobError {
    fn from(e: crate::github::GhError) -> Self {
        match e {
            crate::github::GhError::RateLimited { resource, until } => JobError::RateLimited {
                until,
                reason: format!("GitHub {resource} rate limit"),
            },
            other => JobError::Failed(other.into()),
        }
    }
}

/// Queue a job unless one with the same (kind, key) is already queued or running. Returns whether it was added.
pub async fn enqueue(db: &PgPool, kind: &str, key: &str, payload: Value) -> sqlx::Result<bool> {
    let r = sqlx::query(
        "INSERT INTO jobs (kind, key, payload) VALUES ($1, $2, $3)
         ON CONFLICT (kind, key) WHERE status IN ('queued', 'running') DO NOTHING",
    )
    .bind(kind)
    .bind(key)
    .bind(payload)
    .execute(db)
    .await?;
    Ok(r.rows_affected() > 0)
}

pub async fn load_control(db: &PgPool, kind: &str) -> sqlx::Result<Control> {
    sqlx::query_as("SELECT * FROM queue_controls WHERE kind = $1")
        .bind(kind)
        .fetch_one(db)
        .await
}

pub async fn claim(db: &PgPool, kind: &str, worker: &str) -> sqlx::Result<Option<Job>> {
    sqlx::query_as(
        "UPDATE jobs SET status = 'running', locked_at = now(), locked_by = $2, attempts = attempts + 1
         WHERE id = (
             SELECT id FROM jobs WHERE kind = $1 AND status = 'queued' AND run_after <= now()
             ORDER BY run_after, id FOR UPDATE SKIP LOCKED LIMIT 1)
         RETURNING id, kind, key, payload, attempts, max_attempts",
    )
    .bind(kind)
    .bind(worker)
    .fetch_optional(db)
    .await
}

async fn record_stat(db: &PgPool, kind: &str, ok: bool, ms: i64) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO job_stats_minute (kind, minute, done, failed, total_ms)
         VALUES ($1, date_trunc('minute', now()), $2, $3, $4)
         ON CONFLICT (kind, minute) DO UPDATE SET
             done = job_stats_minute.done + EXCLUDED.done,
             failed = job_stats_minute.failed + EXCLUDED.failed,
             total_ms = job_stats_minute.total_ms + EXCLUDED.total_ms",
    )
    .bind(kind)
    .bind(ok as i32)
    .bind((!ok) as i32)
    .bind(ms)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn complete(db: &PgPool, job: &Job, ms: i64) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE jobs SET status = 'done', finished_at = now(), duration_ms = $2, last_error = NULL,
                         locked_at = NULL, locked_by = NULL WHERE id = $1",
    )
    .bind(job.id)
    .bind(ms as i32)
    .execute(db)
    .await?;
    record_stat(db, &job.kind, true, ms).await
}

/// Exponential backoff: 30s, 1m, 2m, 4m ... capped at 1h.
pub fn backoff(attempts: i32) -> chrono::Duration {
    let secs = 30i64.saturating_mul(1i64 << (attempts.clamp(1, 12) - 1));
    chrono::Duration::seconds(secs.min(3600))
}

pub async fn fail(db: &PgPool, job: &Job, err: &str, ms: i64) -> sqlx::Result<()> {
    let err: String = err.chars().take(2000).collect();
    if job.attempts >= job.max_attempts {
        sqlx::query(
            "UPDATE jobs SET status = 'failed', finished_at = now(), duration_ms = $2, last_error = $3,
                             locked_at = NULL, locked_by = NULL WHERE id = $1",
        )
        .bind(job.id)
        .bind(ms as i32)
        .bind(&err)
        .execute(db)
        .await?;
    } else {
        sqlx::query(
            "UPDATE jobs SET status = 'queued', run_after = now() + $2, last_error = $3,
                             locked_at = NULL, locked_by = NULL WHERE id = $1",
        )
        .bind(job.id)
        .bind(backoff(job.attempts))
        .bind(&err)
        .execute(db)
        .await?;
    }
    record_stat(db, &job.kind, false, ms).await
}

/// Put a rate-limited job back (the attempt doesn't count) and block the whole kind until `until`.
pub async fn rate_limited(
    db: &PgPool,
    job: &Job,
    until: DateTime<Utc>,
    reason: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE jobs SET status = 'queued', run_after = $2, attempts = greatest(attempts - 1, 0), last_error = $3,
                         locked_at = NULL, locked_by = NULL WHERE id = $1",
    )
    .bind(job.id)
    .bind(until)
    .bind(reason)
    .execute(db)
    .await?;
    sqlx::query(
        "UPDATE queue_controls SET blocked_until = greatest(coalesce(blocked_until, $2), $2), blocked_reason = $3
         WHERE kind = $1",
    )
    .bind(&job.kind)
    .bind(until)
    .bind(reason)
    .execute(db)
    .await?;
    Ok(())
}

/// Single-instance assumption: anything still 'running' at startup belonged to a previous process.
pub async fn recover_running(db: &PgPool) -> sqlx::Result<()> {
    let r = sqlx::query(
        "UPDATE jobs SET status = 'queued', attempts = greatest(attempts - 1, 0), locked_at = NULL, locked_by = NULL
         WHERE status = 'running'",
    )
    .execute(db)
    .await?;
    if r.rows_affected() > 0 {
        tracing::info!(
            jobs = r.rows_affected(),
            "requeued jobs left running by a previous process"
        );
    }
    Ok(())
}

/// Requeue jobs stuck in 'running' far beyond the job timeout (e.g. a panicked task).
pub async fn recover_stale(db: &PgPool) -> sqlx::Result<u64> {
    Ok(sqlx::query(
        "UPDATE jobs SET status = 'queued', locked_at = NULL, locked_by = NULL, last_error = 'stale: requeued'
         WHERE status = 'running' AND locked_at < now() - interval '15 minutes'",
    )
    .execute(db)
    .await?
    .rows_affected())
}

/// Token bucket for one kind: `rate_per_minute` tokens per minute, bursting at most one second's worth.
pub struct Bucket {
    tokens: f64,
    last: Instant,
}

impl Default for Bucket {
    fn default() -> Self {
        Self::new()
    }
}

impl Bucket {
    pub fn new() -> Self {
        Self {
            tokens: 1.0,
            last: Instant::now(),
        }
    }

    /// Ok(()) if a token was taken, else how long until the next one.
    pub fn take(&mut self, rate_per_minute: i32, now: Instant) -> Result<(), Duration> {
        let per_sec = rate_per_minute.max(1) as f64 / 60.0;
        let cap = per_sec.max(1.0);
        self.tokens =
            (self.tokens + per_sec * now.duration_since(self.last).as_secs_f64()).min(cap);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - self.tokens) / per_sec))
        }
    }

    /// Give a token back (claimed nothing).
    pub fn refund(&mut self) {
        self.tokens += 1.0;
    }
}

/// Dispatcher loop for one job kind.
pub async fn run_kind(ctx: Arc<Ctx>, kind: &'static str) {
    let running = Arc::new(AtomicUsize::new(0));
    let mut bucket = Bucket::new();
    let worker = format!("{}/{kind}", ctx.worker_id);
    loop {
        let ctl = match load_control(&ctx.db, kind).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(kind, "loading queue control: {e}");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        if ctl.paused || ctl.blocked_until.is_some_and(|t| t > Utc::now()) {
            tokio::time::sleep(IDLE_POLL).await;
            continue;
        }
        if running.load(Ordering::SeqCst) >= ctl.concurrency.max(1) as usize {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        }
        if let Err(wait) = bucket.take(ctl.rate_per_minute, Instant::now()) {
            // wake at least every second to pick up control changes
            tokio::time::sleep(wait.min(IDLE_POLL)).await;
            continue;
        }
        let job = match claim(&ctx.db, kind, &worker).await {
            Ok(Some(job)) => job,
            Ok(None) => {
                bucket.refund();
                tokio::time::sleep(IDLE_POLL).await;
                continue;
            }
            Err(e) => {
                bucket.refund();
                tracing::warn!(kind, "claiming job: {e}");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        running.fetch_add(1, Ordering::SeqCst);
        let ctx = ctx.clone();
        let running = running.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let result = match tokio::time::timeout(JOB_TIMEOUT, crate::jobs::run(&ctx, &job)).await
            {
                Ok(r) => r,
                Err(_) => Err(JobError::Failed(anyhow::anyhow!(
                    "timed out after {JOB_TIMEOUT:?}"
                ))),
            };
            let ms = started.elapsed().as_millis() as i64;
            let db = &ctx.db;
            let outcome = match result {
                Ok(()) => complete(db, &job, ms).await,
                Err(JobError::RateLimited { until, reason }) => {
                    tracing::info!(kind = job.kind, %until, "{reason}");
                    rate_limited(db, &job, until, &reason).await
                }
                Err(JobError::Failed(e)) => {
                    tracing::debug!(kind = job.kind, job = job.id, "failed: {e:#}");
                    fail(db, &job, &format!("{e:#}"), ms).await
                }
            };
            if let Err(e) = outcome {
                tracing::error!(job = job.id, "recording job outcome: {e}");
            }
            running.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(1).num_seconds(), 30);
        assert_eq!(backoff(2).num_seconds(), 60);
        assert_eq!(backoff(4).num_seconds(), 240);
        assert_eq!(backoff(20).num_seconds(), 3600);
    }

    #[test]
    fn bucket_throttles_to_rate() {
        let t0 = Instant::now();
        let mut b = Bucket::new();
        // 60/min = 1/s: first token is free, the next one after a second
        assert!(b.take(60, t0).is_ok());
        let wait = b.take(60, t0).unwrap_err();
        assert!(wait > Duration::from_millis(900) && wait <= Duration::from_secs(1));
        assert!(b.take(60, t0 + Duration::from_secs(1)).is_ok());

        // 600/min = 10/s: allows a burst of ten, not more, even after idling a long time
        let mut b = Bucket::new();
        let later = t0 + Duration::from_secs(3600);
        let ok = (0..20).filter(|_| b.take(600, later).is_ok()).count();
        assert_eq!(ok, 10);
    }
}

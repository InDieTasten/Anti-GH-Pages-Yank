//! Periodic work: start discovery sweeps, re-check stale entities, recover stuck jobs, prune history.
//! Every enqueue is deduplicated by the (kind, key) index, so ticking often is cheap and safe.
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::PgPool;

use crate::Ctx;
use crate::jobs::enqueue_discover;
use crate::queue;

const TICK: Duration = Duration::from_secs(60);
const BATCH: i64 = 5000;

pub async fn run(ctx: Arc<Ctx>) {
    loop {
        if let Err(e) = tick(&ctx).await {
            tracing::warn!("scheduler: {e:#}");
        }
        tokio::time::sleep(TICK).await;
    }
}

async fn tick(ctx: &Ctx) -> anyhow::Result<()> {
    let db = &ctx.db;
    let cfg = &ctx.cfg;

    // discovery sweep: when the previous one finished and the interval is over
    let last = last_sweep(db).await?;
    let due =
        last.is_none_or(|t| Utc::now() - t > chrono::Duration::hours(cfg.discover_interval_hours));
    if due && ctx.gh.has_token() {
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE kind = 'discover' AND status IN ('queued', 'running')",
        )
        .fetch_one(db)
        .await?;
        if pending == 0 {
            start_sweep(ctx).await?;
        }
    }

    let n = enqueue_stale(
        db,
        "resolve_dns",
        "SELECT id FROM domains WHERE last_resolved_at IS NULL OR last_resolved_at < now() - make_interval(hours => $1)
         ORDER BY last_resolved_at NULLS FIRST LIMIT $2",
        cfg.dns_interval_hours,
        "domain",
        "domain_id",
    )
    .await?;
    let n = n + enqueue_stale(
        db,
        "check_pages",
        "SELECT id FROM domains WHERE points_to_pages
           AND (last_pages_check_at IS NULL OR last_pages_check_at < now() - make_interval(hours => $1))
         ORDER BY last_pages_check_at NULLS FIRST LIMIT $2",
        cfg.pages_interval_hours,
        "domain",
        "domain_id",
    )
    .await?;
    let n = n + enqueue_stale(
        db,
        "fetch_cname",
        "SELECT f.id FROM cname_files f JOIN repos r ON r.id = f.repo_id WHERE r.deleted_at IS NULL
           AND (f.fetched_at IS NULL OR f.fetched_at < now() - make_interval(hours => $1))
         ORDER BY f.fetched_at NULLS FIRST LIMIT $2",
        cfg.file_interval_hours,
        "file",
        "cname_file_id",
    )
    .await?;
    let n = n + enqueue_stale(
        db,
        "check_repo",
        // only repos whose verdict depends on it: a live finding, or a pending owner check
        "SELECT DISTINCT r.id FROM repos r JOIN cname_files f ON f.repo_id = r.id
         LEFT JOIN findings fi ON fi.cname_file_id = f.id AND fi.status = 'open'
         WHERE (fi.id IS NOT NULL OR f.author_logins IS NULL AND f.domain_id IN
                    (SELECT id FROM domains WHERE pages_target IS NOT NULL))
           AND (r.last_checked_at IS NULL OR r.last_checked_at < now() - make_interval(hours => $1))
         LIMIT $2",
        cfg.repo_interval_hours,
        "repo",
        "repo_id",
    )
    .await?;
    if n > 0 {
        tracing::info!(jobs = n, "scheduled re-checks");
    }

    let stale = queue::recover_stale(db).await?;
    if stale > 0 {
        tracing::warn!(jobs = stale, "requeued stale running jobs");
    }
    sqlx::query(
        "DELETE FROM jobs WHERE status IN ('done', 'failed') AND finished_at < now() - make_interval(days => $1)",
    )
    .bind(cfg.job_retention_days as i32)
    .execute(db)
    .await?;
    sqlx::query("DELETE FROM job_stats_minute WHERE minute < now() - make_interval(days => $1)")
        .bind(cfg.job_retention_days as i32)
        .execute(db)
        .await?;
    // let an expired rate-limit block disappear from the UI
    sqlx::query(
        "UPDATE queue_controls SET blocked_until = NULL, blocked_reason = NULL WHERE blocked_until < now()",
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn enqueue_stale(
    db: &PgPool,
    kind: &str,
    select: &'static str,
    hours: i64,
    key_prefix: &str,
    field: &str,
) -> sqlx::Result<u64> {
    let ids: Vec<i64> = sqlx::query_scalar(select)
        .bind(hours as i32)
        .bind(BATCH)
        .fetch_all(db)
        .await?;
    if ids.is_empty() {
        return Ok(0);
    }
    let r = sqlx::query(
        "INSERT INTO jobs (kind, key, payload)
         SELECT $1, $2 || ':' || id, jsonb_build_object($3::text, id) FROM unnest($4::bigint[]) AS id
         ON CONFLICT (kind, key) WHERE status IN ('queued', 'running') DO NOTHING",
    )
    .bind(kind)
    .bind(key_prefix)
    .bind(field)
    .bind(&ids)
    .execute(db)
    .await?;
    Ok(r.rows_affected())
}

pub async fn last_sweep(db: &PgPool) -> sqlx::Result<Option<DateTime<Utc>>> {
    let v: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM meta WHERE key = 'discover_sweep_started'")
            .fetch_optional(db)
            .await?;
    Ok(v.and_then(|v| v.as_str().and_then(|s| s.parse().ok())))
}

/// Queue page 1 of every discovery shard.
pub async fn start_sweep(ctx: &Ctx) -> anyhow::Result<usize> {
    let queries = ctx.cfg.discover_queries();
    let mut added = 0;
    for q in &queries {
        if enqueue_discover(&ctx.db, q, 1).await? {
            added += 1;
        }
    }
    sqlx::query(
        "INSERT INTO meta (key, value) VALUES ('discover_sweep_started', $1)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(json!(Utc::now().to_rfc3339()))
    .execute(&ctx.db)
    .await?;
    tracing::info!(
        shards = queries.len(),
        queued = added,
        "discovery sweep started"
    );
    Ok(added)
}

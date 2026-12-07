//! JSON API under /api, /healthz, and the embedded React UI (SPA fallback).
//! Authentication is the reverse proxy's job (forward auth); mutating calls record its Remote-User header.
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow};

use crate::Ctx;
use crate::queue::{self, Control, KINDS};
use crate::scheduler;

#[derive(RustEmbed)]
#[folder = "web/dist/"]
struct Web;

type St = State<Arc<Ctx>>;
type ApiResult = Result<Response, ApiError>;

pub struct ApiError(StatusCode, String);

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!("api: {e}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "database error".into())
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!("api: {e:#}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

fn not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "not found".into())
}

fn ok(v: Value) -> ApiResult {
    Ok(Json(v).into_response())
}

/// Who did it, as reported by the forward-auth proxy.
fn actor(h: &HeaderMap) -> String {
    h.get("remote-user")
        .or_else(|| h.get("remote-email"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("anonymous")
        .to_string()
}

pub fn router(ctx: Arc<Ctx>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/version", get(version))
        .route("/api/stats", get(stats))
        .route("/api/findings", get(list_findings))
        .route("/api/findings/{id}", axum::routing::patch(patch_finding))
        .route("/api/domains", get(list_domains))
        .route("/api/domains/{name}", get(domain_detail))
        .route("/api/domains/{name}/recheck", post(recheck_domain))
        .route("/api/queues", get(list_queues))
        .route("/api/queues/{kind}", axum::routing::patch(patch_queue))
        .route("/api/queues/{kind}/pause", post(pause_queue))
        .route("/api/queues/{kind}/resume", post(resume_queue))
        .route("/api/queues/{kind}/unblock", post(unblock_queue))
        .route("/api/queues/{kind}/retry-failed", post(retry_failed))
        .route("/api/queues/{kind}/purge", post(purge_queue))
        .route("/api/discover/trigger", post(trigger_discover))
        .route("/api/jobs", get(list_jobs))
        .route("/api/jobs/{id}/retry", post(retry_job))
        .route("/api/{*rest}", get(api_404))
        .fallback(spa)
        .with_state(ctx)
}

async fn healthz(State(ctx): St) -> Response {
    match sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&ctx.db)
        .await
    {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn version() -> Json<Value> {
    Json(json!({"name": "anti-yank", "version": env!("CARGO_PKG_VERSION")}))
}

async fn api_404() -> ApiError {
    not_found()
}

// ---------- stats ----------

async fn stats(State(ctx): St) -> ApiResult {
    let db = &ctx.db;
    let (files, files_live, repos, repos_deleted, domains): (i64, i64, i64, i64, i64) =
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM cname_files),
                (SELECT count(*) FROM cname_files WHERE removed_at IS NULL),
                (SELECT count(*) FROM repos),
                (SELECT count(*) FROM repos WHERE deleted_at IS NOT NULL),
                (SELECT count(*) FROM domains)",
        )
        .fetch_one(db)
        .await?;
    let by_state: Vec<(String, i64)> =
        sqlx::query_as("SELECT state, count(*) FROM domains GROUP BY state")
            .fetch_all(db)
            .await?;
    let by_finding: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT status, kind, count(*) FROM findings GROUP BY status, kind")
            .fetch_all(db)
            .await?;
    let mut findings = json!({"open": {}, "resolved": {}, "false_positive": {}});
    for (status, kind, n) in by_finding {
        findings[status.as_str()][kind.as_str()] = json!(n);
    }
    let daily: Vec<(DateTime<Utc>, i64, i64)> = sqlx::query_as(
        "SELECT d.day,
                (SELECT count(*) FROM findings WHERE first_seen >= d.day AND first_seen < d.day + interval '1 day'),
                (SELECT count(*) FROM findings WHERE resolved_at >= d.day AND resolved_at < d.day + interval '1 day')
         FROM generate_series(date_trunc('day', now()) - interval '29 days', date_trunc('day', now()), interval '1 day')
              AS d(day) ORDER BY d.day",
    )
    .fetch_all(db)
    .await?;
    ok(json!({
        "cname_files": files,
        "cname_files_live": files_live,
        "repos": repos,
        "repos_deleted": repos_deleted,
        "domains": domains,
        "domains_by_state": by_state.into_iter().collect::<std::collections::HashMap<_, _>>(),
        "findings": findings,
        "findings_daily": daily.into_iter().map(|(day, opened, resolved)| json!({
            "day": day, "opened": opened, "resolved": resolved
        })).collect::<Vec<_>>(),
        "github_rate_limits": ctx.gh.rate_limits(),
        "github_token": ctx.gh.has_token(),
        "last_discover_sweep": scheduler::last_sweep(db).await?,
    }))
}

// ---------- findings ----------

/// Paging fields are inlined in each query struct: `#[serde(flatten)]` breaks number parsing from query strings.
trait Page {
    fn raw(&self) -> (Option<i64>, Option<i64>);
    fn limit(&self) -> i64 {
        self.raw().0.unwrap_or(50).clamp(1, 500)
    }
    fn offset(&self) -> i64 {
        self.raw().1.unwrap_or(0).max(0)
    }
}

macro_rules! paged {
    ($t:ty) => {
        impl Page for $t {
            fn raw(&self) -> (Option<i64>, Option<i64>) {
                (self.limit, self.offset)
            }
        }
    };
}
paged!(FindingsQuery);
paged!(DomainsQuery);
paged!(JobsQuery);

#[derive(Deserialize)]
struct FindingsQuery {
    status: Option<String>,
    kind: Option<String>,
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Serialize, FromRow)]
struct FindingRow {
    id: i64,
    kind: String,
    status: String,
    details: Value,
    first_seen: DateTime<Utc>,
    last_seen: DateTime<Utc>,
    resolved_at: Option<DateTime<Utc>>,
    resolution_reason: Option<String>,
    note: Option<String>,
    updated_by: Option<String>,
    domain: String,
    domain_state: String,
    pages_target: Option<String>,
    repo: String,
    repo_is_fork: bool,
    path: String,
}

const FINDING_SELECT: &str = "SELECT fi.id, fi.kind, fi.status, fi.details, fi.first_seen, fi.last_seen, fi.resolved_at,
        fi.resolution_reason, fi.note, fi.updated_by, d.name AS domain, d.state AS domain_state, d.pages_target,
        r.full_name AS repo, r.is_fork AS repo_is_fork, f.path
    FROM findings fi JOIN domains d ON d.id = fi.domain_id JOIN cname_files f ON f.id = fi.cname_file_id
    JOIN repos r ON r.id = f.repo_id";

const FINDING_FILTER: &str = " WHERE ($1::text IS NULL OR fi.status = $1) AND ($2::text IS NULL OR fi.kind = $2)
      AND ($3::text IS NULL OR d.name ILIKE '%' || $3 || '%' OR r.full_name ILIKE '%' || $3 || '%')";

async fn list_findings(State(ctx): St, Query(q): Query<FindingsQuery>) -> ApiResult {
    let status = q.status.clone().filter(|s| !s.is_empty() && s != "all");
    let kind = q.kind.clone().filter(|s| !s.is_empty() && s != "all");
    let search = q.q.clone().filter(|s| !s.is_empty());
    let total: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM findings fi JOIN domains d ON d.id = fi.domain_id
         JOIN cname_files f ON f.id = fi.cname_file_id JOIN repos r ON r.id = f.repo_id {FINDING_FILTER}"
    )))
    .bind(&status)
    .bind(&kind)
    .bind(&search)
    .fetch_one(&ctx.db)
    .await?;
    let items: Vec<FindingRow> = sqlx::query_as(AssertSqlSafe(format!(
        "{FINDING_SELECT} {FINDING_FILTER} ORDER BY fi.last_seen DESC, fi.id DESC LIMIT $4 OFFSET $5"
    )))
    .bind(&status)
    .bind(&kind)
    .bind(&search)
    .bind(q.limit())
    .bind(q.offset())
    .fetch_all(&ctx.db)
    .await?;
    ok(json!({"total": total, "items": items}))
}

#[derive(Deserialize)]
struct FindingPatch {
    status: Option<String>,
    note: Option<String>,
}

async fn patch_finding(
    State(ctx): St,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(p): Json<FindingPatch>,
) -> ApiResult {
    if let Some(s) = &p.status
        && !matches!(s.as_str(), "open" | "false_positive")
    {
        return Err(bad("status must be open or false_positive"));
    }
    let who = actor(&headers);
    let r = sqlx::query(
        "UPDATE findings SET status = coalesce($2, status), note = coalesce($3, note), updated_by = $4
         WHERE id = $1 AND (status <> 'resolved' OR $2 IS NULL)",
    )
    .bind(id)
    .bind(&p.status)
    .bind(&p.note)
    .bind(&who)
    .execute(&ctx.db)
    .await;
    match r {
        Ok(r) if r.rows_affected() == 0 => Err(ApiError(
            StatusCode::CONFLICT,
            "finding not found, or resolved (only its note can change)".into(),
        )),
        Ok(_) => {
            tracing::info!(finding = id, by = who, status = ?p.status, "finding updated");
            ok(json!({"ok": true}))
        }
        // reopening a false positive while a new open one exists for the same file and kind
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Err(ApiError(
            StatusCode::CONFLICT,
            "an open finding of this kind already exists".into(),
        )),
        Err(e) => Err(e.into()),
    }
}

// ---------- domains ----------

#[derive(Deserialize)]
struct DomainsQuery {
    q: Option<String>,
    state: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Serialize, FromRow)]
struct DomainRow {
    id: i64,
    name: String,
    state: String,
    pages_target: Option<String>,
    points_to_pages: bool,
    pages_404: Option<bool>,
    first_seen: DateTime<Utc>,
    last_resolved_at: Option<DateTime<Utc>>,
    last_pages_check_at: Option<DateTime<Utc>>,
    files: i64,
    open_findings: i64,
}

const DOMAIN_SELECT: &str = "SELECT d.id, d.name, d.state, d.pages_target, d.points_to_pages, d.pages_404,
        d.first_seen, d.last_resolved_at, d.last_pages_check_at,
        (SELECT count(*) FROM cname_files f WHERE f.domain_id = d.id) AS files,
        (SELECT count(*) FROM findings fi WHERE fi.domain_id = d.id AND fi.status = 'open') AS open_findings
    FROM domains d";

async fn list_domains(State(ctx): St, Query(q): Query<DomainsQuery>) -> ApiResult {
    let state = q.state.clone().filter(|s| !s.is_empty() && s != "all");
    let search = q.q.clone().filter(|s| !s.is_empty());
    let filter = "WHERE ($1::text IS NULL OR d.state = $1) AND ($2::text IS NULL OR d.name ILIKE '%' || $2 || '%')";
    let total: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM domains d {filter}"
    )))
    .bind(&state)
    .bind(&search)
    .fetch_one(&ctx.db)
    .await?;
    let items: Vec<DomainRow> = sqlx::query_as(AssertSqlSafe(format!(
        "{DOMAIN_SELECT} {filter} ORDER BY d.name LIMIT $3 OFFSET $4"
    )))
    .bind(&state)
    .bind(&search)
    .bind(q.limit())
    .bind(q.offset())
    .fetch_all(&ctx.db)
    .await?;
    ok(json!({"total": total, "items": items}))
}

#[derive(Serialize, FromRow)]
struct ObservationRow {
    observed_at: DateTime<Utc>,
    last_seen: DateTime<Utc>,
    rcode: String,
    cname_chain: Vec<String>,
    final_rcode: Option<String>,
    addrs: Vec<String>,
    pages_target: Option<String>,
    points_to_pages: bool,
    error: Option<String>,
}

#[derive(Serialize, FromRow)]
struct PagesCheckRow {
    checked_at: DateTime<Utc>,
    last_seen: DateTime<Utc>,
    http_status: Option<i32>,
    pages_404: Option<bool>,
    server: Option<String>,
    error: Option<String>,
}

#[derive(Serialize, FromRow)]
struct FileRow {
    id: i64,
    path: String,
    repo: String,
    repo_owner: String,
    repo_is_fork: bool,
    repo_deleted_at: Option<DateTime<Utc>>,
    repo_checked_at: Option<DateTime<Utc>>,
    raw_content: Option<String>,
    content_error: Option<String>,
    author_logins: Option<Vec<String>>,
    first_seen: DateTime<Utc>,
    fetched_at: Option<DateTime<Utc>>,
    removed_at: Option<DateTime<Utc>>,
}

async fn domain_detail(State(ctx): St, Path(name): Path<String>) -> ApiResult {
    let db = &ctx.db;
    let Some(domain): Option<DomainRow> =
        sqlx::query_as(AssertSqlSafe(format!("{DOMAIN_SELECT} WHERE d.name = $1")))
            .bind(name.to_ascii_lowercase())
            .fetch_optional(db)
            .await?
    else {
        return Err(not_found());
    };
    let observations: Vec<ObservationRow> = sqlx::query_as(
        "SELECT observed_at, last_seen, rcode, cname_chain, final_rcode, addrs, pages_target, points_to_pages, error
         FROM dns_observations WHERE domain_id = $1 ORDER BY observed_at DESC, id DESC LIMIT 100",
    )
    .bind(domain.id)
    .fetch_all(db)
    .await?;
    let pages_checks: Vec<PagesCheckRow> = sqlx::query_as(
        "SELECT checked_at, last_seen, http_status, pages_404, server, error
         FROM pages_checks WHERE domain_id = $1 ORDER BY checked_at DESC, id DESC LIMIT 100",
    )
    .bind(domain.id)
    .fetch_all(db)
    .await?;
    let files: Vec<FileRow> = sqlx::query_as(
        "SELECT f.id, f.path, r.full_name AS repo, r.owner AS repo_owner, r.is_fork AS repo_is_fork,
                r.deleted_at AS repo_deleted_at, r.last_checked_at AS repo_checked_at, f.raw_content,
                f.content_error, f.author_logins, f.first_seen, f.fetched_at, f.removed_at
         FROM cname_files f JOIN repos r ON r.id = f.repo_id WHERE f.domain_id = $1 ORDER BY f.first_seen",
    )
    .bind(domain.id)
    .fetch_all(db)
    .await?;
    let findings: Vec<FindingRow> = sqlx::query_as(AssertSqlSafe(format!(
        "{FINDING_SELECT} WHERE fi.domain_id = $1 ORDER BY fi.first_seen DESC"
    )))
    .bind(domain.id)
    .fetch_all(db)
    .await?;
    ok(json!({
        "domain": domain,
        "observations": observations,
        "pages_checks": pages_checks,
        "files": files,
        "findings": findings,
    }))
}

async fn recheck_domain(State(ctx): St, Path(name): Path<String>) -> ApiResult {
    let Some((id, points)): Option<(i64, bool)> =
        sqlx::query_as("SELECT id, points_to_pages FROM domains WHERE name = $1")
            .bind(name.to_ascii_lowercase())
            .fetch_optional(&ctx.db)
            .await?
    else {
        return Err(not_found());
    };
    let key = format!("domain:{id}");
    let payload = json!({"domain_id": id});
    queue::enqueue(&ctx.db, "resolve_dns", &key, payload.clone()).await?;
    if points {
        queue::enqueue(&ctx.db, "check_pages", &key, payload).await?;
    }
    ok(json!({"ok": true}))
}

// ---------- queues ----------

#[derive(FromRow)]
struct QueueCounts {
    kind: String,
    queued: i64,
    due: i64,
    running: i64,
    failed: i64,
    done: i64,
    oldest_due: Option<DateTime<Utc>>,
}

fn check_kind(kind: &str) -> Result<(), ApiError> {
    if KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(not_found())
    }
}

async fn list_queues(State(ctx): St) -> ApiResult {
    let db = &ctx.db;
    let controls: Vec<Control> = sqlx::query_as("SELECT * FROM queue_controls")
        .fetch_all(db)
        .await?;
    let counts: Vec<QueueCounts> = sqlx::query_as(
        "SELECT kind,
                count(*) FILTER (WHERE status = 'queued') AS queued,
                count(*) FILTER (WHERE status = 'queued' AND run_after <= now()) AS due,
                count(*) FILTER (WHERE status = 'running') AS running,
                count(*) FILTER (WHERE status = 'failed') AS failed,
                count(*) FILTER (WHERE status = 'done') AS done,
                min(run_after) FILTER (WHERE status = 'queued' AND run_after <= now()) AS oldest_due
         FROM jobs GROUP BY kind",
    )
    .fetch_all(db)
    .await?;
    let series: Vec<(String, DateTime<Utc>, i32, i32, i64)> = sqlx::query_as(
        "SELECT kind, minute, done, failed, total_ms FROM job_stats_minute
         WHERE minute >= date_trunc('minute', now()) - interval '59 minutes' ORDER BY minute",
    )
    .fetch_all(db)
    .await?;
    let (shards, saturated, shard_files, shards_run): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE total_count > 1000), coalesce(sum(fetched), 0)::bigint,
                count(*) FILTER (WHERE last_run_at IS NOT NULL)
         FROM discover_shards",
    )
    .fetch_one(db)
    .await?;

    let queues: Vec<Value> = KINDS
        .iter()
        .map(|kind| {
            let ctl = controls.iter().find(|c| c.kind == *kind);
            let c = counts.iter().find(|c| c.kind == *kind);
            let pts: Vec<_> = series.iter().filter(|s| s.0 == *kind).collect();
            let done_1h: i64 = pts.iter().map(|p| p.2 as i64).sum();
            let failed_1h: i64 = pts.iter().map(|p| p.3 as i64).sum();
            let ms_1h: i64 = pts.iter().map(|p| p.4).sum();
            json!({
                "kind": kind,
                "control": ctl,
                "queued": c.map_or(0, |c| c.queued),
                "due": c.map_or(0, |c| c.due),
                "running": c.map_or(0, |c| c.running),
                "failed": c.map_or(0, |c| c.failed),
                "done": c.map_or(0, |c| c.done),
                "oldest_due": c.and_then(|c| c.oldest_due),
                "done_1h": done_1h,
                "failed_1h": failed_1h,
                "avg_ms_1h": if done_1h + failed_1h > 0 { ms_1h / (done_1h + failed_1h) } else { 0 },
                "series": pts.iter().map(|p| json!({"minute": p.1, "done": p.2, "failed": p.3})).collect::<Vec<_>>(),
            })
        })
        .collect();
    ok(json!({
        "queues": queues,
        "discover": {
            "shards_total": ctx.cfg.discover_queries().len(),
            "shards_seen": shards,
            "shards_run": shards_run,
            "shards_saturated": saturated,
            "files_seen_last_sweep": shard_files,
            "last_sweep_started": scheduler::last_sweep(db).await?,
            "interval_hours": ctx.cfg.discover_interval_hours,
        },
        "github_rate_limits": ctx.gh.rate_limits(),
        "github_token": ctx.gh.has_token(),
        "workers_enabled": !ctx.cfg.no_workers,
    }))
}

#[derive(Deserialize)]
struct QueuePatch {
    rate_per_minute: Option<i32>,
    concurrency: Option<i32>,
}

async fn patch_queue(
    State(ctx): St,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Json(p): Json<QueuePatch>,
) -> ApiResult {
    check_kind(&kind)?;
    if p.rate_per_minute
        .is_some_and(|r| !(1..=100_000).contains(&r))
    {
        return Err(bad("rate_per_minute must be between 1 and 100000"));
    }
    if p.concurrency.is_some_and(|c| !(1..=256).contains(&c)) {
        return Err(bad("concurrency must be between 1 and 256"));
    }
    let who = actor(&headers);
    sqlx::query(
        "UPDATE queue_controls SET rate_per_minute = coalesce($2, rate_per_minute),
             concurrency = coalesce($3, concurrency), updated_at = now(), updated_by = $4 WHERE kind = $1",
    )
    .bind(&kind)
    .bind(p.rate_per_minute)
    .bind(p.concurrency)
    .bind(&who)
    .execute(&ctx.db)
    .await?;
    tracing::info!(kind, by = who, rate = ?p.rate_per_minute, concurrency = ?p.concurrency, "queue throttled");
    ok(json!({"ok": true}))
}

async fn set_paused(ctx: &Ctx, headers: &HeaderMap, kind: &str, paused: bool) -> ApiResult {
    check_kind(kind)?;
    let who = actor(headers);
    sqlx::query("UPDATE queue_controls SET paused = $2, updated_at = now(), updated_by = $3 WHERE kind = $1")
        .bind(kind)
        .bind(paused)
        .bind(&who)
        .execute(&ctx.db)
        .await?;
    tracing::info!(kind, by = who, paused, "queue paused/resumed");
    ok(json!({"ok": true, "paused": paused}))
}

async fn pause_queue(State(ctx): St, headers: HeaderMap, Path(kind): Path<String>) -> ApiResult {
    set_paused(&ctx, &headers, &kind, true).await
}

async fn resume_queue(State(ctx): St, headers: HeaderMap, Path(kind): Path<String>) -> ApiResult {
    set_paused(&ctx, &headers, &kind, false).await
}

async fn unblock_queue(State(ctx): St, Path(kind): Path<String>) -> ApiResult {
    check_kind(&kind)?;
    sqlx::query(
        "UPDATE queue_controls SET blocked_until = NULL, blocked_reason = NULL WHERE kind = $1",
    )
    .bind(&kind)
    .execute(&ctx.db)
    .await?;
    ok(json!({"ok": true}))
}

async fn retry_failed(State(ctx): St, Path(kind): Path<String>) -> ApiResult {
    check_kind(&kind)?;
    // a failed job whose key has meanwhile been queued again stays failed (the live one covers it)
    let r = sqlx::query(
        "UPDATE jobs j SET status = 'queued', attempts = 0, run_after = now(), finished_at = NULL
         WHERE j.kind = $1 AND j.status = 'failed'
           AND NOT EXISTS (SELECT 1 FROM jobs o WHERE o.kind = j.kind AND o.key = j.key
                           AND o.status IN ('queued', 'running'))
           AND j.id = (SELECT max(id) FROM jobs m WHERE m.kind = j.kind AND m.key = j.key AND m.status = 'failed')",
    )
    .bind(&kind)
    .execute(&ctx.db)
    .await?;
    ok(json!({"requeued": r.rows_affected()}))
}

async fn purge_queue(State(ctx): St, headers: HeaderMap, Path(kind): Path<String>) -> ApiResult {
    check_kind(&kind)?;
    let r = sqlx::query("DELETE FROM jobs WHERE kind = $1 AND status = 'queued'")
        .bind(&kind)
        .execute(&ctx.db)
        .await?;
    tracing::info!(
        kind,
        by = actor(&headers),
        jobs = r.rows_affected(),
        "queue purged"
    );
    ok(json!({"purged": r.rows_affected()}))
}

async fn trigger_discover(State(ctx): St, headers: HeaderMap) -> ApiResult {
    if !ctx.gh.has_token() {
        return Err(bad("GITHUB_TOKEN is not configured"));
    }
    let queued = scheduler::start_sweep(&ctx).await?;
    tracing::info!(by = actor(&headers), queued, "discovery sweep triggered");
    ok(json!({"queued": queued}))
}

// ---------- jobs ----------

#[derive(Deserialize)]
struct JobsQuery {
    kind: Option<String>,
    status: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Serialize, FromRow)]
struct JobRow {
    id: i64,
    kind: String,
    key: String,
    payload: Value,
    status: String,
    attempts: i32,
    max_attempts: i32,
    run_after: DateTime<Utc>,
    locked_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    duration_ms: Option<i32>,
    created_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

async fn list_jobs(State(ctx): St, Query(q): Query<JobsQuery>) -> ApiResult {
    let kind = q.kind.clone().filter(|s| !s.is_empty() && s != "all");
    let status = q.status.clone().filter(|s| !s.is_empty() && s != "all");
    let items: Vec<JobRow> = sqlx::query_as(
        "SELECT id, kind, key, payload, status, attempts, max_attempts, run_after, locked_at, last_error,
                duration_ms, created_at, finished_at
         FROM jobs WHERE ($1::text IS NULL OR kind = $1) AND ($2::text IS NULL OR status = $2)
         ORDER BY coalesce(finished_at, locked_at, run_after) DESC, id DESC LIMIT $3 OFFSET $4",
    )
    .bind(&kind)
    .bind(&status)
    .bind(q.limit())
    .bind(q.offset())
    .fetch_all(&ctx.db)
    .await?;
    ok(json!({"items": items}))
}

async fn retry_job(State(ctx): St, Path(id): Path<i64>) -> ApiResult {
    let r = sqlx::query(
        "UPDATE jobs SET status = 'queued', attempts = 0, run_after = now(), finished_at = NULL
         WHERE id = $1 AND status = 'failed'",
    )
    .bind(id)
    .execute(&ctx.db)
    .await;
    match r {
        Ok(r) if r.rows_affected() == 0 => Err(ApiError(
            StatusCode::CONFLICT,
            "job not found or not failed".into(),
        )),
        Ok(_) => ok(json!({"ok": true})),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Err(ApiError(
            StatusCode::CONFLICT,
            "the same work is already queued".into(),
        )),
        Err(e) => Err(e.into()),
    }
}

// ---------- UI ----------

async fn spa(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if let Some(f) = (!path.is_empty()).then(|| Web::get(path)).flatten() {
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        return (
            [
                (header::CONTENT_TYPE, f.metadata.mimetype().to_string()),
                (header::CACHE_CONTROL, cache.into()),
            ],
            f.data,
        )
            .into_response();
    }
    match Web::get("index.html") {
        Some(f) => (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            f.data,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "UI not built (web/dist missing)").into_response(),
    }
}

//! Job handlers. The pipeline:
//! discover (code search page) -> fetch_cname (file content) -> resolve_dns -> check_pages / check_repo,
//! with findings reconciled after every step that changes a fact.
use anyhow::{Context as _, anyhow};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::Ctx;
use crate::classify::{self, PAGES_UNCLAIMED_MARKER};
use crate::findings;
use crate::queue::{self, Job, JobError};

/// GitHub code search never returns more than 1000 results per query.
const SEARCH_CAP: i64 = 1000;
const PER_PAGE: i64 = 100;
const MAX_BODY: usize = 64 * 1024;

pub async fn run(ctx: &Ctx, job: &Job) -> Result<(), JobError> {
    match job.kind.as_str() {
        "discover" => discover(ctx, arg(&job.payload)?).await,
        "fetch_cname" => fetch_cname(ctx, arg(&job.payload)?).await,
        "resolve_dns" => resolve_dns(ctx, arg(&job.payload)?).await,
        "check_pages" => check_pages(ctx, arg(&job.payload)?).await,
        "check_repo" => check_repo(ctx, arg(&job.payload)?).await,
        other => Err(anyhow!("unknown job kind {other}").into()),
    }
}

fn arg<T: for<'de> Deserialize<'de>>(payload: &Value) -> Result<T, JobError> {
    Ok(serde_json::from_value(payload.clone()).context("bad job payload")?)
}

#[derive(Deserialize)]
struct DiscoverArgs {
    query: String,
    page: u32,
}

pub async fn enqueue_discover(db: &sqlx::PgPool, query: &str, page: u32) -> sqlx::Result<bool> {
    queue::enqueue(
        db,
        "discover",
        &format!("{query}#{page}"),
        json!({"query": query, "page": page}),
    )
    .await
}

async fn discover(ctx: &Ctx, a: DiscoverArgs) -> Result<(), JobError> {
    let result = ctx.gh.search_code(&a.query, a.page).await?;
    let db = &ctx.db;
    let mut seen = 0;
    for item in result.items.iter().filter(|i| i.name == "CNAME") {
        seen += 1;
        let repo_id: i64 = sqlx::query_scalar(
            "INSERT INTO repos (owner, name, full_name, is_fork) VALUES ($1, $2, $3, $4)
             ON CONFLICT (full_name) DO UPDATE SET last_seen = now(), is_fork = EXCLUDED.is_fork
             RETURNING id",
        )
        .bind(&item.repository.owner.login)
        .bind(&item.repository.name)
        .bind(&item.repository.full_name)
        .bind(item.repository.fork)
        .fetch_one(db)
        .await?;
        let (file_id, fetched): (i64, bool) = sqlx::query_as(
            "INSERT INTO cname_files (repo_id, path) VALUES ($1, $2)
             ON CONFLICT (repo_id, path) DO UPDATE SET last_seen = now()
             RETURNING id, fetched_at IS NOT NULL",
        )
        .bind(repo_id)
        .bind(&item.path)
        .fetch_one(db)
        .await?;
        if !fetched {
            queue::enqueue(
                db,
                "fetch_cname",
                &format!("file:{file_id}"),
                json!({"cname_file_id": file_id}),
            )
            .await?;
        }
    }
    let reachable = result.total_count.min(SEARCH_CAP);
    sqlx::query(
        "INSERT INTO discover_shards (query, total_count, fetched, last_run_at) VALUES ($1, $2, $3, now())
         ON CONFLICT (query) DO UPDATE SET total_count = EXCLUDED.total_count, last_run_at = now(),
             fetched = CASE WHEN $4 = 1 THEN EXCLUDED.fetched ELSE discover_shards.fetched + EXCLUDED.fetched END",
    )
    .bind(&a.query)
    .bind(result.total_count as i32)
    .bind(seen)
    .bind(a.page as i32)
    .execute(db)
    .await?;
    if !result.items.is_empty() && (a.page as i64) * PER_PAGE < reachable {
        enqueue_discover(db, &a.query, a.page + 1).await?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct FileArgs {
    cname_file_id: i64,
}

async fn fetch_cname(ctx: &Ctx, a: FileArgs) -> Result<(), JobError> {
    let db = &ctx.db;
    let Some((full_name, path, repo_id)): Option<(String, String, i64)> = sqlx::query_as(
        "SELECT r.full_name, f.path, r.id FROM cname_files f JOIN repos r ON r.id = f.repo_id WHERE f.id = $1",
    )
    .bind(a.cname_file_id)
    .fetch_optional(db)
    .await?
    else {
        return Ok(());
    };

    match ctx.gh.raw_file(&full_name, &path).await? {
        None => {
            sqlx::query(
                "UPDATE cname_files SET removed_at = coalesce(removed_at, now()), fetched_at = now() WHERE id = $1",
            )
            .bind(a.cname_file_id)
            .execute(db)
            .await?;
            // was the whole repo deleted? (also marks it for the findings' resolution reason)
            queue::enqueue(
                db,
                "check_repo",
                &format!("repo:{repo_id}"),
                json!({"repo_id": repo_id}),
            )
            .await?;
        }
        Some(content) => match classify::normalize_cname(&content) {
            Ok(host) => {
                let (domain_id, resolved): (i64, bool) = sqlx::query_as(
                    "INSERT INTO domains (name) VALUES ($1)
                     ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name
                     RETURNING id, last_resolved_at IS NOT NULL",
                )
                .bind(&host)
                .fetch_one(db)
                .await?;
                sqlx::query(
                    "UPDATE cname_files SET raw_content = $2, domain_id = $3, content_error = NULL,
                                            removed_at = NULL, fetched_at = now() WHERE id = $1",
                )
                .bind(a.cname_file_id)
                .bind(&content)
                .bind(domain_id)
                .execute(db)
                .await?;
                if !resolved {
                    queue::enqueue(
                        db,
                        "resolve_dns",
                        &format!("domain:{domain_id}"),
                        json!({"domain_id": domain_id}),
                    )
                    .await?;
                }
            }
            Err(err) => {
                sqlx::query(
                    "UPDATE cname_files SET raw_content = $2, domain_id = NULL, content_error = $3,
                                            removed_at = NULL, fetched_at = now() WHERE id = $1",
                )
                .bind(a.cname_file_id)
                .bind(&content)
                .bind(&err)
                .execute(db)
                .await?;
            }
        },
    }
    findings::reconcile_file(db, a.cname_file_id).await?;
    Ok(())
}

#[derive(Deserialize)]
struct DomainArgs {
    domain_id: i64,
}

async fn resolve_dns(ctx: &Ctx, a: DomainArgs) -> Result<(), JobError> {
    let db = &ctx.db;
    let Some(name): Option<String> = sqlx::query_scalar("SELECT name FROM domains WHERE id = $1")
        .bind(a.domain_id)
        .fetch_optional(db)
        .await?
    else {
        return Ok(());
    };
    let (dns, error) = ctx.dns.resolve(&name).await;
    let addrs: Vec<String> = dns.addrs.iter().map(|a| a.to_string()).collect();
    let pages_target = dns.pages_target();
    let points = dns.points_to_pages();

    // history: bump the latest row if nothing changed, else append
    let bumped = sqlx::query(
        "UPDATE dns_observations SET last_seen = now()
         WHERE id = (SELECT id FROM dns_observations WHERE domain_id = $1 ORDER BY observed_at DESC, id DESC LIMIT 1)
           AND rcode = $2 AND cname_chain = $3 AND final_rcode IS NOT DISTINCT FROM $4 AND addrs = $5",
    )
    .bind(a.domain_id)
    .bind(dns.rcode.as_str())
    .bind(&dns.cname_chain)
    .bind(dns.final_rcode.map(|r| r.as_str()))
    .bind(&addrs)
    .execute(db)
    .await?
    .rows_affected();
    if bumped == 0 {
        sqlx::query(
            "INSERT INTO dns_observations
                 (domain_id, rcode, cname_chain, final_rcode, addrs, pages_target, points_to_pages, error)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(a.domain_id)
        .bind(dns.rcode.as_str())
        .bind(&dns.cname_chain)
        .bind(dns.final_rcode.map(|r| r.as_str()))
        .bind(&addrs)
        .bind(&pages_target)
        .bind(points)
        .bind(&error)
        .execute(db)
        .await?;
    }
    // a transient failure keeps the previous state; it only records that we tried
    if dns.rcode.is_definite() {
        let pages_needs_check: bool = sqlx::query_scalar(
            "UPDATE domains SET state = $2, pages_target = $3, points_to_pages = $4, last_resolved_at = now()
             WHERE id = $1 RETURNING $4 AND last_pages_check_at IS NULL",
        )
        .bind(a.domain_id)
        .bind(dns.state())
        .bind(&pages_target)
        .bind(points)
        .fetch_one(db)
        .await?;
        if pages_needs_check {
            queue::enqueue(
                db,
                "check_pages",
                &format!("domain:{}", a.domain_id),
                json!({"domain_id": a.domain_id}),
            )
            .await?;
        }
    } else {
        sqlx::query(
            "UPDATE domains SET last_resolved_at = now(),
                 state = CASE WHEN state = 'unresolved' THEN 'error' ELSE state END WHERE id = $1",
        )
        .bind(a.domain_id)
        .execute(db)
        .await?;
    }
    findings::reconcile_domain(db, a.domain_id).await?;
    Ok(())
}

async fn check_pages(ctx: &Ctx, a: DomainArgs) -> Result<(), JobError> {
    let db = &ctx.db;
    let Some(name): Option<String> = sqlx::query_scalar("SELECT name FROM domains WHERE id = $1")
        .bind(a.domain_id)
        .fetch_optional(db)
        .await?
    else {
        return Ok(());
    };
    let (status, pages_404, server, error) =
        match ctx.http.get(format!("http://{name}/")).send().await {
            Ok(resp) => {
                let status = resp.status().as_u16() as i32;
                let server = resp
                    .headers()
                    .get("server")
                    .and_then(|v| v.to_str().ok())
                    .map(String::from);
                let body = read_capped(resp).await.unwrap_or_default();
                let unclaimed = status == 404 && body.contains(PAGES_UNCLAIMED_MARKER);
                (Some(status), Some(unclaimed), server, None)
            }
            Err(e) => (None, None, None, Some(format!("{e:#}"))),
        };
    let bumped = sqlx::query(
        "UPDATE pages_checks SET last_seen = now()
         WHERE id = (SELECT id FROM pages_checks WHERE domain_id = $1 ORDER BY checked_at DESC, id DESC LIMIT 1)
           AND http_status IS NOT DISTINCT FROM $2 AND pages_404 IS NOT DISTINCT FROM $3
           AND server IS NOT DISTINCT FROM $4 AND error IS NOT DISTINCT FROM $5",
    )
    .bind(a.domain_id)
    .bind(status)
    .bind(pages_404)
    .bind(&server)
    .bind(&error)
    .execute(db)
    .await?
    .rows_affected();
    if bumped == 0 {
        sqlx::query(
            "INSERT INTO pages_checks (domain_id, http_status, pages_404, server, error) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(a.domain_id)
        .bind(status)
        .bind(pages_404)
        .bind(&server)
        .bind(&error)
        .execute(db)
        .await?;
    }
    // a failed request keeps the last known answer
    sqlx::query(
        "UPDATE domains SET last_pages_check_at = now(), pages_404 = coalesce($2, pages_404) WHERE id = $1",
    )
    .bind(a.domain_id)
    .bind(pages_404)
    .execute(db)
    .await?;
    findings::reconcile_domain(db, a.domain_id).await?;
    Ok(())
}

async fn read_capped(mut resp: reqwest::Response) -> reqwest::Result<String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        buf.extend_from_slice(&chunk);
        if buf.len() >= MAX_BODY {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[derive(Deserialize)]
struct RepoArgs {
    repo_id: i64,
}

async fn check_repo(ctx: &Ctx, a: RepoArgs) -> Result<(), JobError> {
    let db = &ctx.db;
    let Some(full_name): Option<String> =
        sqlx::query_scalar("SELECT full_name FROM repos WHERE id = $1")
            .bind(a.repo_id)
            .fetch_optional(db)
            .await?
    else {
        return Ok(());
    };
    match ctx.gh.repo(&full_name).await? {
        None => {
            sqlx::query(
                "UPDATE repos SET deleted_at = coalesce(deleted_at, now()), last_checked_at = now() WHERE id = $1",
            )
            .bind(a.repo_id)
            .execute(db)
            .await?;
        }
        Some(info) => {
            let files: Vec<(i64, String)> = sqlx::query_as(
                "SELECT id, path FROM cname_files WHERE repo_id = $1 AND removed_at IS NULL",
            )
            .bind(a.repo_id)
            .fetch_all(db)
            .await?;
            for (file_id, path) in files {
                let logins = ctx.gh.file_commit_logins(&full_name, &path).await?;
                sqlx::query("UPDATE cname_files SET author_logins = $2 WHERE id = $1")
                    .bind(file_id)
                    .bind(&logins)
                    .execute(db)
                    .await?;
            }
            sqlx::query(
                "UPDATE repos SET is_fork = $2, owner = $3, name = $4, deleted_at = NULL, last_checked_at = now()
                 WHERE id = $1",
            )
            .bind(a.repo_id)
            .bind(info.fork)
            .bind(&info.owner.login)
            .bind(&info.name)
            .execute(db)
            .await?;
        }
    }
    findings::reconcile_repo(db, a.repo_id).await?;
    Ok(())
}

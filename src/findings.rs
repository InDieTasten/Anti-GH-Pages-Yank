//! Reconciling findings: load the facts about a CNAME file, classify, then open, refresh or resolve its findings.
//! Resolution is automatic (DNS moved away, file removed, repo deleted), so a finding's lifecycle needs no humans,
//! apart from marking false positives.
use std::net::IpAddr;

use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::{FromRow, PgPool};

use crate::classify::{self, Facts, Rcode};
use crate::queue;

#[derive(FromRow)]
struct FileFacts {
    file_id: i64,
    domain_id: Option<i64>,
    file_removed: bool,
    author_logins: Option<Vec<String>>,
    repo_id: i64,
    owner: String,
    is_fork: bool,
    repo_deleted: bool,
    pages_404: Option<bool>,
    pages_checked: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct Obs {
    rcode: String,
    cname_chain: Vec<String>,
    final_rcode: Option<String>,
    addrs: Vec<String>,
}

pub async fn latest_dns(db: &PgPool, domain_id: i64) -> sqlx::Result<Option<classify::Dns>> {
    let obs: Option<Obs> = sqlx::query_as(
        "SELECT rcode, cname_chain, final_rcode, addrs FROM dns_observations
         WHERE domain_id = $1 ORDER BY observed_at DESC, id DESC LIMIT 1",
    )
    .bind(domain_id)
    .fetch_optional(db)
    .await?;
    Ok(obs.map(|o| classify::Dns {
        rcode: Rcode::parse(&o.rcode),
        cname_chain: o.cname_chain,
        final_rcode: o.final_rcode.as_deref().map(Rcode::parse),
        addrs: o
            .addrs
            .iter()
            .filter_map(|a| a.parse::<IpAddr>().ok())
            .collect(),
    }))
}

/// Re-derive the findings of one CNAME file. Queues repo or Pages checks the verdict still needs.
pub async fn reconcile_file(db: &PgPool, file_id: i64) -> anyhow::Result<()> {
    let Some(f): Option<FileFacts> = sqlx::query_as(
        "SELECT f.id AS file_id, f.domain_id, f.removed_at IS NOT NULL AS file_removed, f.author_logins,
                r.id AS repo_id, r.owner, r.is_fork, r.deleted_at IS NOT NULL AS repo_deleted,
                d.pages_404, d.last_pages_check_at AS pages_checked
         FROM cname_files f JOIN repos r ON r.id = f.repo_id LEFT JOIN domains d ON d.id = f.domain_id
         WHERE f.id = $1",
    )
    .bind(file_id)
    .fetch_optional(db)
    .await?
    else {
        return Ok(());
    };

    let dns = match f.domain_id {
        Some(d) => latest_dns(db, d).await?,
        None => None,
    };
    let verdict = classify::classify(&Facts {
        repo_owner: f.owner.clone(),
        repo_is_fork: f.is_fork,
        repo_deleted: f.repo_deleted,
        file_removed: f.file_removed,
        has_domain: f.domain_id.is_some(),
        author_logins: f.author_logins.clone(),
        dns,
        pages_404: f.pages_404,
    });

    let mut tx = db.begin().await?;
    // the file now names a different domain: its old findings are history
    sqlx::query(
        "UPDATE findings SET status = 'resolved', resolved_at = now(),
                             resolution_reason = 'CNAME file now names another domain'
         WHERE cname_file_id = $1 AND status = 'open' AND $2::bigint IS NOT NULL AND domain_id <> $2",
    )
    .bind(f.file_id)
    .bind(f.domain_id)
    .execute(&mut *tx)
    .await?;

    let mut keep: Vec<&str> = verdict.undecided.iter().map(|k| k.as_str()).collect();
    if let Some(domain_id) = f.domain_id {
        for (kind, details) in &verdict.open {
            keep.push(kind.as_str());
            sqlx::query(
                "INSERT INTO findings (kind, cname_file_id, domain_id, details) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (kind, cname_file_id) WHERE status IN ('open', 'false_positive')
                 DO UPDATE SET last_seen = now(), details = EXCLUDED.details, domain_id = EXCLUDED.domain_id",
            )
            .bind(kind.as_str())
            .bind(f.file_id)
            .bind(domain_id)
            .bind(details)
            .execute(&mut *tx)
            .await?;
        }
    }
    sqlx::query(
        "UPDATE findings SET status = 'resolved', resolved_at = now(), resolution_reason = $3
         WHERE cname_file_id = $1 AND status = 'open' AND NOT (kind = ANY($2))",
    )
    .bind(f.file_id)
    .bind(&keep)
    .bind(verdict.reason)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // follow-up checks. needs_repo_check means the committer logins are unknown, which check_repo always fills
    // (no loop); a Pages check only if none ever ran, since a failing one would otherwise requeue itself forever
    // (periodic re-checks are the scheduler's job)
    if verdict.needs_repo_check {
        queue::enqueue(
            db,
            "check_repo",
            &format!("repo:{}", f.repo_id),
            json!({"repo_id": f.repo_id}),
        )
        .await?;
    }
    if verdict.needs_pages_check
        && f.pages_checked.is_none()
        && let Some(d) = f.domain_id
    {
        queue::enqueue(
            db,
            "check_pages",
            &format!("domain:{d}"),
            json!({"domain_id": d}),
        )
        .await?;
    }
    Ok(())
}

pub async fn reconcile_domain(db: &PgPool, domain_id: i64) -> anyhow::Result<()> {
    let files: Vec<i64> = sqlx::query_scalar("SELECT id FROM cname_files WHERE domain_id = $1")
        .bind(domain_id)
        .fetch_all(db)
        .await?;
    for id in files {
        reconcile_file(db, id).await?;
    }
    Ok(())
}

pub async fn reconcile_repo(db: &PgPool, repo_id: i64) -> anyhow::Result<()> {
    let files: Vec<i64> = sqlx::query_scalar("SELECT id FROM cname_files WHERE repo_id = $1")
        .bind(repo_id)
        .fetch_all(db)
        .await?;
    for id in files {
        reconcile_file(db, id).await?;
    }
    Ok(())
}

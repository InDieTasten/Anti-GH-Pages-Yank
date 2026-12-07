//! Integration tests against Postgres (DATABASE_URL; each test gets a fresh database with migrations applied).
use serde_json::json;
use sqlx::PgPool;

use crate::findings;
use crate::queue::{self, Job};

#[sqlx::test]
async fn enqueue_dedups_live_jobs(db: PgPool) {
    assert!(
        queue::enqueue(&db, "resolve_dns", "domain:1", json!({"domain_id": 1}))
            .await
            .unwrap()
    );
    assert!(
        !queue::enqueue(&db, "resolve_dns", "domain:1", json!({"domain_id": 1}))
            .await
            .unwrap()
    );
    // other kind, same key: independent
    assert!(
        queue::enqueue(&db, "check_pages", "domain:1", json!({"domain_id": 1}))
            .await
            .unwrap()
    );

    let job = queue::claim(&db, "resolve_dns", "t")
        .await
        .unwrap()
        .unwrap();
    // still running: no duplicate
    assert!(
        !queue::enqueue(&db, "resolve_dns", "domain:1", json!({}))
            .await
            .unwrap()
    );
    queue::complete(&db, &job, 5).await.unwrap();
    // finished: the same work may be queued again
    assert!(
        queue::enqueue(&db, "resolve_dns", "domain:1", json!({}))
            .await
            .unwrap()
    );
}

#[sqlx::test]
async fn concurrent_claims_never_share_a_job(db: PgPool) {
    for i in 0..20 {
        queue::enqueue(
            &db,
            "fetch_cname",
            &format!("file:{i}"),
            json!({"cname_file_id": i}),
        )
        .await
        .unwrap();
    }
    let claims = (0..20).map(|i| {
        let db = db.clone();
        tokio::spawn(async move {
            queue::claim(&db, "fetch_cname", &format!("w{i}"))
                .await
                .unwrap()
        })
    });
    let mut ids: Vec<i64> = vec![];
    for c in claims {
        ids.extend(c.await.unwrap().map(|j| j.id));
    }
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n, "a job was claimed twice");
    assert_eq!(n, 20);
    assert!(
        queue::claim(&db, "fetch_cname", "w")
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test]
async fn failures_back_off_then_fail_for_good(db: PgPool) {
    queue::enqueue(&db, "check_repo", "repo:1", json!({"repo_id": 1}))
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET max_attempts = 2")
        .execute(&db)
        .await
        .unwrap();

    let job = queue::claim(&db, "check_repo", "t").await.unwrap().unwrap();
    queue::fail(&db, &job, "boom", 1).await.unwrap();
    let (status, delay): (String, f64) =
        sqlx::query_as("SELECT status, extract(epoch FROM run_after - now())::float8 FROM jobs")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(status, "queued");
    assert!(delay > 20.0, "first retry is ~30s out, got {delay}");
    // not due yet
    assert!(
        queue::claim(&db, "check_repo", "t")
            .await
            .unwrap()
            .is_none()
    );

    sqlx::query("UPDATE jobs SET run_after = now()")
        .execute(&db)
        .await
        .unwrap();
    let job = queue::claim(&db, "check_repo", "t").await.unwrap().unwrap();
    assert_eq!(job.attempts, 2);
    queue::fail(&db, &job, "boom again", 1).await.unwrap();
    let (status, err): (String, String) = sqlx::query_as("SELECT status, last_error FROM jobs")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!((status.as_str(), err.as_str()), ("failed", "boom again"));
    let failed: i64 =
        sqlx::query_scalar("SELECT sum(failed) FROM job_stats_minute WHERE kind = 'check_repo'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(failed, 2);
}

#[sqlx::test]
async fn rate_limit_requeues_without_using_an_attempt(db: PgPool) {
    queue::enqueue(&db, "discover", "q#1", json!({"query": "q", "page": 1}))
        .await
        .unwrap();
    let job: Job = queue::claim(&db, "discover", "t").await.unwrap().unwrap();
    let until = chrono::Utc::now() + chrono::Duration::minutes(5);
    queue::rate_limited(&db, &job, until, "GitHub search rate limit")
        .await
        .unwrap();

    let (status, attempts): (String, i32) = sqlx::query_as("SELECT status, attempts FROM jobs")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!((status.as_str(), attempts), ("queued", 0));
    let ctl = queue::load_control(&db, "discover").await.unwrap();
    assert!(ctl.blocked_until.unwrap() > chrono::Utc::now());
    assert_eq!(
        ctl.blocked_reason.as_deref(),
        Some("GitHub search rate limit")
    );
}

/// repo `owner/site` with a CNAME file naming `domain`, which resolved to `chain`. Returns (file id, domain id).
async fn seed(
    db: &PgPool,
    owner: &str,
    domain: &str,
    chain: &[&str],
    logins: Option<&[&str]>,
) -> (i64, i64) {
    let repo: i64 = sqlx::query_scalar(
        "INSERT INTO repos (owner, name, full_name, last_checked_at) VALUES ($1, 'site', $1 || '/site', now())
         RETURNING id",
    )
    .bind(owner)
    .fetch_one(db)
    .await
    .unwrap();
    let dom: i64 = sqlx::query_scalar(
        "INSERT INTO domains (name, last_pages_check_at) VALUES ($1, now()) RETURNING id",
    )
    .bind(domain)
    .fetch_one(db)
    .await
    .unwrap();
    let logins: Option<Vec<String>> = logins.map(|l| l.iter().map(|s| s.to_string()).collect());
    let file: i64 = sqlx::query_scalar(
        "INSERT INTO cname_files (repo_id, path, domain_id, author_logins) VALUES ($1, 'CNAME', $2, $3) RETURNING id",
    )
    .bind(repo)
    .bind(dom)
    .bind(logins)
    .fetch_one(db)
    .await
    .unwrap();
    observe(db, dom, chain).await;
    (file, dom)
}

async fn observe(db: &PgPool, dom: i64, chain: &[&str]) {
    sqlx::query(
        "INSERT INTO dns_observations (domain_id, rcode, cname_chain, final_rcode, addrs, observed_at)
         VALUES ($1, 'NOERROR', $2, 'NOERROR', '{185.199.108.153}', clock_timestamp())",
    )
    .bind(dom)
    .bind(chain.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    .execute(db)
    .await
    .unwrap();
}

async fn finding_states(db: &PgPool, file: i64) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT kind, status, resolution_reason FROM findings WHERE cname_file_id = $1 ORDER BY id",
    )
    .bind(file)
    .fetch_all(db)
    .await
    .unwrap()
}

#[sqlx::test]
async fn findings_open_then_resolve_when_dns_moves(db: PgPool) {
    let (file, dom) = seed(
        &db,
        "haueosc",
        "hauecs.wiki",
        &["doge2077.github.io."],
        Some(&["haueosc"]),
    )
    .await;
    findings::reconcile_file(&db, file).await.unwrap();
    findings::reconcile_file(&db, file).await.unwrap(); // idempotent
    assert_eq!(
        finding_states(&db, file).await,
        vec![("owner_mismatch".into(), "open".into(), None)]
    );

    // the owner fixes their DNS
    observe(&db, dom, &["haueosc.github.io."]).await;
    findings::reconcile_domain(&db, dom).await.unwrap();
    assert_eq!(
        finding_states(&db, file).await,
        vec![(
            "owner_mismatch".into(),
            "resolved".into(),
            Some("DNS no longer points to GitHub Pages".into())
        )]
    );
}

#[sqlx::test]
async fn false_positive_survives_reconcile(db: PgPool) {
    let (file, _) = seed(
        &db,
        "mattmakai",
        "www.mattmakai.com",
        &["makaimc.github.io."],
        Some(&[]),
    )
    .await;
    findings::reconcile_file(&db, file).await.unwrap();
    sqlx::query("UPDATE findings SET status = 'false_positive'")
        .execute(&db)
        .await
        .unwrap();
    findings::reconcile_file(&db, file).await.unwrap();
    let states = finding_states(&db, file).await;
    assert_eq!(
        states.len(),
        1,
        "no new open finding next to the false positive"
    );
    assert_eq!(states[0].1, "false_positive");
}

#[sqlx::test]
async fn unknown_committers_queue_a_repo_check_instead_of_a_finding(db: PgPool) {
    let (file, _) = seed(&db, "alice", "alice.example.com", &["bob.github.io."], None).await;
    findings::reconcile_file(&db, file).await.unwrap();
    assert!(finding_states(&db, file).await.is_empty());
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'check_repo' AND status = 'queued'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(queued, 1);
}

#[sqlx::test]
async fn removed_file_resolves_findings(db: PgPool) {
    let (file, _) = seed(
        &db,
        "mohadin",
        "docs.openwa.dev",
        &["open-wa.github.io."],
        Some(&["mohadin"]),
    )
    .await;
    findings::reconcile_file(&db, file).await.unwrap();
    sqlx::query("UPDATE cname_files SET removed_at = now()")
        .execute(&db)
        .await
        .unwrap();
    findings::reconcile_file(&db, file).await.unwrap();
    assert_eq!(
        finding_states(&db, file).await,
        vec![(
            "owner_mismatch".into(),
            "resolved".into(),
            Some("CNAME file removed".into())
        )]
    );
}

#[sqlx::test]
async fn api_list_endpoints_parse_paging(db: PgPool) {
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;
    crate::install_crypto();
    let ctx = std::sync::Arc::new(crate::Ctx {
        db,
        gh: crate::github::GitHub::new(None).unwrap(),
        dns: crate::dns::Dns::new("cloudflare").unwrap(),
        http: reqwest::Client::new(),
        cfg: <crate::config::Config as clap::FromArgMatches>::from_arg_matches(
            &<crate::config::Config as clap::Args>::augment_args(clap::Command::new("t"))
                .get_matches_from(["t", "--database-url", "x"]),
        )
        .unwrap(),
        worker_id: "t".into(),
    });
    let app = crate::api::router(ctx);
    for url in [
        "/api/jobs?kind=discover&status=failed&limit=50&offset=0",
        "/api/findings?status=open&limit=10",
        "/api/domains?state=pages&q=x&limit=100&offset=100",
        "/api/queues",
        "/api/stats",
    ] {
        let res = app
            .clone()
            .oneshot(Request::get(url).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{url}");
    }
    let res = app
        .clone()
        .oneshot(
            Request::patch("/api/queues/resolve_dns")
                .header("content-type", "application/json")
                .header("remote-user", "tester")
                .body(Body::from(r#"{"rate_per_minute": 42, "concurrency": 3}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = app
        .oneshot(
            Request::post("/api/queues/resolve_dns/pause")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
}

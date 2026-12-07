//! Minimal GitHub REST client: code search, repo metadata, commit authors of a file, raw file content.
//! Tracks the X-RateLimit-* headers per resource (search, core) so the UI can show them, and turns a
//! 403/429 rate-limit answer into [`GhError::RateLimited`] with the time to wait until.
use std::collections::HashMap;
use std::sync::RwLock;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use reqwest::{Response, StatusCode, header::HeaderMap};
use serde::{Deserialize, Serialize};

const API: &str = "https://api.github.com";
const RAW: &str = "https://raw.githubusercontent.com";
const MAX_RAW_BYTES: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum GhError {
    #[error("GitHub rate limit ({resource}) until {until}")]
    RateLimited {
        resource: String,
        until: DateTime<Utc>,
    },
    #[error("GITHUB_TOKEN is not set")]
    NoToken,
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("GitHub answered {status}: {body}")]
    Status { status: StatusCode, body: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct RateLimit {
    pub limit: i64,
    pub remaining: i64,
    pub reset: DateTime<Utc>,
    pub observed_at: DateTime<Utc>,
}

pub struct GitHub {
    http: reqwest::Client,
    token: Option<String>,
    limits: RwLock<HashMap<String, RateLimit>>,
}

#[derive(Debug, Deserialize)]
pub struct SearchResult {
    pub total_count: i64,
    #[serde(default)]
    pub incomplete_results: bool,
    pub items: Vec<SearchItem>,
}

#[derive(Debug, Deserialize)]
pub struct SearchItem {
    pub name: String,
    pub path: String,
    pub repository: SearchRepo,
}

#[derive(Debug, Deserialize)]
pub struct SearchRepo {
    pub full_name: String,
    pub name: String,
    pub owner: Owner,
    #[serde(default)]
    pub fork: bool,
}

#[derive(Debug, Deserialize)]
pub struct Owner {
    pub login: String,
}

#[derive(Debug, Deserialize)]
pub struct RepoInfo {
    #[serde(default)]
    pub fork: bool,
    pub owner: Owner,
    pub name: String,
}

#[derive(Debug, Deserialize)]
struct CommitItem {
    author: Option<Owner>,
    committer: Option<Owner>,
}

impl GitHub {
    pub fn new(token: Option<String>) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("anti-yank/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            http,
            token: token.filter(|t| !t.is_empty()),
            limits: RwLock::new(HashMap::new()),
        })
    }

    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    pub fn rate_limits(&self) -> HashMap<String, RateLimit> {
        self.limits.read().unwrap().clone()
    }

    fn api(&self, path: &str) -> Result<reqwest::RequestBuilder, GhError> {
        let token = self.token.as_deref().ok_or(GhError::NoToken)?;
        Ok(self
            .http
            .get(format!("{API}{path}"))
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28"))
    }

    fn record_limits(&self, headers: &HeaderMap) {
        let h = |k: &str| {
            headers
                .get(k)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<i64>().ok())
        };
        let resource = headers
            .get("x-ratelimit-resource")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("core")
            .to_string();
        if let (Some(limit), Some(remaining), Some(reset)) = (
            h("x-ratelimit-limit"),
            h("x-ratelimit-remaining"),
            h("x-ratelimit-reset"),
        ) {
            let reset = Utc
                .timestamp_opt(reset, 0)
                .single()
                .unwrap_or_else(Utc::now);
            self.limits.write().unwrap().insert(
                resource,
                RateLimit {
                    limit,
                    remaining,
                    reset,
                    observed_at: Utc::now(),
                },
            );
        }
    }

    /// Check the status; rate limiting becomes [`GhError::RateLimited`].
    async fn check(&self, resp: Response) -> Result<Response, GhError> {
        self.record_limits(resp.headers());
        let status = resp.status();
        if status.is_success() || status == StatusCode::NOT_FOUND {
            return Ok(resp);
        }
        let headers = resp.headers().clone();
        let body = resp.text().await.unwrap_or_default();
        if status == StatusCode::TOO_MANY_REQUESTS
            || (status == StatusCode::FORBIDDEN
                && (body.contains("rate limit") || headers.contains_key("retry-after")))
        {
            let hint = |k: &str| {
                headers
                    .get(k)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<i64>().ok())
            };
            let until = if let Some(secs) = hint("retry-after") {
                Utc::now() + chrono::Duration::seconds(secs.max(1))
            } else if hint("x-ratelimit-remaining") == Some(0)
                && let Some(reset) = hint("x-ratelimit-reset")
            {
                Utc.timestamp_opt(reset + 1, 0)
                    .single()
                    .unwrap_or_else(Utc::now)
            } else {
                Utc::now() + chrono::Duration::seconds(60)
            };
            let resource = headers
                .get("x-ratelimit-resource")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("secondary")
                .to_string();
            return Err(GhError::RateLimited { resource, until });
        }
        Err(GhError::Status {
            status,
            body: body.chars().take(300).collect(),
        })
    }

    pub async fn search_code(&self, q: &str, page: u32) -> Result<SearchResult, GhError> {
        let resp = self
            .api("/search/code")?
            .query(&[("q", q), ("per_page", "100"), ("page", &page.to_string())])
            .send()
            .await?;
        let resp = self.check(resp).await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Err(GhError::Status {
                status: StatusCode::NOT_FOUND,
                body: "search endpoint not found".into(),
            });
        }
        Ok(resp.json().await?)
    }

    /// None if the repository no longer exists (or is no longer public).
    pub async fn repo(&self, full_name: &str) -> Result<Option<RepoInfo>, GhError> {
        let resp = self.api(&format!("/repos/{full_name}"))?.send().await?;
        let resp = self.check(resp).await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(resp.json().await?))
    }

    /// Lowercased GitHub logins that authored or committed changes to `path` (excluding GitHub's web-flow bot).
    pub async fn file_commit_logins(
        &self,
        full_name: &str,
        path: &str,
    ) -> Result<Vec<String>, GhError> {
        let resp = self
            .api(&format!("/repos/{full_name}/commits"))?
            .query(&[("path", path), ("per_page", "100")])
            .send()
            .await?;
        let resp = self.check(resp).await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(vec![]);
        }
        let commits: Vec<CommitItem> = resp.json().await?;
        let mut logins: Vec<String> = commits
            .into_iter()
            .flat_map(|c| [c.author, c.committer])
            .flatten()
            .map(|o| o.login.to_ascii_lowercase())
            .filter(|l| l != "web-flow")
            .collect();
        logins.sort();
        logins.dedup();
        Ok(logins)
    }

    /// The file at the default branch's HEAD; None on 404 (file, branch or repo gone).
    pub async fn raw_file(&self, full_name: &str, path: &str) -> Result<Option<String>, GhError> {
        let path: String = path
            .split('/')
            .map(|seg| {
                seg.bytes()
                    .map(|b| match b {
                        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                            (b as char).to_string()
                        }
                        _ => format!("%{b:02X}"),
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("/");
        let resp = self
            .http
            .get(format!("{RAW}/{full_name}/HEAD/{path}"))
            .send()
            .await?;
        let resp = self.check(resp).await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let bytes = resp.bytes().await?;
        let bytes = &bytes[..bytes.len().min(MAX_RAW_BYTES)];
        Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
    }
}

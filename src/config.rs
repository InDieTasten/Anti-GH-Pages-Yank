//! Configuration from the environment (see README "Configuration").
use clap::Args;

#[derive(Debug, Clone, Args)]
pub struct Config {
    /// Postgres connection string
    #[arg(long, env = "DATABASE_URL")]
    pub database_url: String,

    /// GitHub token for code search and repo checks (public read is enough)
    #[arg(long, env = "GITHUB_TOKEN", hide_env_values = true)]
    pub github_token: Option<String>,

    /// Address the HTTP server listens on
    #[arg(long, env = "LISTEN", default_value = "0.0.0.0:8080")]
    pub listen: String,

    /// DNS resolvers: "cloudflare", "google", "quad9", "system" or comma-separated IPs
    #[arg(long, env = "DNS_RESOLVERS", default_value = "cloudflare")]
    pub dns_resolvers: String,

    /// Disable the in-process workers and scheduler (API/UI only)
    #[arg(long, env = "NO_WORKERS", default_value_t = false)]
    pub no_workers: bool,

    /// Hours between full discovery sweeps over GitHub code search
    #[arg(long, env = "DISCOVER_INTERVAL_HOURS", default_value_t = 24)]
    pub discover_interval_hours: i64,

    /// Extra search terms to split discovery shards by (each shard is capped at 1000 results by GitHub)
    #[arg(
        long,
        env = "DISCOVER_TERMS",
        default_value = "com,io,net,org,dev,me,app,xyz,de,co,tech,site,blog",
        value_delimiter = ','
    )]
    pub discover_terms: Vec<String>,

    /// Hours between re-resolving a domain
    #[arg(long, env = "DNS_INTERVAL_HOURS", default_value_t = 24)]
    pub dns_interval_hours: i64,

    /// Hours between re-checking a domain that points to GitHub Pages for an unclaimed site
    #[arg(long, env = "PAGES_INTERVAL_HOURS", default_value_t = 24)]
    pub pages_interval_hours: i64,

    /// Hours between re-fetching a CNAME file (detects removal)
    #[arg(long, env = "FILE_INTERVAL_HOURS", default_value_t = 72)]
    pub file_interval_hours: i64,

    /// Hours between re-checking a repository (existence, fork, CNAME committers)
    #[arg(long, env = "REPO_INTERVAL_HOURS", default_value_t = 168)]
    pub repo_interval_hours: i64,

    /// Days to keep finished jobs and per-minute job stats
    #[arg(long, env = "JOB_RETENTION_DAYS", default_value_t = 7)]
    pub job_retention_days: i64,
}

impl Config {
    /// Discovery search queries: `filename:CNAME` split by file size and (optionally) a content term.
    pub fn discover_queries(&self) -> Vec<String> {
        let mut sizes: Vec<String> = vec!["size:<8".into()];
        // exact sizes must be written as ranges: GitHub rejects `size:10` with a query parse error
        sizes.extend((8..=40).map(|n| format!("size:{n}..{n}")));
        sizes.extend(["size:41..50", "size:51..80", "size:>80"].map(String::from));
        let terms: Vec<&str> = self
            .discover_terms
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .collect();
        let mut out = vec![];
        for size in &sizes {
            out.push(format!("filename:CNAME {size}"));
            for term in &terms {
                out.push(format!("filename:CNAME {term} {size}"));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn discover_queries_use_valid_size_syntax() {
        let cfg = super::Config {
            database_url: String::new(),
            github_token: None,
            listen: String::new(),
            dns_resolvers: String::new(),
            no_workers: true,
            discover_interval_hours: 24,
            discover_terms: vec!["com".into(), " ".into()],
            dns_interval_hours: 24,
            pages_interval_hours: 24,
            file_interval_hours: 72,
            repo_interval_hours: 168,
            job_retention_days: 7,
        };
        let q = cfg.discover_queries();
        assert_eq!(q.len(), 37 * 2);
        assert!(q.contains(&"filename:CNAME size:10..10".to_string()));
        assert!(q.contains(&"filename:CNAME com size:>80".to_string()));
        // GitHub answers 422 to a bare exact size
        assert!(q.iter().all(|s| !s.split(' ').any(|t| {
            t.strip_prefix("size:")
                .is_some_and(|v| v.parse::<u32>().is_ok())
        })));
    }
}

//! anti-yank: finds GitHub Pages custom domains that can be taken over ("yanked") and tracks them in Postgres.
//! One binary: HTTP API + embedded React UI + in-process job workers and scheduler.
mod api;
mod classify;
mod config;
#[cfg(test)]
mod db_tests;
mod dns;
mod findings;
mod github;
mod jobs;
mod queue;
mod scheduler;

use std::io::{Read as _, Write as _};
use std::sync::Arc;

use clap::{Parser, Subcommand};
use sqlx::postgres::PgPoolOptions;

use crate::config::Config;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the API, UI, workers and scheduler (default)
    Serve(Config),
    /// Apply database migrations and exit
    Migrate {
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
    },
    /// Exit 0 if the local server answers /healthz (container health check)
    Healthcheck {
        #[arg(long, env = "LISTEN", default_value = "0.0.0.0:8080")]
        listen: String,
    },
}

/// Shared state for API handlers and job workers.
pub struct Ctx {
    pub db: sqlx::PgPool,
    pub gh: github::GitHub,
    pub dns: dns::Dns,
    pub http: reqwest::Client,
    pub cfg: Config,
    pub worker_id: String,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let cmd = match cli.cmd {
        Some(c) => c,
        // no subcommand: serve, with everything from the environment
        None => Cmd::Serve(Config::try_parse_from_env()?),
    };
    if let Cmd::Healthcheck { listen } = &cmd {
        std::process::exit(if healthcheck(listen) { 0 } else { 1 });
    }
    tracing_subscriber::fmt()
        .with_target(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn,hickory=warn".into()),
        )
        .init();
    install_crypto();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async move {
            match cmd {
                Cmd::Migrate { database_url } => {
                    let db = PgPoolOptions::new()
                        .max_connections(1)
                        .connect(&database_url)
                        .await?;
                    sqlx::migrate!().run(&db).await?;
                    tracing::info!("migrations applied");
                    Ok(())
                }
                Cmd::Serve(cfg) => serve(cfg).await,
                Cmd::Healthcheck { .. } => unreachable!(),
            }
        })
}

impl Config {
    fn try_parse_from_env() -> anyhow::Result<Config> {
        #[derive(Parser)]
        struct Only {
            #[command(flatten)]
            cfg: Config,
        }
        Ok(Only::try_parse_from(["anti-yank"])?.cfg)
    }
}

async fn serve(cfg: Config) -> anyhow::Result<()> {
    let db = PgPoolOptions::new()
        .max_connections(24)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .connect(&cfg.database_url)
        .await?;
    sqlx::migrate!().run(&db).await?;
    let gh = github::GitHub::new(cfg.github_token.clone())?;
    if !gh.has_token() {
        tracing::warn!("GITHUB_TOKEN is not set: discover and check_repo jobs will fail");
    }
    let ctx = Arc::new(Ctx {
        dns: dns::Dns::new(&cfg.dns_resolvers)?,
        http: reqwest::Client::builder()
            .user_agent(concat!(
                "anti-yank/",
                env!("CARGO_PKG_VERSION"),
                " (GitHub Pages takeover monitor)"
            ))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()?,
        worker_id: std::env::var("HOSTNAME").unwrap_or_else(|_| "anti-yank".into()),
        db,
        gh,
        cfg,
    });

    if !ctx.cfg.no_workers {
        queue::recover_running(&ctx.db).await?;
        for kind in queue::KINDS {
            tokio::spawn(queue::run_kind(ctx.clone(), kind));
        }
        tokio::spawn(scheduler::run(ctx.clone()));
    }

    let app = api::router(ctx.clone());
    let listener = tokio::net::TcpListener::bind(&ctx.cfg.listen).await?;
    tracing::info!("anti-yank listening on {}", ctx.cfg.listen);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("shutting down");
        })
        .await?;
    Ok(())
}

/// TLS for reqwest. ring (as sqlx uses): deprecated only for lacking post-quantum key exchange; avoids aws-lc's
/// C build on musl.
pub fn install_crypto() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// For the container health check: there is no shell or curl in the distroless image.
fn healthcheck(listen: &str) -> bool {
    let addr = listen.replace("0.0.0.0", "127.0.0.1");
    let Ok(mut stream) = std::net::TcpStream::connect(&addr) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
    if stream
        .write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).contains(" 200 ")
}

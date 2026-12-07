# Anti-GH-Pages-Yank

When a GitHub repository with a custom domain (a `CNAME` file) is deleted, or its Pages site is turned off, the
domain's DNS often still points at GitHub Pages. Anyone on GitHub can then claim that domain for their own Pages
site and serve content under it. This is a "yank" (a subdomain takeover).

**anti-yank** finds these cases continuously. It records everything in Postgres and shows it in a web UI.

## How it works

A pipeline of queued jobs, all stored in Postgres:

| Queue | What a job does |
|---|---|
| `discover` | Fetches one page of GitHub code search for `filename:CNAME`. GitHub caps every query at 1000 results, so the search is split into shards by file size and an optional content term (`DISCOVER_TERMS`). |
| `fetch_cname` | Downloads the file from the default branch and extracts the hostname: first non-empty line, with scheme, path and port removed. A 404 marks the file as removed. |
| `resolve_dns` | Follows the CNAME chain hop by hop, then the A/AAAA records. Timeouts and SERVFAIL are recorded as such; they never count as a target and never decide a finding. |
| `check_pages` | For domains that point to GitHub Pages (a `*.github.io` CNAME or the Pages IPs), requests `http://<domain>/` and looks for the "There isn't a GitHub Pages site here" 404. |
| `check_repo` | Checks whether the repository still exists, whether it is a fork, and which GitHub logins committed the CNAME file. |

After every step, the CNAME file's **findings** are reconciled:

| Finding | Meaning |
|---|---|
| `takeover_possible` | The domain points to GitHub Pages and Pages says no site serves it: anyone can claim it. |
| `owner_mismatch` | The CNAME points at `otheruser.github.io` while the repo belongs to someone else. Forks don't count, and neither do repos where `otheruser` committed the CNAME. |
| `dangling_dns` | The domain, or the end of its CNAME chain, is NXDOMAIN. |

Findings resolve on their own, with a reason, when the DNS moves away, the CNAME file is removed, or the repo is
deleted. A finding can be marked as a false positive in the UI; it then stays out of the open list.

The scheduler starts a discovery sweep every `DISCOVER_INTERVAL_HOURS`. It also re-queues stale entities:
- DNS older than `DNS_INTERVAL_HOURS`
- Pages checks older than `PAGES_INTERVAL_HOURS`
- files older than `FILE_INTERVAL_HOURS`
- repos with findings older than `REPO_INTERVAL_HOURS`

A queued or running job is never queued twice for the same work.

### Job control

Each queue has a row in `queue_controls`, editable from the **Jobs** page or the API:

- **pause / resume**
- **rate per minute**: a token bucket. The default for `discover` is 9/min, which fits the code search limit of 10/min.
- **concurrency**

The workers re-read these settings every second, so a change applies without a restart. When GitHub answers 403
or 429 with a rate limit, the job goes back on the queue without using up an attempt, and its whole queue waits
until the reset time. Other failures retry with exponential backoff (30s to 1h, 5 attempts) and then show up as
failed, where you can retry them.

## Running

```sh
GITHUB_TOKEN=$(gh auth token) docker compose up --build   # app + Postgres, http://localhost:8080
```

Development: run `cargo run` with `DATABASE_URL` set, and `npm run dev` in `web/`, which proxies `/api` to :8080.

Tests: `cargo test` needs `DATABASE_URL` pointing at a Postgres server where the user may create databases. The
DB tests create a throwaway database for each test.

### Container contract

- Image `ghcr.io/indietasten/anti-yank` (`:edge` follows `main`, `:sha-<short>` per commit). It is a distroless
  static binary that runs as 1000:1000 with a read-only root filesystem.
- Listens on `:8080`. `/healthz` checks the database. The `anti-yank healthcheck` command is the image's
  `HEALTHCHECK`.
- Migrations run at startup (`anti-yank migrate` runs only them).
- State lives only in Postgres. The app has no volumes.
- One instance only: on startup it re-queues every job left `running`.
- There is no authentication. Put it behind a forward-auth proxy, which should pass `Remote-User`; queue and
  finding changes are logged and attributed to that header.

### Configuration

| Variable | Default | |
|---|---|---|
| `DATABASE_URL` | required | `postgres://user:pass@host/db` |
| `GITHUB_TOKEN` | unset | Needed for discovery and repo checks. A fine-grained token with public read-only access is enough. |
| `LISTEN` | `0.0.0.0:8080` | |
| `DNS_RESOLVERS` | `cloudflare` | `cloudflare`, `google`, `quad9`, `system`, or comma-separated IPs |
| `NO_WORKERS` | `false` | API and UI only |
| `DISCOVER_INTERVAL_HOURS` | `24` | |
| `DISCOVER_TERMS` | `com,io,net,org,dev,me,app,xyz,de,co,tech,site,blog` | Extra shard split; leave empty to split by size only |
| `DNS_INTERVAL_HOURS` | `24` | |
| `PAGES_INTERVAL_HOURS` | `24` | |
| `FILE_INTERVAL_HOURS` | `72` | |
| `REPO_INTERVAL_HOURS` | `168` | |
| `JOB_RETENTION_DAYS` | `7` | Finished jobs and per-minute stats |
| `RUST_LOG` | `info` | |

### API

All under `/api`:

- **Read:** `stats`, `findings?status=&kind=&q=`, `domains?state=&q=`, `domains/{name}`, `queues`, `jobs?kind=&status=`
- **Findings:** `PATCH findings/{id}` with `{status: "false_positive" | "open", note}`
- **Domains:** `POST domains/{name}/recheck`
- **Queues:**
  - `POST queues/{kind}/pause`, `POST queues/{kind}/resume`
  - `PATCH queues/{kind}` with `{rate_per_minute, concurrency}`
  - `POST queues/{kind}/retry-failed`, `POST queues/{kind}/purge`, `POST queues/{kind}/unblock`
- **Discovery:** `POST discover/trigger`
- **Jobs:** `POST jobs/{id}/retry`

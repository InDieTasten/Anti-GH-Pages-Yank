-- anti-yank schema: CNAME files found on GitHub, the domains they claim, what DNS and GitHub Pages say about those
-- domains, the findings derived from that, and the Postgres-backed job queue that drives it all.

CREATE TABLE repos (
    id               BIGSERIAL PRIMARY KEY,
    owner            TEXT        NOT NULL,
    name             TEXT        NOT NULL,
    full_name        TEXT        NOT NULL UNIQUE,
    is_fork          BOOLEAN     NOT NULL DEFAULT false,
    first_seen       TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen        TIMESTAMPTZ NOT NULL DEFAULT now(),   -- last time discovery returned it
    last_checked_at  TIMESTAMPTZ,                          -- last check_repo
    deleted_at       TIMESTAMPTZ                           -- repo API returned 404
);

CREATE TABLE domains (
    id                    BIGSERIAL PRIMARY KEY,
    name                  TEXT        NOT NULL UNIQUE,
    first_seen            TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- current state, denormalized from the latest observation for listing and filtering
    state                 TEXT        NOT NULL DEFAULT 'unresolved',
    pages_target          TEXT,       -- e.g. "someuser.github.io" when the CNAME chain ends at GitHub Pages
    points_to_pages       BOOLEAN     NOT NULL DEFAULT false,
    pages_404             BOOLEAN,    -- GitHub Pages answers "There isn't a GitHub Pages site here"
    last_resolved_at      TIMESTAMPTZ,
    last_pages_check_at   TIMESTAMPTZ
);
CREATE INDEX domains_state ON domains (state);

CREATE TABLE cname_files (
    id             BIGSERIAL PRIMARY KEY,
    repo_id        BIGINT      NOT NULL REFERENCES repos (id) ON DELETE CASCADE,
    path           TEXT        NOT NULL,
    domain_id      BIGINT      REFERENCES domains (id),
    raw_content    TEXT,
    content_error  TEXT,       -- content could not be parsed into a hostname
    author_logins  TEXT[],     -- GitHub logins that committed to the file (NULL = not checked yet)
    first_seen     TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen      TIMESTAMPTZ NOT NULL DEFAULT now(),
    fetched_at     TIMESTAMPTZ,
    removed_at     TIMESTAMPTZ,
    UNIQUE (repo_id, path)
);
CREATE INDEX cname_files_domain ON cname_files (domain_id);

-- DNS history: a new row only when the result changes, otherwise last_seen is bumped
CREATE TABLE dns_observations (
    id               BIGSERIAL PRIMARY KEY,
    domain_id        BIGINT      NOT NULL REFERENCES domains (id) ON DELETE CASCADE,
    observed_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen        TIMESTAMPTZ NOT NULL DEFAULT now(),
    rcode            TEXT        NOT NULL,   -- NOERROR | NXDOMAIN | SERVFAIL | REFUSED | TIMEOUT | ERROR
    cname_chain      TEXT[]      NOT NULL DEFAULT '{}',
    final_rcode      TEXT,                   -- rcode of the last name in the chain (dangling CNAME detection)
    addrs            TEXT[]      NOT NULL DEFAULT '{}',
    pages_target     TEXT,
    points_to_pages  BOOLEAN     NOT NULL DEFAULT false,
    error            TEXT
);
CREATE INDEX dns_observations_domain ON dns_observations (domain_id, observed_at DESC);

CREATE TABLE pages_checks (
    id           BIGSERIAL PRIMARY KEY,
    domain_id    BIGINT      NOT NULL REFERENCES domains (id) ON DELETE CASCADE,
    checked_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen    TIMESTAMPTZ NOT NULL DEFAULT now(),
    http_status  INT,
    pages_404    BOOLEAN,
    server       TEXT,
    error        TEXT
);
CREATE INDEX pages_checks_domain ON pages_checks (domain_id, checked_at DESC);

CREATE TABLE findings (
    id                 BIGSERIAL PRIMARY KEY,
    kind               TEXT        NOT NULL,   -- owner_mismatch | takeover_possible | dangling_dns
    cname_file_id      BIGINT      NOT NULL REFERENCES cname_files (id) ON DELETE CASCADE,
    domain_id          BIGINT      NOT NULL REFERENCES domains (id) ON DELETE CASCADE,
    status             TEXT        NOT NULL DEFAULT 'open',   -- open | resolved | false_positive
    details            JSONB       NOT NULL DEFAULT '{}',
    first_seen         TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen          TIMESTAMPTZ NOT NULL DEFAULT now(),
    resolved_at        TIMESTAMPTZ,
    resolution_reason  TEXT,
    note               TEXT,
    updated_by         TEXT
);
-- at most one live finding per kind and CNAME file; a resolved one that comes back is a new row
CREATE UNIQUE INDEX findings_live ON findings (kind, cname_file_id) WHERE status IN ('open', 'false_positive');
CREATE INDEX findings_status ON findings (status, kind);

-- job queue
CREATE TABLE jobs (
    id            BIGSERIAL PRIMARY KEY,
    kind          TEXT        NOT NULL,
    key           TEXT        NOT NULL,   -- dedup key: one queued/running job per (kind, key)
    payload       JSONB       NOT NULL DEFAULT '{}',
    status        TEXT        NOT NULL DEFAULT 'queued',   -- queued | running | done | failed
    attempts      INT         NOT NULL DEFAULT 0,
    max_attempts  INT         NOT NULL DEFAULT 5,
    run_after     TIMESTAMPTZ NOT NULL DEFAULT now(),
    locked_at     TIMESTAMPTZ,
    locked_by     TEXT,
    last_error    TEXT,
    duration_ms   INT,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at   TIMESTAMPTZ
);
CREATE UNIQUE INDEX jobs_live_key ON jobs (kind, key) WHERE status IN ('queued', 'running');
CREATE INDEX jobs_claim ON jobs (kind, run_after) WHERE status = 'queued';
CREATE INDEX jobs_status ON jobs (status, kind);
CREATE INDEX jobs_finished ON jobs (finished_at) WHERE status IN ('done', 'failed');

CREATE TABLE queue_controls (
    kind             TEXT PRIMARY KEY,
    paused           BOOLEAN     NOT NULL DEFAULT false,
    rate_per_minute  INT         NOT NULL,
    concurrency      INT         NOT NULL,
    blocked_until    TIMESTAMPTZ,   -- set on upstream rate limiting (GitHub 403/429)
    blocked_reason   TEXT,
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_by       TEXT
);
INSERT INTO queue_controls (kind, rate_per_minute, concurrency) VALUES
    ('discover',     9,   1),    -- GitHub code search: 10 requests/minute authenticated
    ('fetch_cname',  120, 4),
    ('resolve_dns',  300, 16),
    ('check_pages',  120, 8),
    ('check_repo',   30,  2);    -- GitHub core API: 5000 requests/hour, 1-2 per job

CREATE TABLE job_stats_minute (
    kind      TEXT        NOT NULL,
    minute    TIMESTAMPTZ NOT NULL,
    done      INT         NOT NULL DEFAULT 0,
    failed    INT         NOT NULL DEFAULT 0,
    total_ms  BIGINT      NOT NULL DEFAULT 0,
    PRIMARY KEY (kind, minute)
);

-- discovery coverage per search shard (GitHub returns at most 1000 results per query)
CREATE TABLE discover_shards (
    query        TEXT PRIMARY KEY,
    total_count  INT,
    fetched      INT         NOT NULL DEFAULT 0,
    last_run_at  TIMESTAMPTZ
);

CREATE TABLE meta (
    key    TEXT PRIMARY KEY,
    value  JSONB NOT NULL
);

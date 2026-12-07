import { useEffect, useState } from 'react';
import { api, qs, usePoll, type Job, type QueueInfo, type Queues, type RateLimit } from '../api';
import { ThroughputColumns } from '../charts';
import { QUEUE_HELP, QUEUE_LABEL, ago, dateTime, num } from '../format';
import { ErrorBanner, Pill, useQueryParam } from '../ui';

export function Jobs() {
  const queues = usePoll<Queues>('/api/queues', 5000);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const act = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      setError(null);
      await fn();
      await queues.reload();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const q = queues.data;
  const allPaused = q?.queues.every((x) => x.control?.paused);
  return (
    <>
      <div className="page-head">
        <h1>Jobs</h1>
        <span className="muted small">refreshes every 5s</span>
        <span className="spacer" />
        <button
          disabled={busy || !q}
          onClick={() =>
            act(() => Promise.all((q?.queues ?? []).map((x) => api.post(`/api/queues/${x.kind}/${allPaused ? 'resume' : 'pause'}`))))
          }
        >
          {allPaused ? 'Resume all' : 'Pause all'}
        </button>
      </div>
      <ErrorBanner error={queues.error ?? error} />
      {q && !q.workers_enabled && (
        <div className="banner">
          <Pill tone="warning">Workers off</Pill>
          This instance runs with NO_WORKERS: queues are shown, nothing is processed here.
        </div>
      )}

      {q && (
        <div className="grid two">
          <DiscoverCard q={q} busy={busy} act={act} />
          <RateCard limits={q.github_rate_limits} token={q.github_token} />
        </div>
      )}

      <div className="grid queues">
        {q?.queues.map((x) => <QueueCard key={x.kind} q={x} busy={busy} act={act} />)}
      </div>

      <JobTable />
    </>
  );
}

type Act = (fn: () => Promise<unknown>) => Promise<void>;

function QueueState({ q }: { q: QueueInfo }) {
  const c = q.control;
  if (c?.paused) return <Pill tone="warning">Paused</Pill>;
  if (c?.blocked_until && new Date(c.blocked_until) > new Date())
    return (
      <Pill tone="serious" title={c.blocked_reason ?? undefined}>
        Rate limited, resumes {ago(c.blocked_until)}
      </Pill>
    );
  if (q.running > 0) return <Pill tone="good">Running</Pill>;
  if (q.due > 0) return <Pill tone="info">Waiting</Pill>;
  return <Pill tone="neutral">Idle</Pill>;
}

function QueueCard({ q, busy, act }: { q: QueueInfo; busy: boolean; act: Act }) {
  const c = q.control;
  const [rate, setRate] = useState(String(c?.rate_per_minute ?? ''));
  const [conc, setConc] = useState(String(c?.concurrency ?? ''));
  // follow server-side changes unless the user is editing
  const [dirty, setDirty] = useState(false);
  useEffect(() => {
    if (!dirty && c) {
      setRate(String(c.rate_per_minute));
      setConc(String(c.concurrency));
    }
  }, [c, dirty]);

  const scheduled = q.queued - q.due;
  const counts: [string, number, string?][] = [
    ['due', q.due, q.oldest_due ? `oldest ${ago(q.oldest_due)}` : undefined],
    ['running', q.running],
    ['done / 1h', q.done_1h, q.avg_ms_1h ? `avg ${num(q.avg_ms_1h)} ms` : undefined],
    ['failed', q.failed, q.failed_1h ? `${q.failed_1h} attempts failed in 1h` : undefined],
  ];
  return (
    <div className="card queue-card">
      <div className="card-head" style={{ marginBottom: 0 }}>
        <h2>{QUEUE_LABEL[q.kind] ?? q.kind}</h2>
        <QueueState q={q} />
        <span className="spacer" />
        <span className="muted small">{QUEUE_HELP[q.kind]}</span>
      </div>
      <div className="counts">
        {counts.map(([l, v, title]) => (
          <div className="count" key={l} title={title}>
            <div className="v">{num(v)}</div>
            <div className="l">{l}</div>
          </div>
        ))}
      </div>
      {scheduled > 0 && <div className="muted small">{num(scheduled)} more scheduled for later (retries, rate limit)</div>}
      <ThroughputColumns ariaLabel={`${q.kind} jobs completed per minute, last hour`} points={q.series} />
      <div className="controls">
        {c?.paused ? (
          <button className="primary" disabled={busy} onClick={() => act(() => api.post(`/api/queues/${q.kind}/resume`))}>
            Resume
          </button>
        ) : (
          <button disabled={busy} onClick={() => act(() => api.post(`/api/queues/${q.kind}/pause`))}>
            Pause
          </button>
        )}
        <label className="field">
          rate/min
          <input
            type="number"
            min={1}
            value={rate}
            onChange={(e) => {
              setDirty(true);
              setRate(e.target.value);
            }}
          />
        </label>
        <label className="field">
          parallel
          <input
            type="number"
            min={1}
            max={256}
            value={conc}
            onChange={(e) => {
              setDirty(true);
              setConc(e.target.value);
            }}
          />
        </label>
        <button
          disabled={busy || !dirty}
          onClick={() =>
            act(async () => {
              await api.patch(`/api/queues/${q.kind}`, { rate_per_minute: Number(rate), concurrency: Number(conc) });
              setDirty(false);
            })
          }
        >
          Apply
        </button>
        <span className="spacer" />
        {c?.blocked_until && (
          <button className="small" disabled={busy} onClick={() => act(() => api.post(`/api/queues/${q.kind}/unblock`))}>
            Unblock
          </button>
        )}
        {q.failed > 0 && (
          <button className="small" disabled={busy} onClick={() => act(() => api.post(`/api/queues/${q.kind}/retry-failed`))}>
            Retry failed
          </button>
        )}
        {q.queued > 0 && (
          <button
            className="small danger"
            disabled={busy}
            onClick={() => {
              if (confirm(`Drop all ${q.queued} queued ${q.kind} jobs? The scheduler re-queues stale work later.`))
                act(() => api.post(`/api/queues/${q.kind}/purge`));
            }}
          >
            Purge queued
          </button>
        )}
      </div>
      {c?.updated_by && (
        <div className="muted small">
          Last changed by {c.updated_by} {ago(c.updated_at)}
        </div>
      )}
    </div>
  );
}

function DiscoverCard({ q, busy, act }: { q: Queues; busy: boolean; act: Act }) {
  const d = q.discover;
  const pct = d.shards_total ? Math.min(100, (d.shards_run / d.shards_total) * 100) : 0;
  return (
    <div className="card">
      <div className="card-head">
        <h2>Discovery coverage</h2>
        <span className="spacer" />
        <button
          className="primary"
          disabled={busy || !q.github_token}
          onClick={() => act(() => api.post('/api/discover/trigger'))}
          title={q.github_token ? undefined : 'GITHUB_TOKEN is not configured'}
        >
          Run discovery now
        </button>
      </div>
      <dl className="kv">
        <dt>Search shards run</dt>
        <dd>
          {num(d.shards_run)} of {num(d.shards_total)}
          <div className="meter" style={{ marginTop: 4, maxWidth: 260 }}>
            <div style={{ width: `${pct}%` }} />
          </div>
        </dd>
        <dt>Saturated shards</dt>
        <dd title="GitHub returns at most 1000 results per query: results beyond that are missed">
          {num(d.shards_saturated)} {d.shards_saturated > 0 && <span className="muted small">(over 1000 results, partly missed)</span>}
        </dd>
        <dt>CNAME files seen</dt>
        <dd>{num(d.files_seen_last_sweep)}</dd>
        <dt>Last sweep</dt>
        <dd>
          {dateTime(d.last_sweep_started)} <span className="muted small">(every {d.interval_hours}h)</span>
        </dd>
      </dl>
    </div>
  );
}

function RateCard({ limits, token }: { limits: Record<string, RateLimit>; token: boolean }) {
  const entries = Object.entries(limits).sort(([a], [b]) => a.localeCompare(b));
  return (
    <div className="card">
      <div className="card-head">
        <h2>GitHub API rate limits</h2>
      </div>
      {!token && <div className="muted">GITHUB_TOKEN is not set.</div>}
      {token && entries.length === 0 && <div className="muted">No GitHub requests yet.</div>}
      <dl className="kv">
        {entries.map(([res, r]) => (
          <div key={res} style={{ display: 'contents' }}>
            <dt>{res}</dt>
            <dd>
              {num(r.remaining)} of {num(r.limit)} left, resets {ago(r.reset)}
              <div className="meter" style={{ marginTop: 4, maxWidth: 260 }}>
                <div style={{ width: `${r.limit ? (r.remaining / r.limit) * 100 : 0}%` }} />
              </div>
            </dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

function JobTable() {
  const [kind, setKind] = useQueryParam('kind');
  const [status, setStatus] = useQueryParam('status', 'failed');
  const jobs = usePoll<{ items: Job[] }>(`/api/jobs${qs({ kind, status, limit: 100 })}`, 5000);
  const [error, setError] = useState<string | null>(null);
  return (
    <div className="card">
      <div className="card-head">
        <h2>Jobs</h2>
        <div className="filters">
          <select value={status} onChange={(e) => setStatus(e.target.value)} aria-label="Job status">
            <option value="failed">Failed</option>
            <option value="queued">Queued</option>
            <option value="running">Running</option>
            <option value="done">Done</option>
            <option value="all">Any status</option>
          </select>
          <select value={kind} onChange={(e) => setKind(e.target.value)} aria-label="Job kind">
            <option value="">Any queue</option>
            {Object.entries(QUEUE_LABEL).map(([k, l]) => (
              <option key={k} value={k}>
                {l}
              </option>
            ))}
          </select>
        </div>
        <span className="muted small">latest 100</span>
      </div>
      <ErrorBanner error={jobs.error ?? error} />
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th>#</th>
              <th>Queue</th>
              <th>Key</th>
              <th>Status</th>
              <th className="num">Attempts</th>
              <th>When</th>
              <th className="num">ms</th>
              <th>Last error</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {jobs.data?.items.map((j) => (
              <tr key={j.id}>
                <td className="mono muted">{j.id}</td>
                <td className="nowrap">{QUEUE_LABEL[j.kind] ?? j.kind}</td>
                <td className="mono small">{j.key}</td>
                <td>
                  <JobStatus j={j} />
                </td>
                <td className="num">
                  {j.attempts}/{j.max_attempts}
                </td>
                <td className="muted nowrap small" title={dateTime(j.finished_at ?? j.locked_at ?? j.run_after)}>
                  {j.status === 'queued' ? `runs ${ago(j.run_after)}` : ago(j.finished_at ?? j.locked_at)}
                </td>
                <td className="num">{j.duration_ms ?? '–'}</td>
                <td className="small" style={{ maxWidth: 420, wordBreak: 'break-word' }}>
                  {j.last_error ?? ''}
                </td>
                <td>
                  {j.status === 'failed' && (
                    <button
                      className="small"
                      onClick={async () => {
                        try {
                          setError(null);
                          await api.post(`/api/jobs/${j.id}/retry`);
                          jobs.reload();
                        } catch (e) {
                          setError((e as Error).message);
                        }
                      }}
                    >
                      Retry
                    </button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        {jobs.data?.items.length === 0 && <div className="empty">No jobs match.</div>}
      </div>
    </div>
  );
}

function JobStatus({ j }: { j: Job }) {
  if (j.status === 'failed') return <Pill tone="critical">Failed</Pill>;
  if (j.status === 'running') return <Pill tone="good">Running</Pill>;
  if (j.status === 'done') return <Pill tone="neutral">Done</Pill>;
  return <Pill tone="info">Queued</Pill>;
}

import { usePoll, type Finding, type PageOf, type Stats } from '../api';
import { BarList, LineChart } from '../charts';
import { KIND_HELP, KIND_LABEL, STATE_LABEL, ago, num, shortDate } from '../format';
import { ErrorBanner, GithubRepoLink, KindPill, Link, Pill, navigate } from '../ui';

const STATE_ORDER = ['pages', 'external', 'nxdomain', 'dangling_cname', 'no_records', 'error', 'unresolved'];

export function Dashboard() {
  const stats = usePoll<Stats>('/api/stats', 15000);
  const latest = usePoll<PageOf<Finding>>('/api/findings?status=open&limit=10', 15000);
  const s = stats.data;
  const open = s?.findings.open ?? {};
  const totalOf = (o: Record<string, number | undefined> | undefined) =>
    Object.values(o ?? {}).reduce<number>((a, b) => a + (b ?? 0), 0);

  return (
    <>
      <div className="page-head">
        <h1>Dashboard</h1>
        <span className="muted small">
          Last discovery sweep {ago(s?.last_discover_sweep)}
        </span>
      </div>
      <ErrorBanner error={stats.error} />
      {s && !s.github_token && (
        <div className="banner" role="alert">
          <Pill tone="warning">No GitHub token</Pill>
          GITHUB_TOKEN is not set: discovery and repo checks cannot run.
        </div>
      )}

      <div className={`grid tiles ${stats.loading && s ? 'stale' : ''}`}>
        {(['takeover_possible', 'owner_mismatch', 'dangling_dns'] as const).map((k) => (
          <Link key={k} to={`/findings?status=open&kind=${k}`} className="card tile">
            <span className="label">
              <KindPill kind={k} />
            </span>
            <span className="value" style={{ color: 'var(--text-primary)' }}>
              {num(open[k] ?? 0)}
            </span>
            <span className="sub" title={KIND_HELP[k]}>
              open
            </span>
          </Link>
        ))}
        <div className="card tile">
          <span className="label">CNAME files monitored</span>
          <span className="value">{num(s?.cname_files_live)}</span>
          <span className="sub">
            {num(s?.repos)} repos · {num(s ? s.cname_files - s.cname_files_live : null)} removed
          </span>
        </div>
        <div className="card tile">
          <span className="label">Domains</span>
          <span className="value">{num(s?.domains)}</span>
          <span className="sub">{num(s?.domains_by_state.pages ?? 0)} on GitHub Pages</span>
        </div>
        <div className="card tile">
          <span className="label">Resolved findings</span>
          <span className="value">{num(totalOf(s?.findings.resolved))}</span>
          <span className="sub">{num(totalOf(s?.findings.false_positive))} marked false positive</span>
        </div>
      </div>

      <div className="grid two">
        <div className="card">
          <div className="card-head">
            <h2>Findings per day</h2>
            <span className="muted small">last 30 days</span>
          </div>
          {s && (
            <LineChart
              ariaLabel="Findings opened and resolved per day over the last 30 days"
              labels={s.findings_daily.map((d) => d.day)}
              formatLabel={shortDate}
              series={[
                { name: 'Opened', color: 'var(--series-1)', values: s.findings_daily.map((d) => d.opened) },
                { name: 'Resolved', color: 'var(--series-2)', values: s.findings_daily.map((d) => d.resolved) },
              ]}
            />
          )}
        </div>
        <div className="card">
          <div className="card-head">
            <h2>Domains by DNS state</h2>
          </div>
          {s && (
            <BarList
              onSelect={(k) => navigate(`/domains?state=${k}`)}
              rows={STATE_ORDER.filter((k) => s.domains_by_state[k]).map((k) => ({
                key: k,
                label: STATE_LABEL[k] ?? k,
                value: s.domains_by_state[k] ?? 0,
              }))}
            />
          )}
          {s && Object.keys(s.domains_by_state).length === 0 && <div className="empty">No domains yet.</div>}
        </div>
      </div>

      <div className="card">
        <div className="card-head">
          <h2>Latest open findings</h2>
          <span className="spacer" />
          <Link to="/findings">All findings</Link>
        </div>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>Kind</th>
                <th>Domain</th>
                <th>Claimed by</th>
                <th>Pages target</th>
                <th>Since</th>
              </tr>
            </thead>
            <tbody>
              {latest.data?.items.map((f) => (
                <tr key={f.id}>
                  <td>
                    <KindPill kind={f.kind} />
                  </td>
                  <td>
                    <Link to={`/domains/${encodeURIComponent(f.domain)}`}>{f.domain}</Link>
                  </td>
                  <td>
                    <GithubRepoLink repo={f.repo} path={f.path} />
                  </td>
                  <td className="mono">{f.pages_target ?? '–'}</td>
                  <td className="muted nowrap">{ago(f.first_seen)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {latest.data?.items.length === 0 && <div className="empty">No open findings.</div>}
        </div>
        <p className="muted small" style={{ marginBottom: 0 }}>
          {Object.entries(KIND_LABEL).map(([k, l]) => (
            <span key={k} style={{ display: 'block' }}>
              <strong>{l}:</strong> {KIND_HELP[k]}
            </span>
          ))}
        </p>
      </div>
    </>
  );
}

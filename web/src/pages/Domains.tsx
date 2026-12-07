import { qs, usePoll, type Domain, type PageOf } from '../api';
import { STATE_LABEL, ago, dateTime } from '../format';
import { ErrorBanner, Link, Pager, Pill, StatePill, useQueryParam } from '../ui';

const LIMIT = 100;

export function Domains() {
  const [state, setState] = useQueryParam('state');
  const [q, setQ] = useQueryParam('q');
  const [page, setPage] = useQueryParam('page', '0');
  const offset = Number(page) || 0;
  const list = usePoll<PageOf<Domain>>(`/api/domains${qs({ state, q, limit: LIMIT, offset })}`, 30000);

  return (
    <>
      <div className="page-head">
        <h1>Domains</h1>
        <span className="muted small">{list.data ? `${list.data.total.toLocaleString()} matching` : ''}</span>
      </div>
      <div className="filters">
        <select value={state} onChange={(e) => setState(e.target.value)} aria-label="DNS state">
          <option value="">Any DNS state</option>
          {Object.entries(STATE_LABEL).map(([k, l]) => (
            <option key={k} value={k}>
              {l}
            </option>
          ))}
        </select>
        <input type="search" placeholder="Search domains" defaultValue={q} onChange={(e) => setQ(e.target.value)} />
      </div>
      <ErrorBanner error={list.error} />
      <div className={`card ${list.loading && list.data ? 'stale' : ''}`}>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>Domain</th>
                <th>DNS state</th>
                <th>Pages target</th>
                <th>Pages site</th>
                <th className="num">CNAME files</th>
                <th className="num">Open findings</th>
                <th>Resolved</th>
              </tr>
            </thead>
            <tbody>
              {list.data?.items.map((d) => (
                <tr key={d.id}>
                  <td>
                    <Link to={`/domains/${encodeURIComponent(d.name)}`}>{d.name}</Link>
                  </td>
                  <td>
                    <StatePill state={d.state} />
                  </td>
                  <td className="mono">{d.pages_target ?? '–'}</td>
                  <td>
                    <PagesSite d={d} />
                  </td>
                  <td className="num">{d.files}</td>
                  <td className="num">{d.open_findings > 0 ? <strong>{d.open_findings}</strong> : 0}</td>
                  <td className="muted nowrap" title={dateTime(d.last_resolved_at)}>
                    {ago(d.last_resolved_at)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {list.data?.items.length === 0 && <div className="empty">No domains match.</div>}
        </div>
        {list.data && (
          <Pager total={list.data.total} limit={LIMIT} offset={offset} onOffset={(o) => setPage(String(o))} />
        )}
      </div>
    </>
  );
}

export function PagesSite({ d }: { d: Domain }) {
  if (!d.points_to_pages) return <span className="muted">–</span>;
  if (d.pages_404 === true) return <Pill tone="critical">Unclaimed</Pill>;
  if (d.pages_404 === false) return <Pill tone="good">Served</Pill>;
  return <Pill tone="neutral">Not checked</Pill>;
}

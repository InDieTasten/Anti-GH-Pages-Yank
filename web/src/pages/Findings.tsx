import { useState } from 'react';
import { api, qs, usePoll, type Finding, type PageOf } from '../api';
import { KIND_LABEL, ago, dateTime } from '../format';
import { ErrorBanner, GithubRepoLink, KindPill, Link, Pager, StatusPill, useQueryParam } from '../ui';

const LIMIT = 50;

export function Findings() {
  const [status, setStatus] = useQueryParam('status', 'open');
  const [kind, setKind] = useQueryParam('kind');
  const [q, setQ] = useQueryParam('q');
  const [page, setPage] = useQueryParam('page', '0');
  const offset = Number(page) || 0;
  const list = usePoll<PageOf<Finding>>(`/api/findings${qs({ status, kind, q, limit: LIMIT, offset })}`, 30000);
  const [actionError, setActionError] = useState<string | null>(null);

  const update = async (f: Finding, body: { status?: string; note?: string }) => {
    try {
      setActionError(null);
      await api.patch(`/api/findings/${f.id}`, body);
      list.reload();
    } catch (e) {
      setActionError((e as Error).message);
    }
  };

  return (
    <>
      <div className="page-head">
        <h1>Findings</h1>
        <span className="muted small">{list.data ? `${list.data.total.toLocaleString()} matching` : ''}</span>
      </div>
      <div className="filters">
        <select value={status} onChange={(e) => setStatus(e.target.value)} aria-label="Status">
          <option value="open">Open</option>
          <option value="false_positive">False positive</option>
          <option value="resolved">Resolved</option>
          <option value="all">Any status</option>
        </select>
        <select value={kind} onChange={(e) => setKind(e.target.value)} aria-label="Kind">
          <option value="">Any kind</option>
          {Object.entries(KIND_LABEL).map(([k, l]) => (
            <option key={k} value={k}>
              {l}
            </option>
          ))}
        </select>
        <input type="search" placeholder="Domain or repository" defaultValue={q} onChange={(e) => setQ(e.target.value)} />
      </div>
      <ErrorBanner error={list.error ?? actionError} />
      <div className={`card ${list.loading && list.data ? 'stale' : ''}`}>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>Kind</th>
                <th>Domain</th>
                <th>Claimed by</th>
                <th>Details</th>
                <th>First seen</th>
                <th>Status</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {list.data?.items.map((f) => (
                <tr key={f.id}>
                  <td>
                    <KindPill kind={f.kind} />
                  </td>
                  <td>
                    <Link to={`/domains/${encodeURIComponent(f.domain)}`}>{f.domain}</Link>
                  </td>
                  <td>
                    <GithubRepoLink repo={f.repo} path={f.path} />
                    {f.repo_is_fork && <span className="muted small"> (fork)</span>}
                  </td>
                  <td className="small">
                    <Details f={f} />
                    {f.note && <div className="muted">Note: {f.note}</div>}
                  </td>
                  <td className="muted nowrap" title={dateTime(f.first_seen)}>
                    {ago(f.first_seen)}
                  </td>
                  <td>
                    <StatusPill status={f.status} />
                    {f.resolution_reason && <div className="muted small">{f.resolution_reason}</div>}
                    {f.updated_by && <div className="muted small">by {f.updated_by}</div>}
                  </td>
                  <td className="nowrap">
                    {f.status === 'open' && (
                      <button className="small" onClick={() => update(f, { status: 'false_positive' })}>
                        False positive
                      </button>
                    )}
                    {f.status === 'false_positive' && (
                      <button className="small" onClick={() => update(f, { status: 'open' })}>
                        Reopen
                      </button>
                    )}{' '}
                    <button
                      className="small"
                      onClick={() => {
                        const note = prompt('Note for this finding', f.note ?? '');
                        if (note !== null) update(f, { note });
                      }}
                    >
                      Note
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {list.data?.items.length === 0 && <div className="empty">No findings match.</div>}
        </div>
        {list.data && (
          <Pager total={list.data.total} limit={LIMIT} offset={offset} onOffset={(o) => setPage(String(o))} />
        )}
      </div>
    </>
  );
}

function Details({ f }: { f: Finding }) {
  const d = f.details as Record<string, unknown>;
  if (f.kind === 'owner_mismatch') {
    const authors = (d.cname_authors as string[] | undefined) ?? [];
    return (
      <span>
        CNAME → <code>{String(d.pages_target)}</code>, repo owner <code>{String(d.repo_owner)}</code>
        {authors.length > 0 && <span className="muted"> · committers: {authors.join(', ')}</span>}
      </span>
    );
  }
  if (f.kind === 'takeover_possible') {
    return (
      <span>
        Pages answers “no site here”{d.pages_target ? <> for <code>{String(d.pages_target)}</code></> : null}
      </span>
    );
  }
  const chain = (d.cname_chain as string[] | undefined) ?? [];
  return (
    <span>
      <code>{String(d.rcode)}</code>
      {chain.length > 0 && <> via {chain.join(' → ')}</>}
    </span>
  );
}

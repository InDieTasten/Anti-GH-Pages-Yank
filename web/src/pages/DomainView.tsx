import { useState } from 'react';
import { api, usePoll, type DomainDetail } from '../api';
import { ago, dateTime } from '../format';
import { ErrorBanner, GithubRepoLink, KindPill, Link, Pill, StatePill, StatusPill } from '../ui';
import { PagesSite } from './Domains';

export function DomainView({ name }: { name: string }) {
  const detail = usePoll<DomainDetail>(`/api/domains/${encodeURIComponent(name)}`, 10000);
  const [msg, setMsg] = useState<string | null>(null);
  const d = detail.data;

  const recheck = async () => {
    try {
      await api.post(`/api/domains/${encodeURIComponent(name)}/recheck`);
      setMsg('Re-check queued.');
    } catch (e) {
      setMsg((e as Error).message);
    }
  };

  return (
    <>
      <div className="page-head">
        <Link to="/domains" className="muted">
          Domains
        </Link>
        <span className="muted">/</span>
        <h1>{name}</h1>
        {d && <StatePill state={d.domain.state} />}
        {d && <PagesSite d={d.domain} />}
        <span className="spacer" />
        {msg && <span className="muted small">{msg}</span>}
        <button onClick={recheck}>Re-check now</button>
      </div>
      <ErrorBanner error={detail.error} />
      {d && (
        <>
          <div className="card">
            <dl className="kv">
              <dt>Pages target</dt>
              <dd className="mono">{d.domain.pages_target ?? '–'}</dd>
              <dt>First seen</dt>
              <dd>{dateTime(d.domain.first_seen)}</dd>
              <dt>Last resolved</dt>
              <dd>{dateTime(d.domain.last_resolved_at)}</dd>
              <dt>Last Pages check</dt>
              <dd>{dateTime(d.domain.last_pages_check_at)}</dd>
              <dt>Live site</dt>
              <dd>
                <a href={`http://${name}/`} target="_blank" rel="noreferrer noopener nofollow">
                  http://{name}/
                </a>
              </dd>
            </dl>
          </div>

          <div className="card">
            <div className="card-head">
              <h2>Findings</h2>
            </div>
            {d.findings.length === 0 ? (
              <div className="empty">No findings for this domain.</div>
            ) : (
              <table>
                <thead>
                  <tr>
                    <th>Kind</th>
                    <th>Claimed by</th>
                    <th>Status</th>
                    <th>First seen</th>
                    <th>Last seen</th>
                  </tr>
                </thead>
                <tbody>
                  {d.findings.map((f) => (
                    <tr key={f.id}>
                      <td>
                        <KindPill kind={f.kind} />
                      </td>
                      <td>
                        <GithubRepoLink repo={f.repo} path={f.path} />
                      </td>
                      <td>
                        <StatusPill status={f.status} />
                        {f.resolution_reason && <div className="muted small">{f.resolution_reason}</div>}
                      </td>
                      <td className="muted">{dateTime(f.first_seen)}</td>
                      <td className="muted">{ago(f.last_seen)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>

          <div className="card">
            <div className="card-head">
              <h2>CNAME files claiming this domain</h2>
            </div>
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th>Repository</th>
                    <th>Content</th>
                    <th>Committers</th>
                    <th>State</th>
                    <th>Fetched</th>
                  </tr>
                </thead>
                <tbody>
                  {d.files.map((f) => (
                    <tr key={f.id}>
                      <td>
                        <GithubRepoLink repo={f.repo} path={f.path} />
                        {f.repo_is_fork && <span className="muted small"> (fork)</span>}
                      </td>
                      <td>
                        <pre className="raw mono">{f.raw_content ?? '–'}</pre>
                        {f.content_error && <div className="muted small">{f.content_error}</div>}
                      </td>
                      <td className="small">
                        {f.author_logins === null ? (
                          <span className="muted">not checked</span>
                        ) : f.author_logins.length ? (
                          f.author_logins.join(', ')
                        ) : (
                          <span className="muted">none found</span>
                        )}
                      </td>
                      <td>
                        {f.repo_deleted_at ? (
                          <Pill tone="neutral">Repo deleted</Pill>
                        ) : f.removed_at ? (
                          <Pill tone="neutral">File removed</Pill>
                        ) : (
                          <Pill tone="good">Present</Pill>
                        )}
                      </td>
                      <td className="muted nowrap">{ago(f.fetched_at)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>

          <div className="grid two">
            <div className="card">
              <div className="card-head">
                <h2>DNS history</h2>
                <span className="muted small">a row per change</span>
              </div>
              <div className="table-wrap">
                <table>
                  <thead>
                    <tr>
                      <th>Seen</th>
                      <th>Answer</th>
                      <th>CNAME chain</th>
                      <th>Addresses</th>
                    </tr>
                  </thead>
                  <tbody>
                    {d.observations.map((o, i) => (
                      <tr key={i}>
                        <td className="small nowrap">
                          {dateTime(o.observed_at)}
                          <div className="muted">until {ago(o.last_seen)}</div>
                        </td>
                        <td className="mono">
                          {o.rcode}
                          {o.final_rcode && o.final_rcode !== 'NOERROR' && o.cname_chain.length > 0 && (
                            <div className="muted">end: {o.final_rcode}</div>
                          )}
                          {o.error && <div className="muted small">{o.error}</div>}
                        </td>
                        <td className="mono small">{o.cname_chain.join(' → ') || '–'}</td>
                        <td className="mono small">{o.addrs.join(', ') || '–'}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
                {d.observations.length === 0 && <div className="empty">Not resolved yet.</div>}
              </div>
            </div>
            <div className="card">
              <div className="card-head">
                <h2>GitHub Pages checks</h2>
              </div>
              <div className="table-wrap">
                <table>
                  <thead>
                    <tr>
                      <th>Seen</th>
                      <th>HTTP</th>
                      <th>Result</th>
                    </tr>
                  </thead>
                  <tbody>
                    {d.pages_checks.map((c, i) => (
                      <tr key={i}>
                        <td className="small nowrap">
                          {dateTime(c.checked_at)}
                          <div className="muted">until {ago(c.last_seen)}</div>
                        </td>
                        <td className="mono">
                          {c.http_status ?? '–'}
                          {c.server && <div className="muted small">{c.server}</div>}
                        </td>
                        <td>
                          {c.error ? (
                            <span className="small muted">{c.error}</span>
                          ) : c.pages_404 ? (
                            <Pill tone="critical">Unclaimed</Pill>
                          ) : (
                            <Pill tone="good">Served</Pill>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
                {d.pages_checks.length === 0 && <div className="empty">No Pages checks (only for domains on Pages).</div>}
              </div>
            </div>
          </div>
        </>
      )}
    </>
  );
}

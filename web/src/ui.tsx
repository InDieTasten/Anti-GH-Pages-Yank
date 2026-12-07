// Router (history API, no dependency) and shared presentational pieces.
import { useEffect, useState, type ReactNode } from 'react';
import { KIND_LABEL, STATE_LABEL } from './format';

export function navigate(to: string) {
  if (to === location.pathname + location.search) return;
  history.pushState(null, '', to);
  window.dispatchEvent(new PopStateEvent('popstate'));
}

export function useLocation(): URL {
  const [href, setHref] = useState(location.href);
  useEffect(() => {
    const on = () => setHref(location.href);
    window.addEventListener('popstate', on);
    return () => window.removeEventListener('popstate', on);
  }, []);
  return new URL(href);
}

/** Query-string state: survives reloads and makes filtered views linkable. */
export function useQueryParam(name: string, fallback = ''): [string, (v: string) => void] {
  const url = useLocation();
  const value = url.searchParams.get(name) ?? fallback;
  const set = (v: string) => {
    const u = new URL(location.href);
    if (v && v !== fallback) u.searchParams.set(name, v);
    else u.searchParams.delete(name);
    if (name !== 'page') u.searchParams.delete('page');
    history.replaceState(null, '', u.pathname + u.search);
    window.dispatchEvent(new PopStateEvent('popstate'));
  };
  return [value, set];
}

export function Link({ to, children, className }: { to: string; children: ReactNode; className?: string }) {
  return (
    <a
      href={to}
      className={className}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
        e.preventDefault();
        navigate(to);
      }}
    >
      {children}
    </a>
  );
}

type Tone = 'critical' | 'serious' | 'warning' | 'good' | 'neutral' | 'info';

export function Pill({ tone, children, title }: { tone: Tone; children: ReactNode; title?: string }) {
  return (
    <span className={`pill ${tone}`} title={title}>
      <span className="dot" aria-hidden />
      {children}
    </span>
  );
}

const KIND_TONE: Record<string, Tone> = {
  takeover_possible: 'critical',
  owner_mismatch: 'serious',
  dangling_dns: 'warning',
};

export function KindPill({ kind }: { kind: string }) {
  return <Pill tone={KIND_TONE[kind] ?? 'neutral'}>{KIND_LABEL[kind] ?? kind}</Pill>;
}

export function StatusPill({ status }: { status: string }) {
  if (status === 'open') return <Pill tone="critical">Open</Pill>;
  if (status === 'resolved') return <Pill tone="good">Resolved</Pill>;
  if (status === 'false_positive') return <Pill tone="neutral">False positive</Pill>;
  return <Pill tone="neutral">{status}</Pill>;
}

const STATE_TONE: Record<string, Tone> = {
  pages: 'info',
  external: 'neutral',
  nxdomain: 'warning',
  dangling_cname: 'warning',
  no_records: 'neutral',
  error: 'serious',
  unresolved: 'neutral',
};

export function StatePill({ state }: { state: string }) {
  return <Pill tone={STATE_TONE[state] ?? 'neutral'}>{STATE_LABEL[state] ?? state}</Pill>;
}

export function ErrorBanner({ error }: { error: string | null }) {
  if (!error) return null;
  return (
    <div className="banner error" role="alert">
      <span className="icon" aria-hidden>
        !
      </span>
      {error}
    </div>
  );
}

export function Pager({ total, limit, offset, onOffset }: { total: number; limit: number; offset: number; onOffset: (o: number) => void }) {
  if (total <= limit) return null;
  return (
    <div className="pager">
      <span className="muted small">
        {offset + 1}–{Math.min(total, offset + limit)} of {total.toLocaleString()}
      </span>
      <button className="small" disabled={offset === 0} onClick={() => onOffset(Math.max(0, offset - limit))}>
        Previous
      </button>
      <button className="small" disabled={offset + limit >= total} onClick={() => onOffset(offset + limit)}>
        Next
      </button>
    </div>
  );
}

export function GithubRepoLink({ repo, path }: { repo: string; path?: string }) {
  const href = path ? `https://github.com/${repo}/blob/HEAD/${path}` : `https://github.com/${repo}`;
  return (
    <a href={href} target="_blank" rel="noreferrer noopener">
      {repo}
      {path && path !== 'CNAME' ? <span className="muted">/{path}</span> : null}
    </a>
  );
}

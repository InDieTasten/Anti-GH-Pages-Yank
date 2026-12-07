// Typed client for the anti-yank JSON API (/api).
import { useCallback, useEffect, useRef, useState } from 'react';

export type FindingKind = 'owner_mismatch' | 'takeover_possible' | 'dangling_dns';
export type FindingStatus = 'open' | 'resolved' | 'false_positive';

export interface RateLimit {
  limit: number;
  remaining: number;
  reset: string;
  observed_at: string;
}

export interface Stats {
  cname_files: number;
  cname_files_live: number;
  repos: number;
  repos_deleted: number;
  domains: number;
  domains_by_state: Record<string, number>;
  findings: Record<FindingStatus, Partial<Record<FindingKind, number>>>;
  findings_daily: { day: string; opened: number; resolved: number }[];
  github_rate_limits: Record<string, RateLimit>;
  github_token: boolean;
  last_discover_sweep: string | null;
}

export interface Finding {
  id: number;
  kind: FindingKind;
  status: FindingStatus;
  details: Record<string, unknown>;
  first_seen: string;
  last_seen: string;
  resolved_at: string | null;
  resolution_reason: string | null;
  note: string | null;
  updated_by: string | null;
  domain: string;
  domain_state: string;
  pages_target: string | null;
  repo: string;
  repo_is_fork: boolean;
  path: string;
}

export interface Domain {
  id: number;
  name: string;
  state: string;
  pages_target: string | null;
  points_to_pages: boolean;
  pages_404: boolean | null;
  first_seen: string;
  last_resolved_at: string | null;
  last_pages_check_at: string | null;
  files: number;
  open_findings: number;
}

export interface Observation {
  observed_at: string;
  last_seen: string;
  rcode: string;
  cname_chain: string[];
  final_rcode: string | null;
  addrs: string[];
  pages_target: string | null;
  points_to_pages: boolean;
  error: string | null;
}

export interface PagesCheck {
  checked_at: string;
  last_seen: string;
  http_status: number | null;
  pages_404: boolean | null;
  server: string | null;
  error: string | null;
}

export interface CnameFile {
  id: number;
  path: string;
  repo: string;
  repo_owner: string;
  repo_is_fork: boolean;
  repo_deleted_at: string | null;
  repo_checked_at: string | null;
  raw_content: string | null;
  content_error: string | null;
  author_logins: string[] | null;
  first_seen: string;
  fetched_at: string | null;
  removed_at: string | null;
}

export interface DomainDetail {
  domain: Domain;
  observations: Observation[];
  pages_checks: PagesCheck[];
  files: CnameFile[];
  findings: Finding[];
}

export interface Control {
  kind: string;
  paused: boolean;
  rate_per_minute: number;
  concurrency: number;
  blocked_until: string | null;
  blocked_reason: string | null;
  updated_at: string;
  updated_by: string | null;
}

export interface QueueInfo {
  kind: string;
  control: Control | null;
  queued: number;
  due: number;
  running: number;
  failed: number;
  done: number;
  oldest_due: string | null;
  done_1h: number;
  failed_1h: number;
  avg_ms_1h: number;
  series: { minute: string; done: number; failed: number }[];
}

export interface Queues {
  queues: QueueInfo[];
  discover: {
    shards_total: number;
    shards_seen: number;
    shards_run: number;
    shards_saturated: number;
    files_seen_last_sweep: number;
    last_sweep_started: string | null;
    interval_hours: number;
  };
  github_rate_limits: Record<string, RateLimit>;
  github_token: boolean;
  workers_enabled: boolean;
}

export interface Job {
  id: number;
  kind: string;
  key: string;
  payload: Record<string, unknown>;
  status: 'queued' | 'running' | 'done' | 'failed';
  attempts: number;
  max_attempts: number;
  run_after: string;
  locked_at: string | null;
  last_error: string | null;
  duration_ms: number | null;
  created_at: string;
  finished_at: string | null;
}

export interface PageOf<T> {
  total: number;
  items: T[];
}

export class ApiError extends Error {}

async function request<T>(method: string, url: string, body?: unknown): Promise<T> {
  const res = await fetch(url, {
    method,
    headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  let json: unknown = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    // e.g. the auth proxy's HTML login page after a session expired
  }
  if (!res.ok) {
    const msg = (json as { error?: string } | null)?.error ?? `${res.status} ${res.statusText}`;
    throw new ApiError(msg);
  }
  if (json === null && text) throw new ApiError('unexpected response (session expired? reload the page)');
  return json as T;
}

export const api = {
  get: <T,>(url: string) => request<T>('GET', url),
  post: <T,>(url: string, body?: unknown) => request<T>('POST', url, body ?? {}),
  patch: <T,>(url: string, body: unknown) => request<T>('PATCH', url, body),
};

export function qs(params: Record<string, string | number | undefined | null>): string {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== null && v !== '') p.set(k, String(v));
  const s = p.toString();
  return s ? `?${s}` : '';
}

/** Fetch `url`, re-fetch every `intervalMs` (0 = never) and whenever the url changes.
 *  The previous data stays while a refetch runs, so views keep their frame instead of flashing. */
export function usePoll<T>(url: string, intervalMs = 0) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const seq = useRef(0);

  const load = useCallback(async () => {
    const mine = ++seq.current;
    setLoading(true);
    try {
      const d = await api.get<T>(url);
      if (mine === seq.current) {
        setData(d);
        setError(null);
      }
    } catch (e) {
      if (mine === seq.current) setError((e as Error).message);
    } finally {
      if (mine === seq.current) setLoading(false);
    }
  }, [url]);

  useEffect(() => {
    load();
    if (!intervalMs) return;
    const t = setInterval(() => {
      if (!document.hidden) load();
    }, intervalMs);
    return () => clearInterval(t);
  }, [load, intervalMs]);

  return { data, error, loading, reload: load };
}

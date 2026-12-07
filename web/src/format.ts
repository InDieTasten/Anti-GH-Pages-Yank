// Formatting helpers shared by the views.

const compact = new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 });
const full = new Intl.NumberFormat('en');

/** 1,284 / 12.9K / 4.2M */
export function num(n: number | null | undefined): string {
  if (n === null || n === undefined) return '–';
  return Math.abs(n) < 10_000 ? full.format(n) : compact.format(n);
}

export function fullNum(n: number): string {
  return full.format(n);
}

/** "3m ago", "in 2h", "5d ago" */
export function ago(iso: string | null | undefined): string {
  if (!iso) return 'never';
  const s = Math.round((Date.now() - new Date(iso).getTime()) / 1000);
  const abs = Math.abs(s);
  const v =
    abs < 60 ? `${abs}s` : abs < 3600 ? `${Math.round(abs / 60)}m` : abs < 86400 ? `${Math.round(abs / 3600)}h` : `${Math.round(abs / 86400)}d`;
  return s >= 0 ? `${v} ago` : `in ${v}`;
}

export function dateTime(iso: string | null | undefined): string {
  if (!iso) return '–';
  return new Date(iso).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

export function shortDate(iso: string): string {
  return new Date(iso).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

export function clock(iso: string): string {
  return new Date(iso).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
}

export const KIND_LABEL: Record<string, string> = {
  takeover_possible: 'Takeover possible',
  owner_mismatch: 'Owner mismatch',
  dangling_dns: 'Dangling DNS',
};

export const KIND_HELP: Record<string, string> = {
  takeover_possible: 'Points to GitHub Pages, but no repository serves it: anyone can claim the domain.',
  owner_mismatch: "The CNAME points at another user's Pages site than the repository that claims the domain.",
  dangling_dns: 'The domain, or the end of its CNAME chain, does not exist (NXDOMAIN).',
};

export const STATE_LABEL: Record<string, string> = {
  pages: 'GitHub Pages',
  external: 'Elsewhere',
  nxdomain: 'NXDOMAIN',
  dangling_cname: 'Dangling CNAME',
  no_records: 'No records',
  error: 'Lookup error',
  unresolved: 'Not resolved yet',
};

export const QUEUE_LABEL: Record<string, string> = {
  discover: 'Discover',
  fetch_cname: 'Fetch CNAME',
  resolve_dns: 'Resolve DNS',
  check_pages: 'Check Pages',
  check_repo: 'Check repo',
};

export const QUEUE_HELP: Record<string, string> = {
  discover: 'GitHub code search for CNAME files, one page per job',
  fetch_cname: 'Download each CNAME file and extract its domain',
  resolve_dns: 'Follow the CNAME chain and A/AAAA records',
  check_pages: 'Ask GitHub Pages whether a site serves the domain',
  check_repo: 'Repo still exists? Fork? Who committed the CNAME?',
};

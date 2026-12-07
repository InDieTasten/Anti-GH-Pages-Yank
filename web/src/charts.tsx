// Small SVG charts following the dataviz specs: 2px lines, hairline grid, one axis, legend for >= 2 series plus
// selective direct end labels, crosshair tooltip on lines, per-mark tooltip on bars, a table view for every chart.
import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { fullNum, num } from './format';

function useWidth<T extends HTMLElement>(): [React.RefObject<T | null>, number] {
  const ref = useRef<T>(null);
  const [w, setW] = useState(600);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(([e]) => setW(Math.max(120, Math.floor(e.contentRect.width))));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  return [ref, w];
}

/** Clean ticks: 0 .. max in 1/2/5 steps. */
function niceTicks(max: number, count = 4): number[] {
  if (max <= 0) return [0, 1];
  const raw = max / count;
  const mag = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 5, 10].map((m) => m * mag).find((s) => s >= raw) ?? raw;
  const top = Math.ceil(max / step) * step;
  const ticks = [];
  for (let v = 0; v <= top + step / 2; v += step) ticks.push(Math.round(v));
  return ticks;
}

interface Tip {
  x: number;
  y: number;
  content: ReactNode;
}

function Tooltip({ tip, width }: { tip: Tip | null; width: number }) {
  if (!tip) return null;
  const left = tip.x > width - 180 ? tip.x - 12 : tip.x + 12;
  const transform = tip.x > width - 180 ? 'translateX(-100%)' : undefined;
  return (
    <div className="tooltip" style={{ left, top: tip.y, transform }} role="status">
      {tip.content}
    </div>
  );
}

export interface Series {
  name: string;
  color: string; // a CSS var, e.g. var(--series-1)
  values: number[];
}

/** Line chart over categorical x labels (days). */
export function LineChart({
  labels,
  series,
  height = 220,
  formatLabel,
  ariaLabel,
}: {
  labels: string[];
  series: Series[];
  height?: number;
  formatLabel: (l: string) => string;
  ariaLabel: string;
}) {
  const [ref, width] = useWidth<HTMLDivElement>();
  const [hover, setHover] = useState<number | null>(null);
  const [showTable, setShowTable] = useState(false);
  const m = { top: 10, right: 44, bottom: 24, left: 36 };
  const iw = width - m.left - m.right;
  const ih = height - m.top - m.bottom;
  const max = Math.max(1, ...series.flatMap((s) => s.values));
  const ticks = niceTicks(max);
  const top = ticks[ticks.length - 1];
  const n = labels.length;
  const x = (i: number) => m.left + (n <= 1 ? iw / 2 : (i / (n - 1)) * iw);
  const y = (v: number) => m.top + ih - (v / top) * ih;
  const every = Math.max(1, Math.ceil(n / Math.max(2, Math.floor(iw / 70))));

  // direct end labels only when they don't collide (the legend carries identity otherwise)
  const ends = series.map((s) => y(s.values[n - 1] ?? 0));
  const labelEnds = ends.every((a, i) => ends.every((b, j) => i === j || Math.abs(a - b) >= 14));

  const onMove = (e: React.PointerEvent<SVGRectElement>) => {
    const r = (e.currentTarget.ownerSVGElement as SVGSVGElement).getBoundingClientRect();
    const px = e.clientX - r.left;
    const i = Math.round(((px - m.left) / iw) * (n - 1));
    setHover(Math.min(n - 1, Math.max(0, i)));
  };

  const tip: Tip | null =
    hover === null
      ? null
      : {
          x: x(hover),
          y: m.top,
          content: (
            <>
              <div className="t-title">{formatLabel(labels[hover])}</div>
              {series.map((s) => (
                <div className="t-row" key={s.name}>
                  <span className="t-key" style={{ background: s.color }} />
                  <strong>{fullNum(s.values[hover] ?? 0)}</strong>
                  <span className="muted">{s.name}</span>
                </div>
              ))}
            </>
          ),
        };

  return (
    <div>
      <div className="legend">
        {series.map((s) => (
          <span className="key" key={s.name}>
            <span className="line" style={{ background: s.color }} />
            {s.name}
          </span>
        ))}
        <span style={{ flex: 1 }} />
        <button className="small" onClick={() => setShowTable((v) => !v)} aria-pressed={showTable}>
          {showTable ? 'Chart' : 'Table'}
        </button>
      </div>
      {showTable ? (
        <DataTable
          head={['Day', ...series.map((s) => s.name)]}
          rows={labels.map((l, i) => [formatLabel(l), ...series.map((s) => fullNum(s.values[i] ?? 0))])}
        />
      ) : (
        <div className="chart" ref={ref}>
          <svg width={width} height={height} role="img" aria-label={ariaLabel}>
            {ticks.map((t) => (
              <g key={t}>
                <line x1={m.left} x2={m.left + iw} y1={y(t)} y2={y(t)} stroke={t === 0 ? 'var(--axis)' : 'var(--grid)'} />
                <text className="axis-text" x={m.left - 8} y={y(t)} dy="0.32em" textAnchor="end">
                  {num(t)}
                </text>
              </g>
            ))}
            {labels.map((l, i) =>
              i % every === 0 || i === n - 1 ? (
                <text key={l} className="axis-text" x={x(i)} y={height - 6} textAnchor="middle">
                  {formatLabel(l)}
                </text>
              ) : null,
            )}
            {series.map((s) => (
              <path
                key={s.name}
                d={s.values.map((v, i) => `${i ? 'L' : 'M'}${x(i)},${y(v)}`).join('')}
                fill="none"
                stroke={s.color}
                strokeWidth={2}
                strokeLinejoin="round"
                strokeLinecap="round"
              />
            ))}
            {series.map((s, si) => (
              <g key={s.name}>
                <circle cx={x(n - 1)} cy={ends[si]} r={4} fill={s.color} stroke="var(--surface-1)" strokeWidth={2} />
                {labelEnds && (
                  <text className="label-text" x={x(n - 1) + 8} y={ends[si]} dy="0.32em">
                    {num(s.values[n - 1] ?? 0)}
                  </text>
                )}
              </g>
            ))}
            {hover !== null && (
              <g>
                <line x1={x(hover)} x2={x(hover)} y1={m.top} y2={m.top + ih} stroke="var(--axis)" />
                {series.map((s) => (
                  <circle
                    key={s.name}
                    cx={x(hover)}
                    cy={y(s.values[hover] ?? 0)}
                    r={4}
                    fill={s.color}
                    stroke="var(--surface-1)"
                    strokeWidth={2}
                  />
                ))}
              </g>
            )}
            <rect
              x={m.left}
              y={m.top}
              width={iw}
              height={ih}
              fill="transparent"
              onPointerMove={onMove}
              onPointerLeave={() => setHover(null)}
            />
          </svg>
          <Tooltip tip={tip} width={width} />
        </div>
      )}
    </div>
  );
}

/** Columns per minute over the last hour (single series: done; failures in the tooltip). */
export function ThroughputColumns({
  points,
  height = 56,
  ariaLabel,
}: {
  points: { minute: string; done: number; failed: number }[];
  height?: number;
  ariaLabel: string;
}) {
  const [ref, width] = useWidth<HTMLDivElement>();
  const [hover, setHover] = useState<number | null>(null);
  // a full 60-minute frame, zero-filled
  const now = Math.floor(Date.now() / 60000) * 60000;
  const byMinute = new Map(points.map((p) => [new Date(p.minute).getTime(), p]));
  const slots = Array.from({ length: 60 }, (_, i) => {
    const t = now - (59 - i) * 60000;
    const p = byMinute.get(t);
    return { t, done: p?.done ?? 0, failed: p?.failed ?? 0 };
  });
  const max = Math.max(1, ...slots.map((s) => s.done + s.failed));
  const band = width / 60;
  const bw = Math.max(1, Math.min(24, band - 2)); // 2px surface gap between columns
  const top = 14;
  const ih = height - top;
  const peak = slots.reduce((a, s, i) => (s.done > slots[a].done ? i : a), 0);
  const fmt = (t: number) => new Date(t).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });

  return (
    <div className="chart" ref={ref} onPointerLeave={() => setHover(null)}>
      <svg width={width} height={height} role="img" aria-label={ariaLabel}>
        <line x1={0} x2={width} y1={height - 0.5} y2={height - 0.5} stroke="var(--axis)" />
        {slots.map((s, i) => {
          const h = (s.done / max) * ih;
          const x = i * band + (band - bw) / 2;
          const r = Math.min(bw / 2, 4, h);
          return (
            <g key={s.t}>
              {s.done > 0 && (
                <path
                  d={`M${x},${height} V${height - h + r} Q${x},${height - h} ${x + r},${height - h} H${x + bw - r} Q${x + bw},${height - h} ${x + bw},${height - h + r} V${height} Z`}
                  fill="var(--series-1)"
                  opacity={hover === null || hover === i ? 1 : 0.55}
                />
              )}
              {s.failed > 0 && <rect x={x} y={height - 2} width={bw} height={2} fill="var(--critical)" />}
              <rect
                x={i * band}
                y={0}
                width={band}
                height={height}
                fill="transparent"
                onPointerEnter={() => setHover(i)}
              />
            </g>
          );
        })}
        {slots[peak].done > 0 && (
          <text
            className="label-text"
            x={Math.min(width - 4, Math.max(4, peak * band + band / 2))}
            y={height - (slots[peak].done / max) * ih - 4}
            textAnchor={peak > 50 ? 'end' : peak < 10 ? 'start' : 'middle'}
          >
            {num(slots[peak].done)}
          </text>
        )}
      </svg>
      <Tooltip
        width={width}
        tip={
          hover === null
            ? null
            : {
                x: hover * band + band / 2,
                y: -8,
                content: (
                  <>
                    <div className="t-title">{fmt(slots[hover].t)}</div>
                    <div className="t-row">
                      <span className="t-key" style={{ background: 'var(--series-1)' }} />
                      <strong>{fullNum(slots[hover].done)}</strong> <span className="muted">done</span>
                    </div>
                    {slots[hover].failed > 0 && (
                      <div className="t-row">
                        <span className="t-key" style={{ background: 'var(--critical)' }} />
                        <strong>{fullNum(slots[hover].failed)}</strong> <span className="muted">failed</span>
                      </div>
                    )}
                  </>
                ),
              }
        }
      />
    </div>
  );
}

/** Horizontal bars, value at the tip (single series: magnitude). */
export function BarList({ rows, onSelect }: { rows: { label: string; value: number; key: string }[]; onSelect?: (key: string) => void }) {
  const max = Math.max(1, ...rows.map((r) => r.value));
  return (
    <div className="barlist">
      {rows.map((r) => (
        <div key={r.key} style={{ display: 'contents' }}>
          <div className="bl-label">
            {onSelect ? (
              <a
                href="#"
                onClick={(e) => {
                  e.preventDefault();
                  onSelect(r.key);
                }}
              >
                {r.label}
              </a>
            ) : (
              r.label
            )}
          </div>
          <div className="bl-track" title={`${r.label}: ${fullNum(r.value)}`}>
            <div className="bl-bar" style={{ width: `calc(${(r.value / max) * 100}% - 48px)` }} />
            <span className="bl-value">{num(r.value)}</span>
          </div>
        </div>
      ))}
    </div>
  );
}

export function DataTable({ head, rows }: { head: string[]; rows: (string | number)[][] }) {
  return (
    <div className="table-wrap" style={{ maxHeight: 260, overflowY: 'auto' }}>
      <table>
        <thead>
          <tr>
            {head.map((h, i) => (
              <th key={h} className={i ? 'num' : undefined}>
                {h}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((r, i) => (
            <tr key={i}>
              {r.map((c, j) => (
                <td key={j} className={j ? 'num' : undefined}>
                  {c}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

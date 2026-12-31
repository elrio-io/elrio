// A step's memory and CPU over time, drawn as our own SVG (design D6),
// with the memory the step asked for marked. Memory in use is the main
// line; memory with file cache, which Linux frees when the step needs the
// room, is a fainter one when it is higher. The values beside and below
// each chart are text of the page, since the drawing stretches to fit.
import { type ReactNode, useState } from "react";
import type { Readings } from "../api/client";
import { cx } from "../lib/cx";
import { duration, megabytes } from "../lib/format";

const W = 600;
const H = 120;

type Point = [number, number];

/** The top of an axis: a round number at or above `n`, whose half is round
 * too. */
function roundUp(n: number): number {
  const ten = 10 ** Math.floor(Math.log10(n));
  const step = [1, 1.2, 1.6, 2, 2.4, 3, 4, 5, 6, 8, 10].find((s) => s * ten >= n * 0.9999) ?? 10;
  return step * ten;
}

/** A chart with its axes. Pointing at it reads off the values there. */
function Plot({
  label,
  field,
  height,
  points,
  maxX,
  maxY,
  value,
  read,
  children,
}: {
  label: string;
  field: string;
  /** Tailwind's class for its height. */
  height: string;
  /** What a pointer reads: the nearest of these. */
  points: Point[];
  maxX: number;
  maxY: number;
  /** A value of the upright axis, in words. */
  value: (y: number) => string;
  read: (p: Point) => string;
  children: ReactNode;
}) {
  const [here, setHere] = useState<number>();
  const near = here === undefined ? undefined : points.reduce<Point | undefined>((a, p) => (!a || Math.abs(p[0] - here) < Math.abs(a[0] - here) ? p : a), undefined);
  return (
    <div className="flex gap-2 text-xs text-muted">
      <div data-field={`${field}-values`} className={cx("flex w-20 shrink-0 flex-col justify-between text-right tabular-nums", height)}>
        {[maxY, maxY / 2, 0].map((y) => (
          <span key={y}>{value(y)}</span>
        ))}
      </div>
      <div className="grid min-w-0 flex-1 gap-1">
        <svg
          viewBox={`0 0 ${W} ${H}`}
          className={cx("w-full rounded border border-line bg-subtle", height)}
          role="img"
          aria-label={label}
          data-field={field}
          data-points={points.length}
          preserveAspectRatio="none"
          onPointerMove={(e) => {
            const box = e.currentTarget.getBoundingClientRect();
            setHere(((e.clientX - box.left) / box.width) * maxX);
          }}
          onPointerLeave={() => setHere(undefined)}
        >
          <line x1={0} x2={W} y1={H / 2} y2={H / 2} stroke="var(--color-line)" vectorEffect="non-scaling-stroke" />
          {children}
          {near && (
            <line
              x1={(near[0] / maxX) * W}
              x2={(near[0] / maxX) * W}
              y1={0}
              y2={H}
              stroke="var(--color-muted)"
              vectorEffect="non-scaling-stroke"
            />
          )}
        </svg>
        <div data-field={`${field}-times`} className="flex justify-between tabular-nums">
          <span>0s</span>
          <span data-field={`${field}-reading`} className="text-ink">
            {near ? `${duration(near[0])}: ${read(near)}` : ""}
          </span>
          <span>{duration(maxX)}</span>
        </div>
      </div>
    </div>
  );
}

function path(points: Point[], maxX: number, maxY: number): string {
  return points
    .map(([x, y], i) => {
      const px = maxX ? (x / maxX) * W : 0;
      const py = H - (maxY ? (y / maxY) * H : 0);
      return `${i ? "L" : "M"}${px.toFixed(1)},${py.toFixed(1)}`;
    })
    .join(" ");
}

/** At most `n` points, keeping the largest in each bucket so peaks show. */
function thin(points: Point[], n: number): Point[] {
  if (points.length <= n) return points;
  const size = points.length / n;
  const out: Point[] = [];
  for (let i = 0; i < n; i++) {
    const bucket = points.slice(Math.floor(i * size), Math.floor((i + 1) * size));
    const top = bucket.reduce((a, b) => (b[1] > a[1] ? b : a), bucket[0] ?? [0, 0]);
    out.push(top);
  }
  return out;
}

export function UsageChart({ data }: { data: Readings }) {
  // The last machine's: time starts again on each that ran the step.
  let from = 0;
  data.readings.forEach((r, i) => {
    if (i > 0 && r.reading.elapsed_ms < data.readings[i - 1]!.reading.elapsed_ms) from = i;
  });
  const rs = data.readings.slice(from);
  if (rs.length === 0) return <p className="text-sm text-muted">No readings yet.</p>;
  const MB = 1 << 20;
  const series = (pick: (r: (typeof rs)[number]["reading"]) => number | undefined) =>
    rs
      .map((r): Point | undefined => {
        const b = pick(r.reading);
        return b === undefined ? undefined : [r.reading.elapsed_ms, b / MB];
      })
      .filter((p): p is Point => p !== undefined);
  const withCache = series((r) => r.memory_bytes?.value ?? r.memory_peak_bytes?.value);
  // Readings from before 2026-12-06 have only the figure with file cache.
  const inUse = series((r) => r.memory_in_use_bytes?.value);
  const mem = inUse.length ? inUse : withCache;
  const cacheTop = Math.max(0, ...withCache.map((p) => p[1]));
  const cpu: Point[] = [];
  for (let i = 1; i < rs.length; i++) {
    const a = rs[i - 1]!;
    const b = rs[i]!;
    const du = (b.reading.cpu_usec?.value ?? 0) - (a.reading.cpu_usec?.value ?? 0);
    const dt = b.reading.elapsed_ms - a.reading.elapsed_ms;
    if (dt > 0) cpu.push([b.reading.elapsed_ms, du / (dt * 1000)]);
  }
  const maxX = Math.max(1, rs[rs.length - 1]!.reading.elapsed_ms);
  if (mem.length < 2 && cpu.length < 2) return <p className="text-muted">It ran too briefly to draw. elrio takes a reading every few seconds.</p>;
  const asked = data.requested?.memory_mb;
  const peak = Math.max(0, ...mem.map((p) => p[1]));
  const showCache = inUse.length > 0 && Math.round(cacheTop) > Math.round(peak);
  const maxMem = Math.max(peak, showCache ? cacheTop : 0, asked ?? 0);
  const topMem = roundUp(maxMem * 1.05 || 1);
  const topCpu = roundUp(Math.max(1, ...cpu.map((p) => p[1])));
  const memLabel = mem.length
    ? `${inUse.length ? "Memory in use" : "Memory"} over ${Math.round(maxX / 1000)} s: peak ${Math.round(peak).toLocaleString("en-GB")} MB${asked ? ` of ${asked.toLocaleString("en-GB")} MB asked for` : ""}${showCache ? `; up to ${Math.round(cacheTop).toLocaleString("en-GB")} MB with file cache, which is freed when the step needs it` : ""}`
    : "Memory was not measured while this step ran";
  return (
    <div className="grid gap-3">
      <figure>
        <figcaption className="mb-1 text-sm text-muted">{memLabel}</figcaption>
        <Plot
          label={memLabel}
          field="memory-chart"
          height="h-32"
          points={mem}
          maxX={maxX}
          maxY={topMem}
          value={megabytes}
          read={([, mb]) => megabytes(Math.round(mb))}
        >
          {asked !== undefined && (
            <line
              data-field="requested"
              x1={0}
              x2={W}
              y1={H - (asked / topMem) * H}
              y2={H - (asked / topMem) * H}
              stroke="var(--color-warn)"
              strokeDasharray="6 4"
              vectorEffect="non-scaling-stroke"
            />
          )}
          {showCache && (
            <path
              data-field="with-cache"
              d={path(thin(withCache, 300), maxX, topMem)}
              fill="none"
              stroke="var(--color-run)"
              strokeOpacity={0.35}
              strokeWidth={1.5}
              vectorEffect="non-scaling-stroke"
            />
          )}
          <path d={path(thin(mem, 300), maxX, topMem)} fill="none" stroke="var(--color-run)" strokeWidth={2} vectorEffect="non-scaling-stroke" />
        </Plot>
      </figure>
      <figure>
        <figcaption className="mb-1 text-sm text-muted">
          CPUs in use (peak {Math.max(0, ...cpu.map((p) => p[1])).toFixed(1)})
        </figcaption>
        <Plot
          label={`CPUs in use over ${Math.round(maxX / 1000)} s`}
          field="cpu-chart"
          height="h-24"
          points={cpu}
          maxX={maxX}
          maxY={topCpu}
          value={(n) => `${n.toLocaleString("en-GB", { maximumFractionDigits: 2 })}${n === topCpu ? (n === 1 ? " CPU" : " CPUs") : ""}`}
          read={([, n]) => `${n.toFixed(1)} CPUs`}
        >
          <path d={path(thin(cpu, 300), maxX, topCpu)} fill="none" stroke="var(--color-ok)" strokeWidth={2} vectorEffect="non-scaling-stroke" />
        </Plot>
      </figure>
    </div>
  );
}

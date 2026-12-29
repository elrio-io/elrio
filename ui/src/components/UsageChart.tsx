// A step's memory and CPU over time, drawn as our own SVG (design D6),
// with the memory the step asked for marked. Memory in use is the main
// line; memory with file cache, which Linux frees when the step needs the
// room, is a fainter one when it is higher.
import type { Readings } from "../api/client";

const W = 600;
const H = 120;
const PAD = 4;

function path(points: [number, number][], maxX: number, maxY: number): string {
  return points
    .map(([x, y], i) => {
      const px = PAD + (maxX ? (x / maxX) * (W - 2 * PAD) : 0);
      const py = H - PAD - (maxY ? (y / maxY) * (H - 2 * PAD) : 0);
      return `${i ? "L" : "M"}${px.toFixed(1)},${py.toFixed(1)}`;
    })
    .join(" ");
}

/** At most `n` points, keeping the largest in each bucket so peaks show. */
function thin(points: [number, number][], n: number): [number, number][] {
  if (points.length <= n) return points;
  const size = points.length / n;
  const out: [number, number][] = [];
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
      .map((r): [number, number] | undefined => {
        const b = pick(r.reading);
        return b === undefined ? undefined : [r.reading.elapsed_ms, b / MB];
      })
      .filter((p): p is [number, number] => p !== undefined);
  const withCache = series((r) => r.memory_bytes?.value ?? r.memory_peak_bytes?.value);
  // Readings from before 2026-12-06 have only the figure with file cache.
  const inUse = series((r) => r.memory_in_use_bytes?.value);
  const mem = inUse.length ? inUse : withCache;
  const cacheTop = Math.max(0, ...withCache.map((p) => p[1]));
  const cpu: [number, number][] = [];
  for (let i = 1; i < rs.length; i++) {
    const a = rs[i - 1]!;
    const b = rs[i]!;
    const du = (b.reading.cpu_usec?.value ?? 0) - (a.reading.cpu_usec?.value ?? 0);
    const dt = b.reading.elapsed_ms - a.reading.elapsed_ms;
    if (dt > 0) cpu.push([b.reading.elapsed_ms, du / (dt * 1000)]);
  }
  const maxX = rs[rs.length - 1]!.reading.elapsed_ms;
  const asked = data.requested?.memory_mb;
  const peak = Math.max(0, ...mem.map((p) => p[1]));
  const showCache = inUse.length > 0 && Math.round(cacheTop) > Math.round(peak);
  const maxMem = Math.max(peak, showCache ? cacheTop : 0, asked ?? 0) * 1.1 || 1;
  const maxCpu = Math.max(1, ...cpu.map((p) => p[1]));
  const memLabel = mem.length
    ? `${inUse.length ? "Memory in use" : "Memory"} over ${Math.round(maxX / 1000)} s: peak ${Math.round(peak).toLocaleString("en-GB")} MB${asked ? ` of ${asked.toLocaleString("en-GB")} MB asked for` : ""}${showCache ? `; up to ${Math.round(cacheTop).toLocaleString("en-GB")} MB with file cache, which is freed when the step needs it` : ""}`
    : "Memory was not measured while this step ran";
  return (
    <div className="grid gap-3">
      <figure>
        <figcaption className="mb-1 text-sm text-muted">{memLabel}</figcaption>
        <svg
          viewBox={`0 0 ${W} ${H}`}
          className="h-32 w-full rounded border border-line bg-subtle"
          role="img"
          aria-label={memLabel}
          data-field="memory-chart"
          data-points={mem.length}
          preserveAspectRatio="none"
        >
          {asked !== undefined && (
            <line
              data-field="requested"
              x1={PAD}
              x2={W - PAD}
              y1={H - PAD - (asked / maxMem) * (H - 2 * PAD)}
              y2={H - PAD - (asked / maxMem) * (H - 2 * PAD)}
              stroke="var(--color-warn)"
              strokeDasharray="6 4"
              vectorEffect="non-scaling-stroke"
            />
          )}
          {showCache && (
            <path
              data-field="with-cache"
              d={path(thin(withCache, 300), maxX, maxMem)}
              fill="none"
              stroke="var(--color-run)"
              strokeOpacity={0.35}
              strokeWidth={1.5}
              vectorEffect="non-scaling-stroke"
            />
          )}
          <path d={path(thin(mem, 300), maxX, maxMem)} fill="none" stroke="var(--color-run)" strokeWidth={2} vectorEffect="non-scaling-stroke" />
        </svg>
      </figure>
      <figure>
        <figcaption className="mb-1 text-sm text-muted">
          CPUs in use (peak {Math.max(0, ...cpu.map((p) => p[1])).toFixed(1)})
        </figcaption>
        <svg
          viewBox={`0 0 ${W} ${H}`}
          className="h-24 w-full rounded border border-line bg-subtle"
          role="img"
          aria-label={`CPUs in use over ${Math.round(maxX / 1000)} s`}
          data-field="cpu-chart"
          data-points={cpu.length}
          preserveAspectRatio="none"
        >
          <path d={path(thin(cpu, 300), maxX, maxCpu)} fill="none" stroke="var(--color-ok)" strokeWidth={2} vectorEffect="non-scaling-stroke" />
        </svg>
      </figure>
    </div>
  );
}

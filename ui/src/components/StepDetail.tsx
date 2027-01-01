// One step's details: its state, time, memory against what it asked for,
// a failure's reason with the end of its error output, its results and
// its log. Shown when a step that runs once is opened on a run's page, and
// at the top of a task's own page.
import { useEffect, useState } from "react";
import { Link } from "react-router";
import { fileAddress, readLog, runAddress, runName, stepPath, type Machine, type RunView, type StepView, type StreamReading } from "../api/client";
import { bytes, duration, failure, handBack, stateWord, toneOf } from "../lib/format";
import { Software } from "./Software";
import { Badge } from "./ui/Badge";

export type Reading = StreamReading["reading"];

const MiB = 1 << 20;

/** Memory as `600 MB of 1,000 MB`, against what the step asked for. */
export function memory(used: number | undefined, requestedMb: number | undefined): string {
  const usedMb = used === undefined ? "?" : Math.round(used / MiB).toLocaleString("en-GB");
  return requestedMb ? `${usedMb} MB of ${requestedMb.toLocaleString("en-GB")} MB` : `${usedMb} MB`;
}

/** ` (1,950 MB with file cache)` when the figure with file cache is higher
 * than memory in use, else nothing. */
export function withCache(inUse: number | undefined, cache: number | undefined): string {
  if (inUse === undefined || cache === undefined || Math.round(cache / MiB) <= Math.round(inUse / MiB)) return "";
  return ` (${Math.round(cache / MiB).toLocaleString("en-GB")} MB with file cache)`;
}

/** The newer of the reading in the run's answer and one from its stream, if
 * it is of the attempt under way. */
function latest(s: StepView, streamed?: Reading): Reading | undefined {
  const attempt = s.attempts[s.attempts.length - 1]?.id;
  const known = [streamed, s.reading].filter((r): r is Reading => r != null && r.attempt === attempt);
  return known.sort((a, b) => b.seq - a.seq)[0];
}

/** How long a step's command has run, or ran, by its machine's own
 * readings: without its wait for a machine. Nothing until it is measured. */
export function ranMs(s: StepView, now: number, streamed?: Reading): number | undefined {
  const a = s.attempts[s.attempts.length - 1];
  if (!a) return undefined;
  if (a.ended_ms != null || s.ended_ms != null) return a.usage?.wall_ms;
  // A reading of 0 ms: another machine took it over, and has yet to measure.
  const r = latest(s, streamed);
  if (!r || r.reading.elapsed_ms === 0) return undefined;
  return r.reading.elapsed_ms + Math.max(0, now - r.ts_ms);
}

/** Since when a step has waited for a machine: since it was asked for, or
 * since its last machine went away. */
export function waitingSince(s: StepView): number | undefined {
  return s.state === "queued" ? (s.waiting_since_ms ?? undefined) : undefined;
}

/** How long a step has run, or has waited while it waits for a machine. */
export function stepTime(s: StepView, now: number, streamed?: Reading): string {
  const since = waitingSince(s);
  const ms = since === undefined ? ranMs(s, now, streamed) : now - since;
  return ms === undefined ? "" : duration(ms);
}

export function peakMb(s: StepView): number | undefined {
  const u = s.attempts[s.attempts.length - 1]?.usage;
  // Usage from before 2026-12-06 has only the peak with file cache.
  const b = (u?.memory_in_use_peak_bytes ?? u?.memory_peak_bytes)?.value;
  return b === undefined ? undefined : Math.round(b / MiB);
}

/** The last lines of a failed step's error output. */
function ErrorTail({ run, step }: { run: string; step: string }) {
  const [lines, setLines] = useState<string[]>();
  useEffect(() => {
    const ac = new AbortController();
    let text = "";
    readLog(run, step, { stream: "stderr" }, (l) => {
      if (l.type === "output") text += l.text;
    }, ac.signal)
      .then(() => setLines(text.split("\n").filter(Boolean).slice(-10)))
      .catch(() => setLines([]));
    return () => ac.abort();
  }, [run, step]);
  if (!lines || lines.length === 0) return null;
  return (
    <div className="grid gap-1">
      <span className="text-xs text-muted">The end of its error output</span>
      <pre data-field="stderr" className="overflow-x-auto rounded-md bg-subtle p-3 font-mono text-xs whitespace-pre-wrap">
        {lines.join("\n")}
      </pre>
    </div>
  );
}

/** Says that an attempt ran under emulation, and what that costs. */
function emulated(m: Machine): string {
  const mac = m.os === "macos" && m.platform.endsWith("/arm64") ? " on an Apple Silicon Mac" : ` on ${m.platform}`;
  return `Ran under emulation${mac}: its image is built for ${m.image_platform ?? "another processor"}. Emulation is often 2 to 5 times slower, and now and then a tool fails.`;
}

export function StepDetail({
  run,
  s,
  reading,
  now,
  title,
  named = true,
  logLink = true,
  state = true,
  numbers = {},
}: {
  run: string;
  /** The numbers of the runs that its steps were reused from. */
  numbers?: RunView["numbers"];
  s: StepView;
  reading?: Reading;
  now: number;
  /** A name to show before the state, when the page does not say it. */
  title?: string;
  /** Carries the step's name for tests and links; off inside its own row. */
  named?: boolean;
  /** Off on the task's own page, which shows the log itself. */
  logLink?: boolean;
  /** Its state and time: off on the task's own page, whose top has them. */
  state?: boolean;
}) {
  const from = s.reused_from && { run_id: s.reused_from, number: numbers[s.reused_from] };
  const live = s.state === "running" ? latest(s, reading) : undefined;
  const usage = s.attempts[s.attempts.length - 1]?.usage;
  return (
    <div data-step={named ? s.name : undefined} className="grid gap-2">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 empty:hidden">
        {title && <span className="font-mono font-semibold">{title}</span>}
        {state && (
          <span data-field="state">
            <Badge tone={toneOf(s.state)}>{stateWord(s.state)}</Badge>
          </span>
        )}
        {from && (
          <span className="text-muted">
            {state ? "from" : "Reused from"}{" "}
            <Link to={`${runAddress(from)}/steps/${stepPath(s.name)}`} className="font-mono text-link">
              {runName(from)}
            </Link>
          </span>
        )}
        {state && <span className="text-muted">{stepTime(s, now, reading)}</span>}
        {logLink && (
          <Link to={`/runs/${run}/steps/${stepPath(s.name)}`} className="ml-auto text-link">
            {s.failure ? "Full log" : "Log"}
          </Link>
        )}
      </div>
      {live && (
        <span data-field="memory" className="text-ink-2">
          {(live.reading.memory_in_use_bytes ?? live.reading.memory_bytes)
            ? `memory ${memory((live.reading.memory_in_use_bytes ?? live.reading.memory_bytes)?.value, live.requested.memory_mb)}${withCache(live.reading.memory_in_use_bytes?.value, live.reading.memory_bytes?.value)}`
            : (live.reading.memory_in_use_peak_bytes ?? live.reading.memory_peak_bytes)
              ? `peak memory ${memory((live.reading.memory_in_use_peak_bytes ?? live.reading.memory_peak_bytes)?.value, live.requested.memory_mb)}`
              : // A plain process is measured only when it ends.
                `memory not measured yet${live.requested.memory_mb ? ` (asked for ${live.requested.memory_mb.toLocaleString("en-GB")} MB)` : ""}`}
        </span>
      )}
      {!live && (usage?.memory_in_use_peak_bytes ?? usage?.memory_peak_bytes) && (
        <span data-field="peak-memory" className="text-ink-2">
          Peak memory {memory((usage.memory_in_use_peak_bytes ?? usage.memory_peak_bytes)?.value, usage.requested.memory_mb)} asked for
          {withCache(usage.memory_in_use_peak_bytes?.value, usage.memory_peak_bytes?.value)}
        </span>
      )}
      {usage?.machine?.emulated && (
        <p data-field="emulated" className="text-warn-ink">
          {emulated(usage.machine)}
        </p>
      )}
      {s.attempts.some((a) => a.handed_back.length > 0) && (
        <ul data-field="handbacks" className="grid gap-1 text-ink-2">
          {s.attempts.flatMap((a) =>
            a.handed_back.map((h) => <li key={`${a.id}-${h.ts_ms}-${h.worker}`}>{handBack(h)}</li>),
          )}
        </ul>
      )}
      {s.failure && (
        <>
          <p data-field="reason" className="font-semibold text-bad-ink">
            {failure(s.failure)}
          </p>
          <ErrorTail run={run} step={s.name} />
        </>
      )}
      {s.outputs.length > 0 && (
        <ul className="flex flex-wrap gap-x-4 gap-y-1">
          <li className="text-muted">Results:</li>
          {s.outputs.map((o) => (
            <li key={o.name}>
              <Link to={fileAddress(o.digest, { run, step: s.name })} title={`Its output ${o.name}`} className="font-mono text-link">
                {o.file_name || o.name}
              </Link>{" "}
              <span className="text-muted">{o.deleted ? "deleted" : o.kind === "dir" ? "folder" : bytes(o.size)}</span>
            </li>
          ))}
        </ul>
      )}
      {s.program && (
        <p className="text-ink-2">
          <span className="text-muted">Software:</span> <Software program={s.program} />
        </p>
      )}
    </div>
  );
}

/** A step's time: the longest that one of its tasks ran. */
export function groupTime(list: StepView[], now: number, readings: Record<string, Reading>): string {
  const longest = Math.max(0, ...list.map((s) => ranMs(s, now, readings[s.name]) ?? 0));
  return longest > 0 ? duration(longest) : "–";
}

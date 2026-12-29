// One row per step, as a CI pipeline lists its jobs: its state, a
// progress bar, counts and time. A row opens to show what is inside it,
// such as the step's tasks; a step that did not run cannot be opened.
import type { ReactNode } from "react";
import type { Tone } from "../../lib/format";
import { cx } from "../../lib/cx";

export interface StepRow {
  name: string;
  /** Such as "once per row". */
  note?: ReactNode;
  tone: Tone;
  total: number;
  done: number;
  running?: number;
  failed?: number;
  /** Such as "93 done · 3 failed". */
  count: ReactNode;
  time?: ReactNode;
  open?: boolean;
  /** False for a step that did not run. */
  canOpen?: boolean;
  onToggle?: () => void;
  /** Shown under the row while it is open. */
  children?: ReactNode;
}

const ICON: Record<Tone, { mark: string; look: string; word: string }> = {
  ok: { mark: "✓", look: "bg-ok-soft text-ok-ink", word: "done" },
  run: { mark: "●", look: "bg-run-soft text-run-ink", word: "running" },
  bad: { mark: "✕", look: "bg-bad-soft text-bad-ink", word: "failed" },
  warn: { mark: "!", look: "bg-warn-soft text-warn-ink", word: "needs attention" },
  wait: { mark: "–", look: "bg-subtle text-muted", word: "waiting or not run" },
};

const COUNT: Record<Tone, string> = {
  ok: "text-ok-ink",
  run: "text-run-ink",
  bad: "text-bad-ink",
  warn: "text-warn-ink",
  wait: "text-muted",
};

export function StepRows({ rows, label }: { rows: StepRow[]; label: string }) {
  const pct = (n: number, total: number) => `${total ? (100 * n) / total : 0}%`;
  return (
    <ul data-component="StepRows" aria-label={label}>
      {rows.map((r) => {
        const icon = ICON[r.tone];
        return (
          <li key={r.name} data-step={r.name} data-tone={r.tone} className="border-b border-line last:border-b-0">
            <button
              type="button"
              aria-expanded={r.open ?? false}
              disabled={r.canOpen === false}
              onClick={r.onToggle}
              className="flex w-full flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3 text-left enabled:hover:bg-subtle disabled:cursor-default sm:flex-nowrap"
            >
              <span
                role="img"
                aria-label={icon.word}
                className={cx("flex size-5 shrink-0 items-center justify-center rounded-full text-xs font-bold", icon.look)}
              >
                {icon.mark}
              </span>
              <span className="grid min-w-0 flex-1 gap-0.5 sm:max-w-56">
                <span className="truncate font-mono font-semibold">{r.name}</span>
                {r.note && <span className="text-xs text-muted">{r.note}</span>}
              </span>
              <span
                role="progressbar"
                aria-label={`${r.name}: ${r.done} of ${r.total} done`}
                aria-valuemin={0}
                aria-valuemax={r.total}
                aria-valuenow={r.done}
                className="order-last flex h-2 w-full overflow-hidden rounded-full bg-wait sm:order-none sm:w-auto sm:flex-1"
              >
                <span className="bg-ok" style={{ width: pct(r.done, r.total) }} />
                <span className="bg-run" style={{ width: pct(r.running ?? 0, r.total) }} />
                <span className="bg-bad" style={{ width: pct(r.failed ?? 0, r.total) }} />
              </span>
              <span className={cx("font-semibold whitespace-nowrap sm:min-w-44", COUNT[r.tone])}>{r.count}</span>
              <span className="text-ink-2 tabular-nums sm:w-20 sm:text-right">{r.time}</span>
              <span aria-hidden="true" className="w-3 text-muted">
                {r.canOpen === false ? "" : r.open ? "▾" : "▸"}
              </span>
            </button>
            {r.open && r.children && <div className="border-t border-line bg-subtle px-4 py-3 sm:pl-13">{r.children}</div>}
          </li>
        );
      })}
    </ul>
  );
}

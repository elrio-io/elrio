// A state in words, with its dot: never colour alone.
import type { ReactNode } from "react";
import type { Tone } from "../../lib/format";
import { cx } from "../../lib/cx";

const LOOK: Record<Tone, { box: string; dot: string }> = {
  ok: { box: "border-ok-line bg-ok-soft text-ok-ink", dot: "bg-ok" },
  run: { box: "border-run-line bg-run-soft text-run-ink", dot: "bg-run" },
  bad: { box: "border-bad-line bg-bad-soft text-bad-ink", dot: "bg-bad" },
  warn: { box: "border-warn-line bg-warn-soft text-warn-ink", dot: "bg-warn" },
  wait: { box: "border-line-strong bg-subtle text-ink-2", dot: "bg-wait-line" },
};

export function Badge({ tone, children }: { tone: Tone; children: ReactNode }) {
  const look = LOOK[tone];
  return (
    <span
      data-component="Badge"
      className={cx("inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-xs font-semibold", look.box)}
    >
      <span aria-hidden="true" className={cx("size-1.5 rounded-full", look.dot)} />
      {children}
    </span>
  );
}

// A message across the page, such as the tasks that failed.
import type { ReactNode } from "react";
import type { Tone } from "../../lib/format";
import { cx } from "../../lib/cx";

const LOOK: Record<Exclude<Tone, "wait">, { box: string; head: string }> = {
  ok: { box: "border-ok-line", head: "bg-ok-soft text-ok-ink" },
  run: { box: "border-run-line", head: "bg-run-soft text-run-ink" },
  bad: { box: "border-bad-line", head: "bg-bad-soft text-bad-ink" },
  warn: { box: "border-warn-line", head: "bg-warn-soft text-warn-ink" },
};

export function Banner({
  tone,
  title,
  children,
}: {
  tone: Exclude<Tone, "wait">;
  title: ReactNode;
  children?: ReactNode;
}) {
  const look = LOOK[tone];
  return (
    <section
      data-component="Banner"
      role={tone === "bad" ? "alert" : "status"}
      className={cx("overflow-hidden rounded-lg border bg-surface", look.box)}
    >
      <div className={cx("flex items-center gap-2 px-4 py-2.5 font-semibold", look.head)}>
        <svg aria-hidden="true" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.6">
          <circle cx="8" cy="8" r="6.5" />
          <path d="M8 4.5v4M8 11v.5" />
        </svg>
        {title}
      </div>
      {children}
    </section>
  );
}

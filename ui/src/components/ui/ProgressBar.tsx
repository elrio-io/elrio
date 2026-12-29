// A thin bar of done, running and failed parts, with its words beside it.
export function ProgressBar({
  total,
  done,
  running = 0,
  failed = 0,
  label,
}: {
  total: number;
  done: number;
  running?: number;
  failed?: number;
  label: string;
}) {
  const pct = (n: number) => `${total ? (100 * n) / total : 0}%`;
  return (
    <div data-component="ProgressBar" className="grid gap-1">
      <div
        role="progressbar"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={total}
        aria-valuenow={done}
        className="flex h-1.5 overflow-hidden rounded-full bg-wait"
      >
        <span className="bg-ok" style={{ width: pct(done) }} />
        <span className="bg-run" style={{ width: pct(running) }} />
        <span className="bg-bad" style={{ width: pct(failed) }} />
      </div>
      <span className="text-xs text-ink-2">{label}</span>
    </div>
  );
}

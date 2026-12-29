// Filters that choose one of a few, such as "All 96 / Failed 3".
import { cx } from "../../lib/cx";

export interface Chip<T extends string> {
  value: T;
  label: string;
}

export function Chips<T extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: Chip<T>[];
  value: T;
  onChange: (v: T) => void;
}) {
  return (
    <div data-component="Chips" role="group" aria-label={label} className="flex flex-wrap gap-1.5">
      {options.map((o) => {
        const on = o.value === value;
        return (
          <button
            key={o.value}
            type="button"
            aria-pressed={on}
            onClick={() => onChange(o.value)}
            className={cx(
              "rounded-full border px-2.5 py-0.5 text-xs",
              on ? "border-accent bg-accent text-on-accent" : "border-line-strong bg-surface text-ink-2 hover:bg-subtle",
            )}
          >
            {o.label}
          </button>
        );
      })}
    </div>
  );
}

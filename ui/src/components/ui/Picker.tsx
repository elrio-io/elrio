// A small list to choose one thing from, for a toolbar: its first entry, such
// as "Any status", chooses nothing, and what is chosen stands out. Without
// that entry, something is always chosen, such as a version.
import { cx } from "../../lib/cx";

export interface Option {
  value: string;
  label: string;
}

export function Picker({
  label,
  none,
  options,
  value,
  onChange,
}: {
  /** What it chooses, for screen readers, such as "Status". */
  label: string;
  /** The entry that chooses nothing; left out, something is always chosen. */
  none?: string;
  options: Option[];
  value: string;
  onChange: (v: string) => void;
}) {
  // What an address asks for is shown, though nothing here offers it.
  const known = value === "" || options.some((o) => o.value === value);
  return (
    <select
      data-component="Picker"
      aria-label={label}
      value={value}
      onChange={(e) => onChange(e.target.value)}
      className={cx(
        "min-w-0 rounded-md border px-2 py-1.5 text-sm",
        none ? "max-w-29 2xl:max-w-40" : "max-w-60",
        value && none ? "border-accent bg-selected font-medium text-selected-ink" : "border-line-strong bg-surface text-ink",
      )}
    >
      {none && <option value="">{none}</option>}
      {!known && <option value={value}>{value}</option>}
      {options.map((o) => (
        <option key={o.value} value={o.value}>
          {o.label}
        </option>
      ))}
    </select>
  );
}

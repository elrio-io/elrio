// A label, a hint, the input, and its problems, each tied to the input for
// screen readers.
import type { ReactNode } from "react";

/** The look of a text input or a select inside a Field. */
export const inputClass =
  "min-w-0 rounded-md border border-line-strong bg-surface px-2 py-1.5 font-mono text-sm text-ink aria-invalid:border-bad";

/** The same, smaller, for an input in a table's row. */
export const cellInputClass =
  "min-w-0 rounded-md border border-line-strong bg-surface px-1.5 py-0.5 font-mono text-xs text-ink aria-invalid:border-warn";

export function Field({
  id,
  label,
  hint,
  problems = [],
  children,
  option,
}: {
  id: string;
  label: ReactNode;
  hint?: ReactNode;
  problems?: string[];
  children: ReactNode;
  /** Names the field for tests and links, such as `samplesheet`. */
  option?: string;
}) {
  return (
    <div data-component="Field" data-option={option} className="grid gap-1">
      <label htmlFor={id} className="font-mono font-semibold">
        {label}
      </label>
      {hint && (
        <p id={`${id}-hint`} className="text-xs text-muted">
          {hint}
        </p>
      )}
      {children}
      {problems.map((p) => (
        <p key={p} role="alert" className="text-sm wrap-anywhere text-bad-ink">
          {p}
        </p>
      ))}
    </div>
  );
}

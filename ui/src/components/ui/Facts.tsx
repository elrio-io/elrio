// What is known about one thing: a label and its value to a line.
import type { ReactNode } from "react";

export interface Fact {
  label: ReactNode;
  value: ReactNode;
  /** Names the value for the tests, as `data-field`. */
  field?: string;
}

export function Facts({ facts }: { facts: Fact[] }) {
  return (
    <dl data-component="Facts" className="grid gap-2 text-sm">
      {facts.map((f, i) => (
        <div key={i} className="flex gap-3">
          <dt className="w-24 shrink-0 wrap-anywhere text-muted">{f.label}</dt>
          <dd data-field={f.field} className="min-w-0 flex-1 wrap-anywhere text-ink">
            {f.value}
          </dd>
        </div>
      ))}
    </dl>
  );
}

// The filters a list is narrowed by, each taken off with a press, and one
// button for all of them.
import { Button } from "./Button";

export interface AppliedFilter {
  key: string;
  /** Such as "Status: failed". */
  label: string;
  remove: () => void;
}

export function Applied({ filters, onClear }: { filters: AppliedFilter[]; onClear: () => void }) {
  if (filters.length === 0) return null;
  return (
    <div data-component="Applied" role="group" aria-label="Filters in use" className="flex flex-wrap items-center gap-1.5">
      {filters.map((f) => (
        <button
          key={f.key}
          type="button"
          aria-label={`Remove the filter ${f.label}`}
          onClick={f.remove}
          className="rounded-full border border-line-strong bg-selected px-2.5 py-0.5 text-left text-xs wrap-anywhere text-selected-ink hover:bg-subtle"
        >
          {f.label} <span aria-hidden="true">×</span>
        </button>
      ))}
      <Button variant="quiet" onClick={onClear}>
        Clear all
      </Button>
    </div>
  );
}

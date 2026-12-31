// The parts of one thing's page, each with an address of its own, so that it
// can be linked to and the browser's Back works.
import { Link } from "react-router";
import { cx } from "../../lib/cx";

export interface Tab {
  label: string;
  to: string;
  /** Whether it is the one shown. */
  here: boolean;
}

export function Tabs({ label, tabs }: { label: string; tabs: Tab[] }) {
  return (
    <nav data-component="Tabs" aria-label={label} className="flex gap-5 overflow-x-auto">
      {tabs.map((t) => (
        <Link
          key={t.label}
          to={t.to}
          aria-current={t.here ? "page" : undefined}
          className={cx(
            "border-b-2 pt-1 pb-2 font-medium whitespace-nowrap",
            t.here ? "border-accent text-ink" : "border-transparent text-ink-2 hover:border-line-strong hover:text-ink",
          )}
        >
          {t.label}
        </Link>
      ))}
    </nav>
  );
}

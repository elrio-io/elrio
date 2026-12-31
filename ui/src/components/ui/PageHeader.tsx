// The top of a page: where it is, what it is, its state, what can be done,
// and a line of facts.
import { useEffect, type ReactNode } from "react";
import { Link } from "react-router";
import { cx } from "../../lib/cx";

export interface Crumb {
  label: ReactNode;
  to?: string;
}

/** What the browser's tab says while a page shows nothing of its own yet. */
const NO_TITLE = "elrio";

export function PageHeader({
  crumbs = [],
  title,
  tab = typeof title === "string" ? title : undefined,
  description,
  badge,
  actions,
  facts = [],
  about,
  tabs,
}: {
  crumbs?: Crumb[];
  title: ReactNode;
  /** What the browser's tab and history call the page: its title, unless
   * another says more there, such as a run's own title. */
  tab?: string;
  /** A short line beside the title, cut off with "…" when there is no room. */
  description?: string;
  badge?: ReactNode;
  /** On the right of the title: buttons, or a wizard's steps. */
  actions?: ReactNode;
  facts?: ReactNode[];
  /** More than a line of facts, such as `Facts` in two columns. */
  about?: ReactNode;
  /** Under all of it: `Tabs`. */
  tabs?: ReactNode;
}) {
  useEffect(() => {
    document.title = tab ? `${tab} · ${NO_TITLE}` : NO_TITLE;
    return () => {
      document.title = NO_TITLE;
    };
  }, [tab]);
  return (
    <header
      data-component="PageHeader"
      className={cx(
        "z-10 -mx-4 grid gap-1 border-b border-line bg-canvas px-4 pt-5 md:-mx-7 md:px-7",
        // One with more than a few lines would take too much of the screen.
        !about && "md:sticky md:top-0",
        !tabs && "pb-3",
      )}
    >
      {crumbs.length > 0 && (
        <nav aria-label="Breadcrumbs" className="text-xs text-muted">
          {crumbs.map((c, i) => (
            <span key={i}>
              {i > 0 && " / "}
              {c.to ? (
                <Link to={c.to} className="text-link underline decoration-line-strong underline-offset-2 hover:decoration-link">
                  {c.label}
                </Link>
              ) : (
                c.label
              )}
            </span>
          ))}
        </nav>
      )}
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <h1 className="text-xl font-semibold break-all">{title}</h1>
        {badge}
        {description && (
          <span title={description} className="min-w-0 flex-1 truncate text-muted">
            {description}
          </span>
        )}
        {actions && <div className="ml-auto flex flex-wrap gap-2">{actions}</div>}
      </div>
      {facts.length > 0 && (
        <ul className="flex flex-wrap gap-x-4 gap-y-1 text-ink-2">
          {facts.map((f, i) => (
            <li key={i}>{f}</li>
          ))}
        </ul>
      )}
      {about}
      {tabs}
    </header>
  );
}

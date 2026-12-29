// A titled box, with optional actions in its header.
import type { ReactNode } from "react";
import { cx } from "../../lib/cx";

export function Card({
  title,
  actions,
  children,
  flush = false,
  className,
  label,
}: {
  title?: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
  /** No padding inside: for a table or a list that reaches the edges. */
  flush?: boolean;
  className?: string;
  /** Names the box for screen readers when it has no title. */
  label?: string;
}) {
  return (
    <section
      data-component="Card"
      aria-label={label}
      className={cx("min-w-0 overflow-hidden rounded-lg border border-line bg-surface", className)}
    >
      {(title || actions) && (
        <div className="flex flex-wrap items-center gap-2 border-b border-line px-4 py-2.5">
          {title && <h2 className="text-md font-semibold">{title}</h2>}
          {actions && <div className="ml-auto flex flex-wrap items-center gap-2">{actions}</div>}
        </div>
      )}
      <div className={flush ? "" : "p-4"}>{children}</div>
    </section>
  );
}

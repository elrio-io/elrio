// Rows under a fixed header, scrolling inside a box of a set height, so a
// list of 96 tasks never makes the page itself scroll.
import type { ReactNode } from "react";
import { cx } from "../../lib/cx";

export interface Column<T> {
  key: string;
  label: ReactNode;
  /** A share of the width, as a grid fraction; 1 by default. */
  width?: number;
  align?: "start" | "end";
  cell: (row: T) => ReactNode;
}

export function ScrollTable<T>({
  columns,
  rows,
  rowKey,
  height = "box",
  empty = "Nothing here.",
  label,
  rowProps,
  wide = false,
}: {
  columns: Column<T>[];
  rows: T[];
  rowKey: (row: T) => string;
  height?: "box" | "box-tall" | "none";
  empty?: ReactNode;
  label: string;
  /** Extra attributes for a row, such as `data-row`. */
  rowProps?: (row: T, index: number) => Record<string, string | number | undefined>;
  /** Many columns: on a narrow screen the table scrolls sideways in its box. */
  wide?: boolean;
}) {
  const template = columns.map((c) => `minmax(0, ${c.width ?? 1}fr)`).join(" ");
  const cellClass = (c: Column<T>) => cx("min-w-0", c.align === "end" && "text-right");
  return (
    <div
      data-component="ScrollTable"
      tabIndex={wide ? 0 : undefined}
      aria-label={wide ? `${label}, scrolls sideways` : undefined}
      role={wide ? "region" : undefined}
      className={cx("text-sm", wide && "overflow-x-auto")}
    >
    <div role="table" aria-label={label} className={cx(wide && "min-w-wide")}>
      <div role="rowgroup">
        <div role="row" className="grid gap-3 border-b border-line bg-subtle px-4 py-1.5 text-xs text-muted" style={{ gridTemplateColumns: template }}>
          {columns.map((c) => (
            <span key={c.key} role="columnheader" className={cellClass(c)}>
              {c.label}
            </span>
          ))}
        </div>
      </div>
      <div
        role="rowgroup"
        tabIndex={height === "none" ? undefined : 0}
        aria-label={height === "none" ? undefined : `${label}, scrolls`}
        className={cx("overflow-y-auto", height === "box" && "max-h-box", height === "box-tall" && "max-h-box-tall")}
      >
        {rows.length === 0 && <p className="px-4 py-3 text-muted">{empty}</p>}
        {rows.map((r, i) => (
          <div
            key={rowKey(r)}
            role="row"
            className="grid items-center gap-3 border-b border-line px-4 py-1.5 last:border-b-0 hover:bg-subtle"
            style={{ gridTemplateColumns: template }}
            {...rowProps?.(r, i)}
          >
            {columns.map((c) => (
              <span key={c.key} role="cell" className={cellClass(c)}>
                {c.cell(r)}
              </span>
            ))}
          </div>
        ))}
      </div>
    </div>
    </div>
  );
}

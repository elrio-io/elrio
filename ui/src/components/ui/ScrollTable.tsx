// Rows under a fixed header, scrolling inside a box of a set height, so a
// list of 96 tasks never makes the page itself scroll. Where there is no room
// for columns, as on a phone, each row becomes a small block of its own.
import type { CSSProperties, ReactNode } from "react";
import { cx } from "../../lib/cx";

export interface Column<T> {
  key: string;
  label: ReactNode;
  /** A share of the width, as a grid fraction; 1 by default. */
  width?: number;
  align?: "start" | "end";
  /** Where there is no room for columns: `title` heads the row's block, and
   * `whole` gets its full width. The others stand two to a line, each under
   * its label. */
  narrow?: "title" | "whole";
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
  /** Many columns: where they just don't fit, the table scrolls sideways in its box. */
  wide?: boolean;
}) {
  const template = columns.map((c) => `minmax(0, ${c.width ?? 1}fr)`).join(" ");
  const cellClass = (c: Column<T>) =>
    cx(
      "min-w-0",
      c.align === "end" && "@xl:text-right",
      c.narrow && "col-span-2 @xl:col-span-1",
      c.narrow === "title" && "order-first @xl:order-none",
    );
  return (
    <div
      data-component="ScrollTable"
      tabIndex={wide ? 0 : undefined}
      aria-label={wide ? `${label}, scrolls sideways` : undefined}
      role={wide ? "region" : undefined}
      className={cx("@container text-sm", wide && "overflow-x-auto")}
    >
    <div role="table" aria-label={label} className={cx(wide && "@xl:min-w-wide")} style={{ "--columns": template } as CSSProperties}>
      <div role="rowgroup">
        <div role="row" className="hidden gap-3 border-b border-line bg-subtle px-4 py-1.5 text-xs text-muted @xl:grid @xl:grid-cols-(--columns)">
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
            className="grid grid-cols-2 gap-x-3 gap-y-2 border-b border-line px-4 py-3 last:border-b-0 hover:bg-subtle @xl:grid-cols-(--columns) @xl:items-center @xl:py-1.5"
            {...rowProps?.(r, i)}
          >
            {columns.map((c) => (
              <span key={c.key} role="cell" className={cellClass(c)}>
                {c.label && c.narrow !== "title" && <span className="block text-xs text-muted @xl:hidden">{c.label}</span>}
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

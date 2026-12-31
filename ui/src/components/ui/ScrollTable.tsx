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
  /** Its header is a button that orders the rows by it. */
  sort?: {
    /** Which way the rows are ordered by it now, if they are. */
    now?: "ascending" | "descending";
    onSort: () => void;
  };
  cell: (row: T) => ReactNode;
}

/** The classes that make columns of a row's cells, once a table has room. */
const ROOM = {
  few: {
    head: "@xl:grid @xl:grid-cols-(--columns)",
    row: "@xl:grid-cols-(--columns) @xl:items-center @xl:py-1.5",
    end: "@xl:text-right",
    span: "@xl:col-span-1",
    order: "@xl:order-none",
    label: "@xl:hidden",
  },
  many: {
    head: "@wide:grid @wide:grid-cols-(--columns)",
    row: "@wide:grid-cols-(--columns) @wide:items-center @wide:py-1.5",
    end: "@wide:text-right",
    span: "@wide:col-span-1",
    order: "@wide:order-none",
    label: "@wide:hidden",
  },
};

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
  /** Many columns, which need more room before a row is one line. */
  wide?: boolean;
}) {
  const template = columns.map((c) => `minmax(0, ${c.width ?? 1}fr)`).join(" ");
  const room = wide ? ROOM.many : ROOM.few;
  const cellClass = (c: Column<T>) =>
    cx(
      "min-w-0",
      c.align === "end" && room.end,
      c.narrow && cx("col-span-2", room.span),
      c.narrow === "title" && cx("order-first", room.order),
    );
  return (
    <div data-component="ScrollTable" className="@container text-sm">
    <div role="table" aria-label={label} style={{ "--columns": template } as CSSProperties}>
      <div role="rowgroup">
        <div role="row" className={cx("hidden gap-3 border-b border-line bg-subtle px-4 py-1.5 text-xs text-muted", room.head)}>
          {columns.map((c) => (
            <span key={c.key} role="columnheader" aria-sort={c.sort?.now} className={cellClass(c)}>
              {c.sort ? (
                <button type="button" onClick={c.sort.onSort} className={cx("hover:text-ink hover:underline", c.sort.now && "font-semibold text-ink-2")}>
                  {c.label}
                  {c.sort.now && <span aria-hidden="true">{c.sort.now === "descending" ? " ↓" : " ↑"}</span>}
                </button>
              ) : (
                c.label
              )}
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
            className={cx("grid grid-cols-2 gap-x-3 gap-y-2 border-b border-line px-4 py-3 last:border-b-0 hover:bg-subtle", room.row)}
            {...rowProps?.(r, i)}
          >
            {columns.map((c) => (
              <span key={c.key} role="cell" className={cellClass(c)}>
                {c.label && c.narrow !== "title" && <span className={cx("block text-xs text-muted", room.label)}>{c.label}</span>}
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

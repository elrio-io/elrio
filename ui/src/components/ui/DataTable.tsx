// A long list with columns to order and choose, rows to tick, and pages. Its
// headings and pages stay in view while the rows scroll. Where there is no
// room for columns, as on a phone, each row is a block with its labels, and
// the order is a list to choose from.
//
// TanStack Table keeps which columns show, which rows are ticked, the order
// and the page, and works out what a press changes. Whoever gives the rows
// orders and pages them: for runs the server does, because the page holds only
// some of them. Everything that is drawn is here.
import {
  columnVisibilityFeature,
  functionalUpdate,
  rowPaginationFeature,
  rowSelectionFeature,
  rowSortingFeature,
  tableFeatures,
  useTable,
  type ColumnDef,
} from "@tanstack/react-table";
import { useEffect, useMemo, useRef, type CSSProperties, type ReactNode } from "react";
import { PAGE_SIZES } from "../../lib/address";
import { cx } from "../../lib/cx";
import { Button } from "./Button";
import { Picker } from "./Picker";

const features = tableFeatures({ columnVisibilityFeature, rowPaginationFeature, rowSelectionFeature, rowSortingFeature });

export interface Order {
  /** A column's `key`. */
  by: string;
  down: boolean;
}

export interface DataColumn<T> {
  key: string;
  label: string;
  /** Its width in pixels, or more where what it shows needs more. One that
   * `grows` gets what is left over too. */
  width: number;
  grows?: boolean;
  align?: "start" | "end";
  /** Its header orders the rows by it. `down` starts with the largest. */
  sort?: "up" | "down";
  /** Where there is no room for columns: `title` heads the row's block, and
   * `whole` gets its full width. The others stand two to a line, and all
   * but the title have their label. An empty cell takes no room. */
  narrow?: "title" | "whole";
  cell: (row: T) => ReactNode;
}

export interface Pages {
  /** From 1. */
  page: number;
  size: number;
  /** How many rows there are on all pages, once that is known. */
  total?: number;
  onPage: (page: number) => void;
  onSize: (size: number) => void;
}

const TICK = 36;

/** A tick box that can also say "some of them". */
function Tick({ label, checked, some = false, onChange }: { label: string; checked: boolean; some?: boolean; onChange: (e: unknown) => void }) {
  return (
    <input
      ref={(el) => {
        if (el) el.indeterminate = some && !checked;
      }}
      type="checkbox"
      aria-label={label}
      checked={checked}
      onChange={onChange}
      className="block"
    />
  );
}

/** Which rows these are, and the way to the others. */
function Footer({ pages, rows }: { pages: Pages; rows: number }) {
  const from = (pages.page - 1) * pages.size;
  const last = pages.total === undefined ? rows < pages.size : from + rows >= pages.total;
  // Its line lies on the last row's.
  return (
    <div className="relative z-20 -mt-px flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-line px-4 py-2">
      <span data-field="shown" className="text-muted">
        {rows > 0 && `${from + 1} to ${from + rows}${pages.total === undefined ? "" : ` of ${pages.total.toLocaleString("en-US")}`}`}
      </span>
      <div className="ml-auto flex flex-wrap items-center gap-2">
        <Picker label="Rows on a page" value={String(pages.size)} options={PAGE_SIZES.map((n) => ({ value: String(n), label: `${n} a page` }))} onChange={(v) => pages.onSize(Number(v))} />
        <Button disabled={pages.page <= 1} onClick={() => pages.onPage(pages.page - 1)}>
          Previous
        </Button>
        <Button disabled={last} onClick={() => pages.onPage(pages.page + 1)}>
          Next
        </Button>
      </div>
    </div>
  );
}

export function DataTable<T extends object>({
  label,
  columns,
  hidden = [],
  rows,
  rowKey,
  rowName,
  rowProps,
  order,
  onOrder,
  orders,
  ticked,
  onTicked,
  pages,
  stale = false,
  empty = "Nothing here.",
}: {
  label: string;
  columns: DataColumn<T>[];
  /** The keys of the columns that don't show now. */
  hidden?: string[];
  rows: T[];
  rowKey: (row: T) => string;
  /** What a person calls the row, for its tick box. */
  rowName: (row: T) => string;
  /** Extra attributes for a row, such as `data-row`. */
  rowProps?: (row: T) => Record<string, string | undefined>;
  order: Order;
  onOrder: (order: Order) => void;
  /** The orders to choose from where there are no headers to press. */
  orders: { label: string; order: Order }[];
  /** The keys of the ticked rows, on any page. Without `onTicked`, rows can't
   * be ticked. */
  ticked?: string[];
  onTicked?: (keys: string[]) => void;
  /** Left out for rows that fit on one page. */
  pages?: Pages;
  /** The rows are of an earlier choice, while the new ones are on their way. */
  stale?: boolean;
  empty?: ReactNode;
}) {
  // The page buttons are under the rows, so the next page starts at its top.
  // `scroll-mt-20` leaves room for what stays above the page.
  const box = useRef<HTMLDivElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const turned = useRef(false);
  const page = pages?.page;
  useEffect(() => {
    if (!turned.current) return;
    turned.current = false;
    scroller.current?.scrollTo(0, 0);
    if (box.current && box.current.getBoundingClientRect().top < 0) box.current.scrollIntoView({ block: "start" });
  }, [page]);
  const turn = (to: number) => {
    turned.current = true;
    pages?.onPage(to);
  };
  const byKey = new Map(columns.map((c) => [c.key, c]));
  // Only what TanStack needs to know: the cells are drawn below.
  const shape = columns.map((c) => `${c.key}:${c.sort ?? ""}`).join();
  const defs = useMemo(
    () =>
      shape.split(",").map((s): ColumnDef<typeof features, T> => {
        const [id = "", sort] = s.split(":");
        return { id, enableSorting: !!sort, sortDescFirst: sort === "down", accessorFn: () => null };
      }),
    [shape],
  );
  const selection = Object.fromEntries((ticked ?? []).map((k) => [k, true as const]));
  const sorting = [{ id: order.by, desc: order.down }];
  const pagination = { pageIndex: (pages?.page ?? 1) - 1, pageSize: pages?.size ?? Math.max(1, rows.length) };
  const table = useTable<typeof features, T>({
    features,
    columns: defs,
    data: rows,
    getRowId: rowKey,
    state: {
      sorting,
      rowSelection: selection,
      columnVisibility: Object.fromEntries(columns.map((c) => [c.key, !hidden.includes(c.key)])),
      pagination,
    },
    manualSorting: true,
    enableMultiSort: false,
    enableSortingRemoval: false,
    manualPagination: true,
    rowCount: pages ? (pages.total ?? -1) : rows.length,
    enableRowSelection: !!onTicked,
    onSortingChange: (change) => {
      const next = functionalUpdate(change, sorting)[0];
      if (next) onOrder({ by: next.id, down: next.desc });
    },
    onRowSelectionChange: (change) => onTicked?.(Object.keys(functionalUpdate(change, selection))),
    onPaginationChange: (change) => pages?.onPage(functionalUpdate(change, pagination).pageIndex + 1),
  });

  const shown = table.getVisibleLeafColumns().flatMap((c) => byKey.get(c.id) ?? []);
  const grows = shown.some((c) => c.grows);
  const wide = shown.reduce((sum, c) => sum + c.width, onTicked ? TICK : 0);
  const at = (o: Order) => `${o.by}:${o.down}`;
  const now = byKey.get(order.by);
  const choices = orders.some((o) => at(o.order) === at(order)) ? orders : [...orders, { label: `${now?.label ?? order.by}, ${order.down ? "descending" : "ascending"}`, order }];
  return (
    <div ref={box} data-component="DataTable" className="@container scroll-mt-20 text-sm">
      <div className={cx("flex items-center gap-2 border-b border-line px-4 py-2 @wide:hidden", !pages && rows.length < 2 && "hidden")}>
        <span className="text-muted">Order</span>
        <Picker
          label="Order"
          value={at(order)}
          options={choices.map((o) => ({ value: at(o.order), label: o.label }))}
          onChange={(v) => {
            const to = choices.find((o) => at(o.order) === v);
            if (to) onOrder(to.order);
          }}
        />
      </div>
      <div ref={scroller} role="region" aria-label={`${label}, scrolls`} tabIndex={0} className={cx("@wide:max-h-list @wide:overflow-auto", stale && "opacity-60", !pages && rows.length > 0 && "-mb-px")}>
        {/* The roles are written out, because a browser drops a table's own
            where its rows are shown as blocks. */}
        <table
          role="table"
          aria-label={label}
          aria-busy={stale}
          style={{ "--least": `${wide}px` } as CSSProperties}
          className="block w-full border-separate border-spacing-0 text-left @wide:table @wide:min-w-(--least)"
        >
          <thead role="rowgroup" className="hidden text-xs text-muted @wide:table-header-group">
            {table.getHeaderGroups().map((g) => (
              <tr role="row" key={g.id}>
                {onTicked && (
                  <th role="columnheader" style={{ width: TICK }} className="sticky top-0 z-10 border-b border-line bg-subtle py-1.5 pl-3 font-normal">
                    <Tick
                      label="Tick every row on this page"
                      checked={rows.length > 0 && table.getIsAllRowsSelected()}
                      some={table.getIsSomeRowsSelected()}
                      onChange={table.getToggleAllRowsSelectedHandler()}
                    />
                  </th>
                )}
                {g.headers.map((h) => {
                  const c = byKey.get(h.column.id);
                  if (!c) return null;
                  const sorted = h.column.getIsSorted();
                  return (
                    <th
                      key={h.id}
                      role="columnheader"
                      aria-sort={sorted ? (sorted === "desc" ? "descending" : "ascending") : undefined}
                      style={c.grows || !grows ? undefined : { width: c.width }}
                      className={cx(
                        "sticky top-0 border-b border-line bg-subtle px-2 py-1.5 font-normal first:pl-4 last:pr-4",
                        c.narrow === "title" ? "left-0 z-20" : "z-10",
                        c.align === "end" && "text-right",
                      )}
                    >
                      {h.column.getCanSort() ? (
                        <button type="button" onClick={h.column.getToggleSortingHandler()} className={cx("hover:text-ink hover:underline", sorted && "font-semibold text-ink-2")}>
                          {c.label}
                          {sorted && <span aria-hidden="true">{sorted === "desc" ? " ↓" : " ↑"}</span>}
                        </button>
                      ) : (
                        c.label
                      )}
                    </th>
                  );
                })}
              </tr>
            ))}
          </thead>
          <tbody role="rowgroup" className="block @wide:table-row-group">
            {table.getRowModel().rows.map((r) => {
              const on = r.getIsSelected();
              const back = on ? "@wide:bg-selected" : "@wide:bg-surface @wide:group-hover:bg-subtle";
              return (
                <tr
                  key={r.id}
                  role="row"
                  aria-selected={onTicked ? on : undefined}
                  className={cx("group relative grid grid-cols-2 gap-x-3 gap-y-2 border-b border-line py-3 pr-4 @wide:table-row", onTicked ? "pl-11" : "pl-4", on ? "bg-selected" : "hover:bg-subtle")}
                  {...rowProps?.(r.original)}
                >
                  {onTicked && (
                    <td role="cell" className={cx("absolute top-4 left-4 @wide:static @wide:border-b @wide:border-line @wide:py-1.5 @wide:pt-2.5 @wide:pl-3 @wide:align-top", back)}>
                      <Tick label={`Tick ${rowName(r.original)}`} checked={on} onChange={r.getToggleSelectedHandler()} />
                    </td>
                  )}
                  {shown.map((c) => {
                    const cell = c.cell(r.original);
                    const none = cell === null || cell === undefined || cell === "";
                    return (
                      <td
                        key={c.key}
                        role="cell"
                        className={cx(
                          "min-w-0 empty:hidden @wide:border-b @wide:border-line @wide:px-2 @wide:py-1.5 @wide:align-top @wide:empty:table-cell @wide:first:pl-4 @wide:last:pr-4",
                          back,
                          c.narrow && "col-span-2",
                          c.narrow === "title" && "order-first @wide:sticky @wide:left-0 @wide:z-10",
                          c.align === "end" && "@wide:text-right",
                        )}
                      >
                        {c.narrow !== "title" && !none && <span className="block text-xs text-muted @wide:hidden">{c.label}</span>}
                        {cell}
                      </td>
                    );
                  })}
                </tr>
              );
            })}
          </tbody>
        </table>
        {rows.length === 0 && <p className="px-4 py-3 text-muted">{empty}</p>}
      </div>
      {pages && <Footer pages={{ ...pages, onPage: turn }} rows={rows.length} />}
    </div>
  );
}

// What a list of runs is narrowed by, kept in the page's address, so that a
// narrowed list can be bookmarked or sent to someone.
import type { Order } from "../components/ui/DataTable";
import { orderOf, orderWord, pageOf, sizeOf, useAddress } from "./address";
import type { RunQuery, RunSummary, Verdict } from "../api/client";

export const STATE: Record<RunSummary["state"], string> = {
  running: "Running",
  succeeded: "Succeeded",
  failed: "Failed",
  cancelled: "Cancelled",
  interrupted: "Interrupted",
  lost: "Lost",
};
export const SIGN_OFF: Record<Exclude<Verdict["type"], "cleared"> | "none", string> = {
  accepted: "Accepted",
  rejected: "Rejected",
  superseded: "Superseded",
  none: "Not signed off",
};
export const STARTED = { today: "Today", "7-days": "Last 7 days", "30-days": "Last 30 days" };
const DAYS: Record<keyof typeof STARTED, number> = { today: 1, "7-days": 7, "30-days": 30 };
/** The columns that the server orders runs by. */
const ORDERS = ["name", "title", "pipeline", "project", "analysis", "state", "started_by", "started", "ended", "took"];
const NEWEST: Order = { by: "started", down: true };

/** Those that take several values, and those that take one. */
const LISTS = ["status", "pipeline", "version", "project", "sign-off", "by"] as const;
const ONES = ["search", "started", "from", "to"] as const;
type ListName = (typeof LISTS)[number];
export type FilterName = ListName | (typeof ONES)[number];
export type Filters = Record<ListName, string[]> & Record<(typeof ONES)[number], string>;

/** Midnight of a day such as 2026-12-31, `after` days later, where the reader is. */
function midnight(day: string, after = 0): number | undefined {
  const m = /^(\d{4})-(\d\d)-(\d\d)$/.exec(day);
  if (!m) return undefined;
  const at = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]) + after).getTime();
  return Number.isNaN(at) ? undefined : at;
}

/** Midnight at the start of the last `days` days, today being one of them. */
function daysAgo(days: number): number {
  const now = new Date();
  return new Date(now.getFullYear(), now.getMonth(), now.getDate() - days + 1).getTime();
}

const known = <T extends string>(all: Record<T, unknown>, v: string): v is T => Object.hasOwn(all, v);

/** What the address asks for. A word it doesn't know asks for nothing. */
function read(at: URLSearchParams, pipeline?: string): Filters {
  const f = {
    ...Object.fromEntries(LISTS.map((n) => [n, [...new Set(at.getAll(n).filter(Boolean))]])),
    ...Object.fromEntries(ONES.map((n) => [n, at.get(n) ?? ""])),
  } as Filters;
  f.status = f.status.filter((v) => known(STATE, v));
  f["sign-off"] = f["sign-off"].filter((v) => known(SIGN_OFF, v));
  if (!known(STARTED, f.started)) f.started = "";
  if (pipeline) f.pipeline = [pipeline];
  // Versions of two pipelines have nothing to do with each other.
  if (f.pipeline.length !== 1) f.version = [];
  for (const day of ["from", "to"] as const) if (f.started || midnight(f[day]) === undefined) f[day] = "";
  return f;
}

/** The same, as the server is asked for it. */
function asked(f: Filters): RunQuery {
  const from = known(STARTED, f.started) ? daysAgo(DAYS[f.started]) : midnight(f.from);
  return {
    search: f.search,
    state: f.status,
    pipeline: f.pipeline,
    version: f.version,
    project: f.project,
    sign_off: f["sign-off"],
    started_by: f.by,
    started_from: from,
    // The last day counts too.
    started_until: midnight(f.to, 1),
  };
}

/** `pipeline`, where the page is about one, always narrows the list. */
export function useRunFilters(pipeline?: string) {
  const [at, put] = useAddress();
  const filters = read(at, pipeline);
  const order = orderOf(at.get("order"), ORDERS, NEWEST);
  const page = pageOf(at.get("page"));
  const size = sizeOf(at.get("rows"), 50);
  const usual = orderWord(order) === orderWord(NEWEST);
  // Any change but of the page itself starts at the first page again.
  const change = (some: Partial<Record<FilterName | "order" | "rows" | "page", string | string[]>>) => put({ page: "", ...some });
  return {
    filters,
    order,
    page,
    size,
    query: asked(filters),
    /** What the server calls the order; nothing for the usual one. */
    asked: usual ? undefined : orderWord(order),
    set: (some: Partial<Filters>) => change(some),
    setOrder: (o: Order) => change({ order: orderWord(o) === orderWord(NEWEST) ? "" : orderWord(o) }),
    setPage: (n: number) => change({ page: n > 1 ? String(n) : "" }),
    setSize: (n: number) => change({ rows: n === 50 ? "" : String(n) }),
    clear: () => change(Object.fromEntries([...LISTS, ...ONES].map((n) => [n, ""]))),
  };
}

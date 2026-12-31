// What a list of runs is narrowed by, kept in the page's address, so that a
// narrowed list can be bookmarked or sent to someone.
import { useSearchParams } from "react-router";
import type { Order } from "../components/ui/DataTable";
import type { RunQuery, RunSummary, Verdict } from "../api/client";

export const STATE: Record<RunSummary["state"], string> = {
  running: "Running",
  succeeded: "Succeeded",
  failed: "Failed",
  cancelled: "Cancelled",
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
export const PAGE_SIZES = [25, 50, 100];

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

function readOrder(at: URLSearchParams): Order {
  const word = at.get("order") ?? "";
  const down = word.startsWith("-");
  const by = down ? word.slice(1) : word;
  return ORDERS.includes(by) ? { by, down } : NEWEST;
}

/** `pipeline`, where the page is about one, always narrows the list. */
export function useRunFilters(pipeline?: string) {
  const [at, setAt] = useSearchParams();
  const filters = read(at, pipeline);
  const order = readOrder(at);
  const page = Math.max(1, Math.floor(Number(at.get("page"))) || 1);
  const size = PAGE_SIZES.find((n) => String(n) === at.get("rows")) ?? 50;
  // Any change but of the page itself starts at the first page again.
  const change = (some: Partial<Record<FilterName | "order" | "rows" | "page", string | string[]>>) =>
    setAt(
      (old) => {
        const next = new URLSearchParams(old);
        next.delete("page");
        for (const [k, v] of Object.entries(some)) {
          const all = (Array.isArray(v) ? v : [v ?? ""]).filter(Boolean);
          // One value keeps its place in the address.
          if (all.length === 1) next.set(k, all[0] ?? "");
          else {
            next.delete(k);
            for (const one of all) next.append(k, one);
          }
        }
        return next;
      },
      // Going back leaves the list, and doesn't undo its filters one by one.
      { replace: true },
    );
  return {
    filters,
    order,
    page,
    size,
    query: asked(filters),
    /** What the server calls the order; nothing for the usual one. */
    asked: order.by === NEWEST.by && order.down ? undefined : `${order.down ? "-" : ""}${order.by}`,
    set: (some: Partial<Filters>) => change(some),
    setOrder: (o: Order) => change({ order: o.by === NEWEST.by && o.down ? "" : `${o.down ? "-" : ""}${o.by}` }),
    setPage: (n: number) => change({ page: n > 1 ? String(n) : "" }),
    setSize: (n: number) => change({ rows: n === 50 ? "" : String(n) }),
    clear: () => change(Object.fromEntries([...LISTS, ...ONES].map((n) => [n, ""]))),
  };
}

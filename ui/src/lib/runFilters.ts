// What a list of runs is narrowed by, kept in the page's address, so that a
// narrowed list can be bookmarked or sent to someone.
import { useSearchParams } from "react-router";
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
const ORDERS = ["newest", "oldest", "longest", "shortest"] as const;
export type Order = (typeof ORDERS)[number];

const NAMES = ["search", "status", "pipeline", "version", "project", "sign-off", "by", "started", "from", "to"] as const;
export type FilterName = (typeof NAMES)[number];
export type Filters = Record<FilterName, string>;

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
  const f = Object.fromEntries(NAMES.map((n) => [n, at.get(n) ?? ""])) as Filters;
  if (!known(STATE, f.status)) f.status = "";
  if (!known(SIGN_OFF, f["sign-off"])) f["sign-off"] = "";
  if (!known(STARTED, f.started)) f.started = "";
  if (pipeline) f.pipeline = pipeline;
  if (!f.pipeline) f.version = "";
  for (const day of ["from", "to"] as const) if (f.started || midnight(f[day]) === undefined) f[day] = "";
  return f;
}

/** The same, as the server is asked for it. */
function asked(f: Filters, order: Order): RunQuery {
  const from = known(STARTED, f.started) ? daysAgo(DAYS[f.started]) : midnight(f.from);
  return {
    search: f.search,
    state: known(STATE, f.status) ? f.status : undefined,
    pipeline: f.pipeline,
    version: f.version,
    project: f.project,
    sign_off: f["sign-off"],
    started_by: f.by,
    started_from: from,
    // The last day counts too.
    started_until: midnight(f.to, 1),
    order: order === "newest" ? undefined : order,
  };
}

/** `pipeline`, where the page is about one, always narrows the list. */
export function useRunFilters(pipeline?: string) {
  const [at, setAt] = useSearchParams();
  const filters = read(at, pipeline);
  const order = ORDERS.find((o) => o === at.get("order")) ?? "newest";
  const change = (some: Partial<Record<FilterName | "order", string>>) =>
    setAt(
      (old) => {
        const next = new URLSearchParams(old);
        for (const [k, v] of Object.entries(some)) {
          if (v) next.set(k, v);
          else next.delete(k);
        }
        return next;
      },
      // Going back leaves the list, and doesn't undo its filters one by one.
      { replace: true },
    );
  return {
    filters,
    order,
    query: asked(filters, order),
    set: (some: Partial<Filters>) => change(some),
    setOrder: (o: Order) => change({ order: o === "newest" ? "" : o }),
    clear: () => change(Object.fromEntries(NAMES.map((n) => [n, ""]))),
  };
}

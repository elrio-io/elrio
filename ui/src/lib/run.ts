// A run's shape: its tasks by step, steps in the order they ran.
import type { RunView, StepView } from "../api/client";
import { toneOf, type Tone } from "./format";

export interface RunShape {
  groups: Map<string, StepView[]>;
  /** Groups in the order they run in; those that never ran last. */
  order: string[];
  /** Groups that run once per row of a table. */
  fanned: string[];
  /** Every task, by group order, then key. */
  ordered: StepView[];
  failed: StepView[];
  /** Groups none of whose steps ran because an earlier one failed. */
  skipped: string[];
}

export function shapeOf(v: RunView | undefined): RunShape {
  const steps = Object.values(v?.steps ?? {});
  const groups = new Map<string, StepView[]>();
  for (const s of steps) groups.set(s.group, [...(groups.get(s.group) ?? []), s]);
  for (const list of groups.values()) list.sort((a, b) => (a.key ?? "").localeCompare(b.key ?? ""));
  const place = new Map((v?.order ?? []).map((g, i) => [g, i]));
  const ran = (g: string) => (groups.get(g) ?? []).some((s) => s.attempts.length > 0 || s.state === "reused");
  const order = [...groups.keys()].sort(
    (a, b) => Number(ran(b)) - Number(ran(a)) || (place.get(a) ?? 0) - (place.get(b) ?? 0) || a.localeCompare(b),
  );
  const fanned = order.filter((g) => (groups.get(g) ?? []).some((s) => s.key != null));
  const ordered = order.flatMap((g) => groups.get(g) ?? []);
  const failed = ordered.filter((s) => s.state === "failed");
  const skipped = order.filter((g) => (groups.get(g) ?? []).every((s) => s.state === "skipped"));
  return { groups, order, fanned, ordered, failed, skipped };
}

/** A set of tasks' tone: failed if any failed, running if any runs, cut
 * short if any was, done when every one is done, else waiting. */
export function toneOfAll(steps: StepView[]): Tone {
  const tones = steps.map((s) => toneOf(s.state));
  if (tones.includes("bad")) return "bad";
  if (tones.includes("run")) return "run";
  if (tones.includes("warn")) return "warn";
  if (tones.length > 0 && tones.every((t) => t === "ok")) return "ok";
  return "wait";
}

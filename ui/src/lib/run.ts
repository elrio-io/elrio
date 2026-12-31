// A run's shape: its tasks by step, steps in the order they ran.
import type { RunView, StepView } from "../api/client";
import { toneOf, type Tone } from "./format";

/** A file that came with a pipeline is in elrio's own copy of it, at an
 * address that means nothing to a person: only the end of it does. */
export function inPipeline(location: string): string | undefined {
  return /\/pipelines\/[0-9a-f]{64}\/(.+)$/.exec(location)?.[1];
}

/** The fingerprint of a samplesheet that the launch form built, which elrio
 * keeps at an address of its own. */
export function builtSheet(location: string): string | undefined {
  return /\/samplesheets\/([0-9a-f]{64})\.csv$/.exec(location)?.[1];
}

export interface RunShape {
  /** Each step's tasks that the history names: none of one still to come. */
  groups: Map<string, StepView[]>;
  /** Groups in an order they can run in, which stays the same as they start.
   * Where only the history says, those that never ran are last. */
  order: string[];
  /** How many tasks each group has in all; nothing when that is not known
   * until they have started. */
  totals: Map<string, number | undefined>;
  /** How many tasks have not started, of the groups where that is known. */
  toCome: number;
  /** Groups that run once per row of a table. */
  fanned: string[];
  /** Every task, by group order, then key. */
  ordered: StepView[];
  failed: StepView[];
  /** Groups none of whose steps ran because an earlier one failed, and not
   * because an input could not be copied. */
  skipped: string[];
}

export function shapeOf(v: RunView | undefined): RunShape {
  const steps = Object.values(v?.steps ?? {});
  const groups = new Map<string, StepView[]>();
  for (const s of steps) groups.set(s.group, [...(groups.get(s.group) ?? []), s]);
  for (const list of groups.values()) list.sort((a, b) => (a.key ?? "").localeCompare(b.key ?? ""));
  const planned = v?.planned ?? [];
  for (const p of planned) if (!groups.has(p.name)) groups.set(p.name, []);
  const place = new Map((v?.order ?? []).map((g, i) => [g, i]));
  const ran = (g: string) => (groups.get(g) ?? []).some((s) => s.attempts.length > 0 || s.state === "reused");
  const known = new Map(planned.map((p, i) => [p.name, i]));
  const order = [...groups.keys()].sort((a, b) =>
    known.size
      ? (known.get(a) ?? known.size) - (known.get(b) ?? known.size) || a.localeCompare(b)
      : Number(ran(b)) - Number(ran(a)) || (place.get(a) ?? 0) - (place.get(b) ?? 0) || a.localeCompare(b),
  );
  // The history of a run that succeeded names every task.
  const over = v?.state === "succeeded";
  const totals = new Map(
    order.map((g) => {
      const named = groups.get(g)?.length ?? 0;
      const p = planned.find((s) => s.name === g);
      if (!p || over) return [g, named];
      return [g, p.tasks == null ? undefined : Math.max(p.tasks, named)];
    }),
  );
  const toCome = order.reduce((n, g) => n + Math.max(0, (totals.get(g) ?? 0) - (groups.get(g)?.length ?? 0)), 0);
  const fanned = order.filter((g) => planned.find((p) => p.name === g)?.per_row ?? (groups.get(g) ?? []).some((s) => s.key != null));
  const ordered = order.flatMap((g) => groups.get(g) ?? []);
  const failed = ordered.filter((s) => s.state === "failed");
  const skipped = order.filter((g) => {
    const list = groups.get(g) ?? [];
    return allSkipped(list) && !list.every((s) => missedInput(v, s));
  });
  return { groups, order, totals, toCome, fanned, ordered, failed, skipped };
}

/** The input that could not be copied and so kept `s` from running, whether
 * `s` reads it or a step before it does. */
export function missedInput(v: RunView | undefined, s: StepView | undefined): string | undefined {
  // Each step names the one before it, so this ends.
  for (let at = s; at; ) {
    const why = at.skipped;
    if (why?.type === "input_failed") return why.source;
    at = why?.type === "upstream_skipped" ? v?.steps[why.upstream] : undefined;
  }
  return undefined;
}

/** Whether none of a step's tasks ran. */
export function allSkipped(tasks: StepView[]): boolean {
  return tasks.length > 0 && tasks.every((s) => s.state === "skipped");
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

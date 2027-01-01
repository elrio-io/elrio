// The steps of a run on their graph, each colored by how it went, and the
// chosen one beside it: its tasks, or for a step that runs once, that task.
import { useRef, useState } from "react";
import { Link } from "react-router";
import { getRunGraph, stepPath, type RunView, type StepView } from "../api/client";
import { useFetch } from "../api/useFetch";
import { failure, stateWord, TONE_TEXT, toneOf, type Tone } from "../lib/format";
import { allSkipped, countWords, toneOfAll, type RunShape } from "../lib/run";
import { groupTime, memory, peakMb, StepDetail, stepTime, type Reading } from "./StepDetail";
import { StepsBox } from "./StepsCard";
import { Badge } from "./ui/Badge";
import { Chips } from "./ui/Chips";
import { Facts } from "./ui/Facts";

const WORD: Record<Tone, string> = { bad: "Failed", run: "Running", ok: "Done", wait: "Waiting", warn: "Cancelled" };

/** A step's tasks: name, state, time and reason, filtered by state. */
function Tasks({ run, group, list, now, readings }: { run: string; group: string; list: StepView[]; now: number; readings: Record<string, Reading> }) {
  const [filter, setFilter] = useState<"all" | Tone>("all");
  const count = (t: Tone) => list.filter((s) => toneOf(s.state) === t).length;
  const chips = [
    { value: "all" as const, label: `All ${list.length}` },
    ...(["bad", "run", "ok", "warn", "wait"] as const).filter((t) => count(t) > 0).map((t) => ({ value: t, label: `${WORD[t]} ${count(t)}` })),
  ];
  // Those that failed come first, and the rest stay in the rows' order.
  const failed = (s: StepView) => Number(toneOf(s.state) === "bad");
  const shown = list.filter((s) => filter === "all" || toneOf(s.state) === filter).sort((a, b) => failed(b) - failed(a));
  return (
    <div className="grid gap-2">
      {chips.length > 2 && <Chips label={`Show tasks of ${group}`} options={chips} value={filter} onChange={setFilter} />}
      {shown.length === 0 && <p className="text-muted">No tasks in this state.</p>}
      <ul aria-label={`Tasks of ${group}`} className="border-t border-line">
        {shown.map((s) => (
          <li key={s.name} data-task={s.key ?? s.name} className="grid gap-0.5 border-b border-line py-1.5">
            <span className="flex flex-wrap items-baseline gap-x-3">
              <Link to={`/runs/${run}/steps/${stepPath(s.name)}`} className="min-w-0 flex-1 font-mono wrap-anywhere text-link">
                {s.key ?? s.name}
              </Link>
              <span className={TONE_TEXT[toneOf(s.state)]}>{stateWord(s.state)}</span>
              <span className="text-ink-2 tabular-nums">{stepTime(s, now, readings[s.name]) || "–"}</span>
            </span>
            {s.failure && <span className="wrap-anywhere text-ink-2">{failure(s.failure)}</span>}
          </li>
        ))}
      </ul>
    </div>
  );
}

/** The most memory that one of its tasks used, against what each asked for. */
function mostMemory(list: StepView[]): string | undefined {
  const [most] = list
    .map((s) => ({ mb: peakMb(s), asked: s.attempts.at(-1)?.usage?.requested.memory_mb }))
    .filter((m): m is { mb: number; asked: number | undefined } => m.mb !== undefined)
    .sort((a, b) => b.mb - a.mb);
  return most && `${memory(most.mb * 2 ** 20, most.asked)} asked for, at most`;
}

export function RunSteps({
  v,
  run,
  shape,
  why,
  now,
  readings,
  asked,
  onChoose,
}: {
  v: RunView;
  /** As the address has it. */
  run: string;
  shape: RunShape;
  /** Why none of a step's tasks ran, by step. */
  why: (group: string) => string | undefined;
  now: number;
  readings: Record<string, Reading>;
  /** The step that the address names. */
  asked: string | undefined;
  onChoose: (step: string) => void;
}) {
  const graph = useFetch(`run-graph:${v.run_id}`, (signal) => getRunGraph(v.run_id, signal));
  const { groups, order, totals, waits } = shape;
  // Without one in the address, it opens on the first step that failed, or
  // else on one that runs. That one stays while the run goes on: whoever
  // reads its log must not lose their place.
  const opened = useRef<string>(undefined);
  opened.current ??= (shape.failed[0] ?? shape.ordered.find((s) => s.state === "running"))?.group ?? order[0];
  const group = asked && groups.has(asked) ? asked : opened.current;
  if (!group) return <p className="text-muted">No steps yet.</p>;
  const words = (g: string) => countWords(groups.get(g) ?? [], totals.get(g), v.state, why(g), waits.get(g));
  const looks = Object.fromEntries(order.map((g) => [g, { tone: toneOfAll(groups.get(g) ?? []), words: words(g) }]));
  const list = groups.get(group) ?? [];
  const many = shape.fanned.includes(group);
  const single = list[0];
  const tone = looks[group]?.tone ?? "wait";
  const memoryWords = mostMemory(list);
  const time = groupTime(list, now, readings);
  return (
    <StepsBox graph={graph.data} order={order} looks={looks} chosen={group} onChoose={onChoose}>
      {!many && single && !allSkipped(list) ? (
        <StepDetail run={run} numbers={v.numbers} s={single} reading={readings[single.name]} now={now} title={group} named={false} />
      ) : (
        <div className="grid gap-4">
          <div className="flex flex-wrap items-center gap-3">
            <h3 className="font-mono text-md font-semibold wrap-anywhere">{group}</h3>
            {many && list.length > 0 && !allSkipped(list) && <Badge tone={tone}>{WORD[tone]}</Badge>}
          </div>
          <Facts
            facts={[
              { label: "Tasks", field: "step-tasks", value: `${words(group)}${many ? ", one per row" : ""}` },
              ...(time !== "–" ? [{ label: "Longest", value: time }] : []),
              ...(memoryWords ? [{ label: "Memory", value: memoryWords }] : []),
            ]}
          />
          {many && list.length > 0 && !allSkipped(list) && <Tasks key={group} run={run} group={group} list={list} now={now} readings={readings} />}
        </div>
      )}
    </StepsBox>
  );
}

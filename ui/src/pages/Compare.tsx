// Two runs side by side: what went into each, and step by step whether they
// gave the same files, and why not (ARCHITECTURE.md §16.6). `/compare` alone
// is where the second run is chosen.
import type { ReactNode } from "react";
import { Link, useParams } from "react-router";
import { compareRuns, fileAddress, getRun, listAccounts, runAddress, runKey, runName, type RunView } from "../api/client";
import { useFetch } from "../api/useFetch";
import type { Change, ParamValue, RunComparison, StepComparison, StepStatus } from "../api/types";
import { Loading, Mono } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { RunList } from "../components/RunList";
import { Badge } from "../components/ui/Badge";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { ScrollTable } from "../components/ui/ScrollTable";
import { day, megabytes, pipelineName, toneOf, toneOfVerdict, VERDICT, who, type Tone } from "../lib/format";
import { settingWords } from "../lib/pipeline";
import { builtSheet, inPipeline, isGoing, shapeOf } from "../lib/run";
import { STATE } from "../lib/runFilters";

const crumbs = (v: RunView) => [{ label: "Runs", to: "/" }, { label: runName(v), to: runAddress(v) }];
const seeRuns = { label: "See all runs", to: "/" };

/** Chooses the run to compare with, among those of the same pipeline. */
export function ChooseRun() {
  const { run = "" } = useParams();
  const view = useFetch(`run:${run}`, (signal) => getRun(run, signal));
  if (view.error) return <ErrorPage error={view.error} what="run" name={run} on={seeRuns} />;
  const v = view.data;
  if (!v) return <Loading />;
  const pipeline = v.pipeline_version?.name ?? undefined;
  return (
    <div className="grid gap-4">
      <PageHeader
        crumbs={[...crumbs(v), { label: "Compare" }]}
        title={`Compare ${runName(v)} with`}
        about={<p className="text-ink-2">Choose a run{pipeline ? " of the same pipeline" : ""}. The next page shows what differs between the two, step by step.</p>}
      />
      <RunList pipeline={pipeline} choose={(r) => (r.run_id === v.run_id ? undefined : `${runAddress(v)}/compare/${runKey(r)}`)} />
    </div>
  );
}

const plural = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;
const list = (all: string[]) => (all.length < 2 ? all.join("") : `${all.slice(0, -1).join(", ")} and ${all.at(-1)}`);

/** One line of a table with the two runs beside each other. */
interface Pair {
  name: string;
  label: ReactNode;
  a: ReactNode;
  b: ReactNode;
}

function Pairs({ label, first, runs, pairs }: { label: string; first: string; runs: [RunView, RunView]; pairs: Pair[] }) {
  const side = (key: "a" | "b", v: RunView) => ({
    key,
    label: (
      <Link to={runAddress(v)} className="font-mono text-link underline">
        {runName(v)}
      </Link>
    ),
    width: 2,
    cell: (p: Pair) => (
      <span data-side={key} className="block wrap-anywhere">
        {p[key]}
      </span>
    ),
  });
  return (
    <ScrollTable
      label={label}
      height="none"
      rows={pairs}
      rowKey={(p) => p.name}
      rowProps={(p) => ({ "data-pair": p.name })}
      columns={[{ key: "what", label: first, narrow: "title", width: 1.2, cell: (p) => <span className="wrap-anywhere text-ink-2">{p.label}</span> }, side("a", runs[0]), side("b", runs[1])]}
    />
  );
}

/** What each run is, so that a person knows which is which. */
function TheRuns({ a, b }: { a: RunView; b: RunView }) {
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const both = (name: string, label: string, of: (v: RunView) => ReactNode): Pair => ({ name, label, a: of(a), b: of(b) });
  const pairs = [
    ...(a.title || b.title ? [both("title", "Title", (v) => v.title ?? "–")] : []),
    both("state", "Status", (v) => <Badge tone={toneOf(v.state)}>{STATE[v.state] ?? v.state}</Badge>),
    both("verdict", "Sign-off", (v) => {
      const said = v.verdict?.verdict;
      return said ? <Badge tone={toneOfVerdict(said)}>{VERDICT[said.type]}</Badge> : "None";
    }),
    both("pipeline", "Pipeline", (v) => pipelineName(v.pipeline_version, v.pipeline)),
    both("started", "Started", (v) => {
      const by = who(v.started_by, accounts.data);
      return `${day(v.started_ms)}${by ? `, by ${by}` : ""}`;
    }),
  ];
  return (
    <Card title="The two runs" flush>
      <Pairs label="The two runs" first="" runs={[a, b]} pairs={pairs} />
    </Card>
  );
}

type Source = NonNullable<RunView["sources"]>[number];

function sheet(v: RunView, location: string | undefined): ReactNode {
  if (location === undefined) return <span className="text-muted">Not in this run</span>;
  const built = builtSheet(location);
  if (!built) return <Mono>{inPipeline(location) ?? location}</Mono>;
  return (
    <Link to={fileAddress(built, { run: runKey(v) })} className="text-link hover:underline">
      Built in the launch form
    </Link>
  );
}

/** Whether the two runs had one and the same plan: every step, setting, file
 * and row of a samplesheet. */
const samePlan = (a: RunView, b: RunView) => Boolean(a.plan_hash) && a.plan_hash === b.plan_hash;

/** The files and settings that are not the same in both runs. */
function inputPairs(a: RunView, b: RunView, compared: RunComparison): Pair[] {
  const by = (v: RunView) => new Map((v.sources ?? []).map((s) => [s.name, s]));
  const [inA, inB] = [by(a), by(b)];
  const show = (v: RunView, s: Source | undefined) =>
    s === undefined ? (
      <span className="text-muted">Not in this run</span>
    ) : s.digest ? (
      <Link to={fileAddress(s.digest, { run: runKey(v) })} title={s.location} className="font-mono text-link hover:underline">
        {inPipeline(s.location) ?? s.location}
      </Link>
    ) : (
      <>
        <Mono>{inPipeline(s.location) ?? s.location}</Mono> <span className="text-muted">(never copied)</span>
      </>
    );
  const files = [...new Set([...inA.keys(), ...inB.keys()])].flatMap((name) => {
    const [x, y] = [inA.get(name), inB.get(name)];
    // Two files with the same contents are the same input, wherever they were.
    if (x?.digest && x.digest === y?.digest) return [];
    // One that a run never copied has no contents here, but the plan has.
    if (samePlan(a, b) && !(x?.digest && y?.digest)) return [];
    return [{ name, label: name, a: show(a, x), b: show(b, y) }];
  });
  const value = (v: ParamValue | null | undefined) =>
    v === undefined ? <span className="text-muted">Not set</span> : v === null ? <span className="text-muted">Differs from row to row</span> : <Mono>{Array.isArray(v) ? v.join(", ") : String(v)}</Mono>;
  const setting = (step: string, k: string, x: ReactNode, y: ReactNode): Pair => ({
    name: `${step}.${k}`,
    label: (
      <>
        Setting {k} of {step}
      </>
    ),
    a: x,
    b: y,
  });
  const choice = (v: ParamValue | null | undefined) => (v == null ? <span className="text-muted">Not in this run</span> : <Mono>{settingWords(v)}</Mono>);
  const chosen = Object.entries(compared.settings ?? {}).map(([name, s]) => ({ name: `setting:${name}`, label: `Setting ${name}`, a: choice(s.a), b: choice(s.b) }));
  const steps = [...new Set([...Object.keys(a.settings ?? {}), ...Object.keys(b.settings ?? {})])];
  const settings = steps.flatMap((step) => {
    const [x, y] = [a.settings?.[step], b.settings?.[step]];
    // A step with no result in one run has no settings there to compare.
    if (!x || !y) return [];
    return [...new Set([...Object.keys(x), ...Object.keys(y)])].flatMap((k) => {
      // Said above, once for the whole run.
      if (k.startsWith("settings_") && k.slice("settings_".length) in (compared.settings ?? {})) return [];
      // A list is another one each time, so they are compared as text.
      return JSON.stringify(x[k]) === JSON.stringify(y[k]) ? [] : [setting(step, k, value(x[k]), value(y[k]))];
    });
  });
  // Those of a step that did not finish come from the pipelines.
  for (const [task, s] of Object.entries(compared.steps)) {
    if (s.status !== "unfinished") continue;
    for (const c of s.changes) {
      if (c.type !== "param") continue;
      const pair = setting(groupOf(task), c.name, value(c.a ?? undefined), value(c.b ?? undefined));
      if (!settings.some((p) => p.name === pair.name)) settings.push(pair);
    }
  }
  // Its contents are not known here, only where it was read from.
  const sheets = [...new Set([...Object.keys(a.samplesheets ?? {}), ...Object.keys(b.samplesheets ?? {})])].flatMap((name) => {
    const [x, y] = [a.samplesheets?.[name], b.samplesheets?.[name]];
    // One that came with each pipeline is among the pipeline's own files.
    const same = x === y || (x && y && inPipeline(x) && inPipeline(x) === inPipeline(y));
    return same ? [] : [{ name: `samplesheet:${name}`, label: `Samplesheet ${name}`, a: sheet(a, x), b: sheet(b, y) }];
  });
  const [p, q] = [a.pipeline_version?.tree, b.pipeline_version?.tree];
  const pipeline = p && q && p !== q ? [{ name: "pipeline-files", label: "The pipeline's own files", a: <Mono>{p.slice(0, 12)}</Mono>, b: <Mono>{q.slice(0, 12)}</Mono> }] : [];
  return [...pipeline, ...chosen, ...sheets, ...files, ...settings];
}

/** What may differ, and is not among the pairs, because elrio does not know. */
function notCompared(a: RunView, b: RunView, groups: Group[]): string[] {
  if (samePlan(a, b)) return [];
  const oneTree = a.pipeline_version?.tree !== undefined && a.pipeline_version.tree === b.pipeline_version?.tree;
  const sheets = Object.entries(a.samplesheets ?? {}).flatMap(([name, x]) => {
    const y = b.samplesheets?.[name];
    // One with a fingerprint in its address is known by it.
    const known = y === undefined || (builtSheet(x) && builtSheet(y)) || (oneTree && inPipeline(x) && inPipeline(x) === inPipeline(y));
    return known ? [] : [name];
  });
  const pipelines = (a.planned ?? []).length > 0 && (b.planned ?? []).length > 0;
  const open = pipelines ? [] : groups.filter((g) => g.status === "unfinished").map((g) => g.name);
  return [
    ...(sheets.length ? [`elrio doesn't compare the rows of samplesheets, so they may differ too: ${list(sheets)}.`] : []),
    ...(open.length ? [`The settings of steps that did not finish in both runs are not known: ${list(open)}.`] : []),
  ];
}

function WhatWentIn({ a, b, c, groups }: { a: RunView; b: RunView; c: RunComparison; groups: Group[] }) {
  const pairs = inputPairs(a, b, c);
  const unknown = notCompared(a, b, groups);
  const inSteps = groups.some((g) => g.tasks.some(([, s]) => s.changes.length > 0));
  const nothing = samePlan(a, b)
    ? "The same files went into both, and every step had the same settings."
    : unknown.length > 0
      ? `elrio found no input file that differs.${inSteps ? " What changed in the steps is below." : ""}`
      : inSteps
        ? "The same files went into both. What changed is in the steps below."
        : "elrio found nothing here that differs, but the two runs did not have the same plan.";
  return (
    <Card title="What went in" flush>
      {pairs.length === 0 ? (
        <p data-field={samePlan(a, b) ? "same-inputs" : "no-difference-found"} className="p-4 text-ink-2">
          {nothing}
        </p>
      ) : (
        <Pairs label="What went in" first="Not the same" runs={[a, b]} pairs={pairs} />
      )}
      {unknown.map((u) => (
        <p key={u} data-field="not-compared" className="border-t border-line px-4 py-2.5 text-ink-2">
          {u}
        </p>
      ))}
    </Card>
  );
}

/** Why a step is not the same, for one of its changes. */
function changeWords(c: Change, s: StepComparison): string {
  switch (c.type) {
    case "input": {
      const by = s.made_by?.[c.name] ?? [];
      return by.length ? `It read different results of ${list(by)}` : `Its input ${c.name} changed`;
    }
    case "param":
      return `Its setting ${c.name} changed (${c.a ?? "not set"} → ${c.b ?? "not set"})`;
    case "program":
      return `Its software changed (${c.a} → ${c.b})`;
    case "command":
      return "Its command changed";
    case "outputs":
      return "The files that it should make changed";
    case "sandbox":
      return "How elrio runs a step changed";
  }
}

const STATUS: Record<StepStatus, { label: string; tone: Tone }> = {
  same: { label: "Same files", tone: "ok" },
  reused: { label: "Reused", tone: "ok" },
  differs: { label: "Changed", tone: "warn" },
  differs_though_nothing_changed: { label: "Doesn't repeat", tone: "warn" },
  unfinished: { label: "Not finished", tone: "bad" },
  only_in_a: { label: "In one run", tone: "wait" },
  only_in_b: { label: "In one run", tone: "wait" },
};
/** The one that says most about a step whose rows didn't all go alike. */
const WORST: StepStatus[] = ["unfinished", "differs_though_nothing_changed", "differs", "only_in_a", "only_in_b", "reused", "same"];

const groupOf = (task: string) => task.split("[")[0] ?? task;
const isSame = (s: StepComparison) => s.status === "same" || s.status === "reused";
/** Another fingerprint can still give the same files. */
const sameFiles = (s: StepComparison) => Object.values(s.outputs).length > 0 && Object.values(s.outputs).every((o) => o.same);
/** Finished in both runs, with a file that is not the same. */
const otherFiles = (s: StepComparison) => (s.status === "differs" || s.status === "differs_though_nothing_changed") && Object.values(s.outputs).some((o) => !o.same);
const inOne = (s: StepComparison) => s.status === "only_in_a" || s.status === "only_in_b";

function endedIn(state: StepComparison["a_state"], name: string): string {
  switch (state) {
    case "committed":
    case "succeeded":
    case "reused":
      return `finished in ${name}`;
    case "failed":
      return `failed in ${name}`;
    case "cancelled":
      return `was cancelled in ${name}`;
    case "running":
    case "queued":
      return `has not finished in ${name}`;
    default:
      return `did not run in ${name}`;
  }
}

const capital = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/** Why one task is not the same in both runs. */
function reasons(s: StepComparison, names: [string, string], nameOf: (run: string) => string): string[] {
  switch (s.status) {
    case "same":
      return [];
    case "reused":
      return s.b_from === undefined || s.b_from === null ? [`Copied from ${nameOf(s.a_from ?? "")}`] : [`Copied from ${nameOf(s.b_from)}`];
    case "differs":
      return s.changes.map((c) => changeWords(c, s));
    case "differs_though_nothing_changed":
      return ["Nothing about it changed, so its tool gives other files each time", ...new Set(Object.values(s.outputs).flatMap((o) => o.warnings.map(capital)))];
    case "unfinished":
      return [capital(`${endedIn(s.a_state, names[0])}, ${endedIn(s.b_state, names[1])}`), ...s.changes.map((c) => changeWords(c, s))];
    case "only_in_a":
      return [`Only in ${names[0]}`];
    case "only_in_b":
      return [`Only in ${names[1]}`];
  }
}

/** One step, or all the rows of a step that runs once per row. */
interface Group {
  name: string;
  tasks: [string, StepComparison][];
  status: StepStatus;
}

/** The files that a task made in each run, where they differ. */
function Files({ task, s, a, b, names }: { task: string; s: StepComparison; a: RunView; b: RunView; names: [string, string] }) {
  const differ = Object.entries(s.outputs).filter(([, o]) => !o.same);
  return (
    <>
      {differ.map(([name, o]) => {
        const made = (v: RunView) => v.steps[task]?.outputs.find((f) => f.name === name)?.file_name;
        const file = made(b) || made(a) || name;
        const link = (v: RunView, digest: string | null | undefined, run: string) =>
          digest ? (
            <Link to={fileAddress(digest, { run: runKey(v), step: task })} aria-label={`${file} of ${run}`} className="font-mono text-link underline">
              {run}
            </Link>
          ) : (
            <span className="text-muted">not in {run}</span>
          );
        return (
          <span key={name} data-output={name} className="flex flex-wrap gap-x-2 text-xs">
            <Mono>{file}</Mono>
            {link(a, o.a, names[0])}
            {link(b, o.b, names[1])}
          </span>
        );
      })}
    </>
  );
}

/** How many rows are listed under a step at once. */
const ROWS = 20;

function Steps({ c, a, b, names, groups }: { c: RunComparison; a: RunView; b: RunView; names: [string, string]; groups: Group[] }) {
  const nameOf = (run: string) => c.numbers[run] ?? run.slice(0, 12);
  return (
    <Card title="Steps" flush>
      <ScrollTable
        label="Steps"
        height="none"
        rows={groups}
        rowKey={(g) => g.name}
        rowProps={(g) => ({ "data-step": g.name, "data-status": g.status })}
        empty="Neither run has a step yet."
        columns={[
          { key: "step", label: "Step", narrow: "title", width: 1.2, cell: (g) => <span className="font-mono font-semibold wrap-anywhere">{g.name}</span> },
          {
            key: "status",
            label: "Compared",
            width: 1.2,
            cell: (g) => (
              <span className="grid justify-items-start gap-1">
                <Badge tone={STATUS[g.status].tone}>{STATUS[g.status].label}</Badge>
                {(g.tasks.length > 1 || g.tasks[0]?.[0] !== g.name) && (
                  <span data-field="rows" className="text-xs text-muted">
                    {g.tasks.filter(([, s]) => isSame(s)).length} of {plural(g.tasks.length, "row")} the same
                  </span>
                )}
              </span>
            ),
          },
          {
            key: "why",
            label: "Why",
            narrow: "whole",
            width: 3.6,
            cell: (g) => {
              const [only] = g.tasks;
              const one = g.tasks.length === 1 && only?.[0] === g.name;
              const why = [...new Set(g.tasks.flatMap(([, s]) => reasons(s, names, nameOf)))];
              const other = g.tasks.filter(([, s]) => !isSame(s));
              const outside = [...new Set(g.tasks.flatMap(([, s]) => outsideWords(s)))];
              return (
                <span className="grid gap-1">
                  {why.slice(0, 5).map((w) => (
                    <span key={w} data-field="why" className="wrap-anywhere text-ink-2">
                      {w}.
                    </span>
                  ))}
                  {why.length > 5 && <span className="text-xs text-muted">And {plural(why.length - 5, "more reason")}, in the rows below.</span>}
                  {g.status === "differs" && g.tasks.every(([, s]) => isSame(s) || sameFiles(s)) && (
                    <span data-field="same-files" className="text-ok-ink">
                      It still made the same files.
                    </span>
                  )}
                  {outside.slice(0, 1).map((w) => (
                    <span key={w} className="text-xs text-muted">
                      {w}
                    </span>
                  ))}
                  {one && only && <Files task={only[0]} s={only[1]} a={a} b={b} names={names} />}
                  {!one && other.length > 0 && (
                    <details>
                      <summary className="text-link">{plural(other.length, "row")} not the same</summary>
                      <ul className="mt-1 grid gap-2">
                        {other.slice(0, ROWS).map(([task, s]) => (
                          <li key={task} data-task={task} className="grid gap-0.5">
                            <span className="font-mono text-xs font-semibold wrap-anywhere">{task.slice(g.name.length + 1, -1)}</span>
                            {why.length > 1 && <span className="text-xs text-ink-2">{reasons(s, names, nameOf).join(". ")}.</span>}
                            <Files task={task} s={s} a={a} b={b} names={names} />
                          </li>
                        ))}
                      </ul>
                      {other.length > ROWS && (
                        <p className="mt-2 text-xs text-muted">
                          And {(other.length - ROWS).toLocaleString("en-US")} more. <Mono>{`elrio compare ${names[0]} ${names[1]}`}</Mono> lists them all.
                        </p>
                      )}
                    </details>
                  )}
                </span>
              );
            },
          },
        ]}
      />
    </Card>
  );
}

/** What a run asked for says nothing about its results, but explains why one
 * ran out of memory. */
function outsideWords(s: StepComparison): string[] {
  const { cpus, memory_mb } = s.outside ?? {};
  const parts = [
    ...(cpus ? [`CPUs ${cpus[0]} → ${cpus[1]}`] : []),
    ...(memory_mb ? [`memory ${megabytes(Number(memory_mb[0]))} → ${megabytes(Number(memory_mb[1]))}`] : []),
  ];
  return parts.length ? [`It asked for other ${parts.join(" and ")}, which doesn't change results.`] : [];
}

/** The answer in one line: whether the two runs gave the same files. */
function Outcome({ groups, going, more }: { groups: Group[]; going: string[]; more: string[] }) {
  const named = (of: (s: StepComparison) => boolean) => groups.filter((g) => g.tasks.some(([, s]) => of(s))).map((g) => g.name);
  const other = named(otherFiles);
  const open = named((s) => s.status === "unfinished");
  const alone = named(inOne);
  const both = named((s) => s.status !== "unfinished" && !inOne(s));
  const same = groups.length > 0 && other.length + open.length + alone.length + more.length === 0;
  const notes = [
    { is: open, text: `Not finished in both runs: ${list(open)}.` },
    { is: alone, text: `In only one of the runs, or with rows that are: ${list(alone)}.` },
    { is: more, text: `${list(more)} did not get to every step, and elrio doesn't know which are missing here.` },
    { is: going, text: `${list(going)} ${going.length === 1 ? "has" : "have"} not ended yet. Load this page again to compare what has finished by then.` },
  ].filter((n) => n.is.length > 0);
  const title = same
    ? "Both runs made the same files in every step"
    : other.length > 0
      ? `${other.length} of ${plural(groups.length, "step")} made different files: ${list(other)}`
      : both.length === 0
        ? "No step finished in both runs, so there is nothing to compare"
        : "No files differ in what finished in both runs";
  return (
    <div data-field="outcome">
      <Banner tone={same ? "ok" : "warn"} title={title}>
        {notes.length > 0 && (
          <div className="grid gap-1 px-4 py-2.5 text-ink-2">
            {notes.map((n) => (
              <p key={n.text}>{n.text}</p>
            ))}
          </div>
        )}
      </Banner>
    </div>
  );
}

export function Compare() {
  const { run = "", other = "" } = useParams();
  const first = useFetch(`run:${run}`, (signal) => getRun(run, signal));
  const second = useFetch(`run:${other}`, (signal) => getRun(other, signal));
  const compared = useFetch(`compare:${run}:${other}`, (signal) => compareRuns(run, other, signal));
  if (first.error) return <ErrorPage error={first.error} what="run" name={run} on={seeRuns} />;
  if (second.error) return <ErrorPage error={second.error} what="run" name={other} on={seeRuns} />;
  if (compared.error) return <ErrorPage error={compared.error} what="comparison" name={`${run} and ${other}`} on={seeRuns} />;
  const [a, b, c] = [first.data, second.data, compared.data];
  if (!a || !b || !c) return <Loading />;
  const names: [string, string] = [runName(a), runName(b)];

  // In the order they run in: the first run's, then what only the other has.
  const order = [...new Set([...shapeOf(a).order, ...shapeOf(b).order])];
  const tasks = new Map<string, [string, StepComparison][]>(order.map((g) => [g, []]));
  for (const [task, s] of Object.entries(c.steps)) {
    const group = groupOf(task);
    tasks.set(group, [...(tasks.get(group) ?? []), [task, s]]);
  }
  const groups: Group[] = [...tasks]
    .filter(([, all]) => all.length > 0)
    .map(([name, all]) => ({ name, tasks: all, status: WORST.find((w) => all.some(([, s]) => s.status === w)) ?? "same" }));
  const going = [a, b].filter((v) => isGoing(v.state));
  const more = [a, b].filter((v) => c.may_have_more?.includes(v.run_id) && !going.includes(v));
  return (
    <div className="grid gap-4">
      <PageHeader
        crumbs={[...crumbs(a), { label: "Compare", to: `${runAddress(a)}/compare` }, { label: names[1] }]}
        title={`${names[0]} and ${names[1]}`}
        actions={<Button to={`${runAddress(a)}/compare`}>Choose another run</Button>}
      />
      <Outcome groups={groups} going={[...new Set(going.map(runName))]} more={[...new Set(more.map(runName))]} />
      <TheRuns a={a} b={b} />
      <WhatWentIn a={a} b={b} c={c} groups={groups} />
      <Steps c={c} a={a} b={b} names={names} groups={groups} />
    </div>
  );
}

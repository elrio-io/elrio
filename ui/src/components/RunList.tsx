// The runs of the whole install, of a project or of an analysis, in one table
// with the same filters (ARCHITECTURE.md §15). The server does the
// filtering, because the page holds only some of the runs. The list refreshes
// by itself: every 2 seconds while any run is running, else every 10.
import { useEffect, useRef, useState } from "react";
import { Link } from "react-router";
import {
  allowed,
  analysisAddress,
  countRuns,
  fileRun,
  getPermissions,
  listAccounts,
  listAnalyses,
  listProjects,
  listRuns,
  projectAddress,
  runAddress,
  runChoices,
  runKey,
  runName,
  type ProjectView,
  type RunCounts,
  type RunQuery,
  type RunSummary,
} from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { agreedBy, day, dayOnly, duration, pipelineName, toneOf, toneOfVerdict, VERDICT, verdictWords, who } from "../lib/format";
import { cx } from "../lib/cx";
import { SIGN_OFF, STARTED, STATE, useRunFilters } from "../lib/runFilters";
import { useOpen } from "../lib/useOpen";
import { Loading, Problem } from "./common";
import { NotUpdating } from "./NotUpdating";
import { Badge } from "./ui/Badge";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";
import { DataTable, type DataColumn } from "./ui/DataTable";
import { FilterMenu, OPEN_LIST } from "./ui/FilterMenu";

const dateClass = "min-w-0 rounded-md border border-line-strong bg-surface px-2 py-1 text-sm text-ink";

function took(r: RunSummary, now: number): string {
  // A lost run never ended: how long it ran is not known.
  if (r.started_ms == null || (r.state === "lost" && r.ended_ms == null)) return "–";
  return duration((r.ended_ms ?? now) - r.started_ms);
}

/** How far a run got, such as "192 of 196 tasks, 3 failed". */
function progress(r: RunSummary): string {
  const s = r.steps;
  // Such as a run whose only step runs for some of its rows.
  if (s.total === 0 && s.at_least) return "Number of tasks not known yet";
  const parts = [`${s.done + s.reused} of ${s.at_least ? "at least " : ""}${s.total} ${s.total === 1 ? "task" : "tasks"}`];
  if (s.running) parts.push(`${s.running} running`);
  if (s.queued) parts.push(`${s.queued} waiting for a machine`);
  if (s.failed) parts.push(`${s.failed} failed`);
  if (s.cancelled) parts.push(`${s.cancelled} cancelled`);
  return parts.join(", ");
}

/** Asks for what is typed once the typing pauses. */
function Search({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  const [text, setText] = useState(value);
  // What this box asked for last: another value came from elsewhere, such as
  // "Clear all".
  const sent = useRef(value);
  const change = useRef(onChange);
  change.current = onChange;
  useEffect(() => {
    if (value === sent.current) return;
    sent.current = value;
    setText(value);
  }, [value]);
  useEffect(() => {
    if (text.trim() === sent.current) return;
    const wait = setTimeout(() => {
      sent.current = text.trim();
      change.current(sent.current);
    }, 300);
    return () => clearTimeout(wait);
  }, [text]);
  return (
    <input
      type="search"
      aria-label="Search by name or title"
      placeholder="Search name or title"
      value={text}
      onChange={(e) => setText(e.target.value)}
      className="min-w-0 flex-1 basis-32 rounded-md border border-line-strong bg-surface px-2 py-1.5 text-sm text-ink"
    />
  );
}

/** Its name, with the version in grey: many rows have the same name. */
function PipelineOf({ run: r }: { run: RunSummary }) {
  const name = r.pipeline_version?.name ?? r.pipeline;
  if (!name) return pipelineName(r.pipeline_version, r.pipeline);
  return (
    <>
      {name} <span className="text-muted">{r.pipeline_version?.name ? r.pipeline_version.version : "draft"}</span>
    </>
  );
}

/** The columns, and those that show until a person chooses others. */
const COLUMNS = ["title", "pipeline", "project", "state", "started_by", "started", "took", "analysis", "ended", "tasks"];
const USUAL = ["title", "pipeline", "project", "state", "started_by", "started", "took"];
const KEPT = "elrio.runs.columns";

/** Which columns show, as this browser remembers it. */
function useColumns() {
  const [shown, setShown] = useState<string[]>(() => {
    try {
      const kept: unknown = JSON.parse(localStorage.getItem(KEPT) ?? "null");
      return Array.isArray(kept) ? COLUMNS.filter((c) => kept.includes(c)) : USUAL;
    } catch {
      return USUAL;
    }
  });
  const show = (columns: string[]) => {
    setShown(columns);
    try {
      localStorage.setItem(KEPT, JSON.stringify(columns));
    } catch {
      // A browser that keeps nothing shows the usual ones next time.
    }
  };
  return { shown, show };
}

/** The orders to choose from where there are no headers to press. */
const ORDERS = [
  { label: "Newest first", order: { by: "started", down: true } },
  { label: "Oldest first", order: { by: "started", down: false } },
  { label: "Longest first", order: { by: "took", down: true } },
  { label: "Shortest first", order: { by: "took", down: false } },
];

/** What the button says of two dates, or of one. */
function datesSaid(from: string, to: string): string | undefined {
  if (from && to) return `${dayOnly(from)} to ${dayOnly(to)}`;
  if (from) return `from ${dayOnly(from)}`;
  return to ? `until ${dayOnly(to)}` : undefined;
}

const plural = (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "run" : "runs"}`;
const listed = (names: string[]) => (names.length < 2 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`);

/** What became of moving runs, with a way back. */
interface Moved {
  words: string;
  /** Each run that moved, where it was, and where it is now. */
  back?: Move[];
  /** Nothing could be asked of the server, so the runs stay ticked. */
  failed?: boolean;
}

/** Projects by their keys, and "" for none. */
interface Move {
  run: RunSummary;
  to: string;
  /** Only if it is still in this project. */
  from?: string;
}

/** These runs as they are now, those that still fit `q`. */
async function runsNow(q: RunQuery, ids: string[], signal?: AbortSignal): Promise<RunSummary[]> {
  // An address can't be of any length.
  const parts = Array.from({ length: Math.ceil(ids.length / 100) }, (_, i) => ids.slice(i * 100, (i + 1) * 100));
  return (await Promise.all(parts.map((run) => listRuns({ ...q, run, limit: run.length }, signal)))).flat();
}

/** What can be done with the ticked runs. */
function WithTicked({
  within,
  ticked,
  projects,
  mayMove,
  onMoved,
  onClear,
}: {
  /** What the list holds: a run that has left it is not moved. */
  within: RunQuery;
  ticked: RunSummary[];
  projects: ProjectView[];
  mayMove: boolean;
  onMoved: (m: Moved) => void;
  onClear: () => void;
}) {
  const { open, setOpen, box, button } = useOpen();
  const [busy, setBusy] = useState(false);
  // The one that ran first is on the left of the comparison.
  const [a, b] = [...ticked].sort((x, y) => (x.started_ms ?? 0) - (y.started_ms ?? 0));
  const move = async (project: string, name?: string) => {
    setOpen(false);
    setBusy(true);
    onMoved(await moveRuns(
      within,
      ticked.map((run) => ({ run, to: project })),
      (n) => (name ? `Moved ${plural(n)} to ${name}.` : `Took ${plural(n)} out of ${n === 1 ? "its project" : "their projects"}.`),
      name,
    ));
    setBusy(false);
  };
  return (
    <div role="group" aria-label="The ticked runs" className="flex flex-wrap items-center gap-2">
      <span className="text-muted">{ticked.length} ticked</span>
      {a && b && ticked.length === 2 ? (
        <Button to={`${runAddress(a)}/compare/${runKey(b)}`}>Compare</Button>
      ) : (
        <>
          <Button disabled>Compare</Button>
          <span className="text-xs text-muted">Tick two runs to compare them</span>
        </>
      )}
      {mayMove && (
        <div ref={box} className="relative">
          <button
            ref={button}
            type="button"
            aria-expanded={open}
            disabled={busy}
            onClick={() => setOpen(!open)}
            className="inline-flex items-center gap-1.5 rounded-md border border-line-strong bg-surface px-3 py-1.5 font-medium text-ink hover:bg-subtle disabled:opacity-50"
          >
            {busy ? "Moving" : "Move to a project"} <span aria-hidden="true">▾</span>
          </button>
          {open && (
            <ul aria-label="Projects" className={cx(OPEN_LIST, "sm:right-auto sm:left-0")}>
              {[...projects.map((p) => ({ key: p.key, name: p.name })), { key: "", name: undefined }].map((p) => (
                <li key={p.key}>
                  <button type="button" onClick={() => void move(p.key, p.name)} className="w-full rounded-md px-2 py-1.5 text-left wrap-anywhere hover:bg-subtle">
                    {p.name ?? "No project"}
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      <Button variant="quiet" onClick={onClear}>
        Untick
      </Button>
    </div>
  );
}

/** Moves runs one by one, and says which could not be moved and why. Where
 * each is now comes from the server, because a row can be old: it may have
 * been ticked on another page a while ago. */
async function moveRuns(within: RunQuery, moves: Move[], done: (n: number) => string, name = ""): Promise<Moved> {
  let fresh: RunSummary[];
  try {
    fresh = await runsNow(
      within,
      moves.map((m) => m.run.run_id),
    );
  } catch (e) {
    return { words: `Nothing was moved: ${e instanceof Error ? e.message : String(e)}.`, failed: true };
  }
  const byId = new Map(fresh.map((r) => [r.run_id, r]));
  const back: Move[] = [];
  const stayed: Record<"left" | "since" | "filed" | "there", string[]> = { left: [], since: [], filed: [], there: [] };
  const refused: string[] = [];
  for (const { run, to, from } of moves) {
    const now = byId.get(run.run_id);
    const at = now?.project ?? "";
    if (!now) stayed.left.push(runName(run));
    else if (from !== undefined && at !== from) stayed.since.push(runName(run));
    else if (at === to) stayed.there.push(runName(run));
    else if (now.analysis != null) stayed.filed.push(runName(run));
    else {
      try {
        await fileRun(run.run_id, to);
        back.push({ run: now, to: at, from: to });
      } catch (e) {
        refused.push(`${runName(run)} could not be moved: ${e instanceof Error ? e.message : String(e)}.`);
      }
    }
  }
  const was = (names: string[]) => (names.length === 1 ? "is" : "are");
  const parts: string[] = [];
  if (back.length) parts.push(done(back.length));
  if (stayed.there.length) parts.push(`${listed(stayed.there)} ${was(stayed.there)} in ${name || "no project"} already.`);
  if (stayed.filed.length) parts.push(`${listed(stayed.filed)} stayed: a run in an analysis is in the analysis's project, so move the analysis.`);
  if (stayed.left.length) parts.push(`${listed(stayed.left)} stayed: this list no longer has ${stayed.left.length === 1 ? "it" : "them"}.`);
  if (stayed.since.length) parts.push(`${listed(stayed.since)} stayed: someone has moved ${stayed.since.length === 1 ? "it" : "them"} since.`);
  return { words: [...parts, ...refused].join(" "), back: back.length ? back : undefined };
}

export function RunList({
  project,
  analysis,
  pipeline,
  nameOf,
  choose,
}: {
  /** Only a project's runs, by its key. */
  project?: string;
  /** Only an analysis's runs, by its number. */
  analysis?: number;
  /** Only a pipeline's runs, by its name. */
  pipeline?: string;
  /** A run's name from its ID, where the page knows it. */
  nameOf?: (run: string) => string;
  /** Where a run's name leads, where the list is there to choose one; nowhere
   * for one that can't be chosen. */
  choose?: (r: RunSummary) => string | undefined;
}) {
  const { filters: f, order, page, size, query, asked, set, setOrder, setPage, setSize, clear } = useRunFilters(pipeline);
  const here = { project: project === undefined ? undefined : [project], analysis, pipeline: pipeline === undefined ? undefined : [pipeline] };
  const everywhere = project === undefined && analysis === undefined;
  const all: RunQuery = { ...query, ...(everywhere ? {} : { project: here.project, analysis }) };
  const { shown, show } = useColumns();
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  // Only that column needs their names.
  const withAnalyses = analysis === undefined && shown.includes("analysis");
  const analyses = useFetch(`analyses:${withAnalyses}`, (signal) => (withAnalyses ? listAnalyses(signal) : Promise.resolve([])));
  const asking = { ...all, order: asked, skip: (page - 1) * size, limit: size };
  const list = useFetch(`runs:${JSON.stringify(asking)}`, (signal) => listRuns(asking, signal));
  // How many there are of each: the rows shown cannot say.
  const narrowed = JSON.stringify(all);
  const counts = useFetch(`run-counts:${narrowed}`, (signal) => countRuns(all, signal));
  const choices = useFetch(`run-choices:${JSON.stringify(here)}`, (signal) => runChoices(here, signal));
  // While the answer to another choice is on its way, the rows before it
  // stay, dimmed, so that the page doesn't jump.
  const before = useRef<RunSummary[]>(undefined);
  if (list.data) before.current = list.data;
  const runs = list.data ?? before.current ?? [];
  const lastCounts = useRef<RunCounts>(undefined);
  if (counts.data) lastCounts.current = counts.data;
  const n = counts.data ?? lastCounts.current;
  const running = (n?.running ?? 0) > 0 || runs.some((r) => r.state === "running");
  useInterval(list.poll, running ? 2_000 : 10_000, list.data !== undefined);
  useInterval(counts.poll, 10_000, true);
  // A run that started or ended changes them at once.
  const states = runs.map((r) => `${r.run_id}:${r.state}`).join();
  const newest = runs[0]?.run_id;
  const recount = counts.reload;
  const rechoose = choices.reload;
  useEffect(() => {
    if (states) recount();
  }, [states, recount]);
  useEffect(() => {
    if (newest) rechoose();
  }, [newest, rechoose]);

  /** The ticked runs, on any page of the same filters: another filter would
   * hide some of them, and what is done to them must be seen. */
  const [ticks, setTicks] = useState<{ of: string; runs: RunSummary[] }>({ of: narrowed, runs: [] });
  const kept = ticks.of === narrowed ? ticks.runs : [];
  // Those not among the rows are on another page, or have left the list, as
  // one that ends leaves the list of running ones. The server knows which.
  const away = kept.filter((t) => !runs.some((r) => r.run_id === t.run_id)).map((t) => t.run_id);
  const elsewhere = useFetch(`ticked:${narrowed}:${away.join()}`, (signal) => runsNow(all, away, signal));
  useInterval(elsewhere.poll, running ? 2_000 : 10_000, away.length > 0);
  const known = new Map([...kept, ...(elsewhere.data ?? []), ...runs].map((r) => [r.run_id, r]));
  const gone = elsewhere.data ? away.filter((id) => !elsewhere.data?.some((r) => r.run_id === id)) : [];
  const ticked = kept.filter((t) => !gone.includes(t.run_id)).map((t) => known.get(t.run_id) ?? t);
  const tick = (keys: string[]) => setTicks({ of: narrowed, runs: keys.flatMap((k) => known.get(k) ?? []) });
  // A run that has left the list doesn't come back ticked.
  useEffect(() => {
    if (gone.length) setTicks({ of: narrowed, runs: ticked });
  });
  const [moved, setMoved] = useState<Moved>();
  const afterMove = (m: Moved) => {
    setMoved(m);
    if (!m.failed) tick([]);
    list.reload();
    recount();
  };
  const undo = async () => {
    const moves = moved?.back ?? [];
    const undone = await moveRuns({}, moves, (n) => (n === moves.length ? "Moved back." : `Moved ${plural(n)} back.`));
    // It can be tried again if the server couldn't be asked, and not undone.
    afterMove({ ...undone, back: undone.failed ? moves : undefined });
  };

  const now = Date.now();
  const byState = n && { running: n.running, succeeded: n.succeeded, failed: n.failed, cancelled: n.cancelled, lost: n.lost };
  const found = byState && (f.status.length ? f.status.reduce((sum, s) => sum + byState[s as keyof typeof byState], 0) : n.total);
  // The last page can empty under the reader, and an address can name one
  // that isn't there.
  const lastPage = Math.max(1, Math.ceil((found ?? 0) / size));
  const beyond = list.data?.length === 0 && counts.data !== undefined && page > lastPage;
  useEffect(() => {
    if (beyond) setPage(lastPage);
  });
  const projectName = (k?: string | null) => (k === "-" ? "No project" : (projects.data?.find((p) => p.key === k)?.name ?? k ?? "–"));
  const pipelines = choices.data?.pipelines ?? [];
  /** Each choice with how many runs it would give. */
  const counted = (of: { value: string; label: string }[], by?: Record<string, number>) => of.map((o) => ({ ...o, count: by && (by[o.value] ?? 0) }));

  /** Whether the two dates are open to be filled in. */
  const [dates, setDates] = useState(false);
  const between = !f.started && (dates || !!f.from || !!f.to);
  const filtered =
    !!f.search || !!f.started || !!f.from || !!f.to || dates || f.status.length + f["sign-off"].length + f.by.length + f.version.length + (everywhere ? f.project.length : 0) + (pipeline ? 0 : f.pipeline.length) > 0;
  /** Goes up with "Clear all", which also drops what is typed and not asked for yet. */
  const [cleared, setCleared] = useState(0);
  const clearAll = () => {
    setCleared((c) => c + 1);
    setDates(false);
    clear();
  };

  if (n?.total === 0 && runs.length === 0 && !filtered) {
    return (
      <Card>
        <p className="text-muted">
          No runs {project === "-" ? "outside projects " : project ? "in this project " : analysis ? "in this analysis " : pipeline ? "of this pipeline " : ""}yet.
          {analysis ? " Add one from its own page, or with elrio runs file." : ""}
        </p>
      </Card>
    );
  }

  const mayMove = allowed(permissions.data, "file-run");
  const analysisName = (key: number) => analyses.data?.find((a) => a.number === key)?.name ?? `Analysis ${key}`;
  const columns: DataColumn<RunSummary>[] = [
    {
      key: "name",
      label: "Run",
      narrow: "title",
      width: 112,
      sort: "up",
      cell: (r) => {
        const to = choose ? choose(r) : runAddress(r);
        const name = (
          <span data-field="number" className="font-mono font-semibold whitespace-nowrap text-ink">
            {runName(r)}
          </span>
        );
        return to ? (
          <Link to={to} className="hover:underline">
            {name}
          </Link>
        ) : (
          <span className="grid gap-0.5">
            {name}
            <span className="text-xs text-muted">The run you chose first</span>
          </span>
        );
      },
    },
    {
      key: "title",
      label: "Title",
      narrow: "whole",
      width: 148,
      grows: true,
      sort: "up",
      cell: (r) =>
        r.title && (
          <span data-field="title" className="wrap-break-word text-ink-2">
            {r.title}
          </span>
        ),
    },
    {
      key: "pipeline",
      label: pipeline ? "Version" : "Pipeline",
      width: pipeline ? 80 : 120,
      sort: "up",
      cell: (r) => (
        <span data-field="pipeline" className="block wrap-anywhere text-ink-2">
          {pipeline ? (r.pipeline_version?.version ?? "draft") : <PipelineOf run={r} />}
        </span>
      ),
    },
    ...(everywhere
      ? [
          {
            key: "project",
            label: "Project",
            width: 100,
            sort: "up" as const,
            cell: (r: RunSummary) =>
              r.project ? (
                <Link to={projectAddress(r.project)} data-field="project" className="block wrap-anywhere text-ink-2 hover:underline">
                  {projectName(r.project)}
                </Link>
              ) : (
                <span data-field="project" className="text-ink-2">
                  –
                </span>
              ),
          },
        ]
      : []),
    {
      key: "state",
      label: "Status",
      narrow: "whole",
      width: 166,
      sort: "up",
      cell: (r) => {
        const said = r.verdict?.verdict;
        return (
          <span className="grid gap-1">
            <span className="flex flex-wrap gap-1">
              <span data-field="state">
                <Badge tone={toneOf(r.state)}>{STATE[r.state] ?? r.state}</Badge>
              </span>
              {said && (
                <span data-field="verdict" title={verdictWords(said, nameOf)}>
                  <Badge tone={toneOfVerdict(said)}>{VERDICT[said.type]}</Badge>
                </span>
              )}
            </span>
            {/* One that succeeded did all its tasks. */}
            {r.state !== "succeeded" && (
              <span data-field="progress" className="text-xs text-muted">
                {progress(r)}
              </span>
            )}
            {/* In an analysis, this is what tells its runs apart. */}
            {analysis !== undefined && said && said.type !== "accepted" && (
              <span data-field="verdict-words" className="text-xs wrap-anywhere text-ink-2">
                {verdictWords(said, nameOf)}
              </span>
            )}
          </span>
        );
      },
    },
    {
      key: "started_by",
      label: "Started by",
      width: 96,
      sort: "up",
      cell: (r) => (
        <span data-field="by" className="block truncate text-ink-2" title={agreedBy(r.approved_by, accounts.data)}>
          {who(r.started_by, accounts.data) ?? "–"}
        </span>
      ),
    },
    {
      key: "started",
      label: "Started",
      width: 146,
      sort: "down",
      cell: (r) => (
        <span data-field="started" className="text-ink-2">
          {day(r.started_ms)}
        </span>
      ),
    },
    {
      key: "took",
      label: "Took",
      width: 76,
      align: "end",
      sort: "down",
      cell: (r) => (
        <span data-field="took" className="text-ink-2 tabular-nums">
          {took(r, now)}
        </span>
      ),
    },
    ...(analysis === undefined
      ? [
          {
            key: "analysis",
            label: "Analysis",
            width: 150,
            sort: "up" as const,
            cell: (r: RunSummary) => (
              <span data-field="analysis" className="block wrap-anywhere text-ink-2">
                {r.analysis == null ? "–" : <Link to={analysisAddress(r.analysis)} className="hover:underline">{analysisName(r.analysis)}</Link>}
              </span>
            ),
          },
        ]
      : []),
    {
      key: "ended",
      label: "Ended",
      width: 146,
      sort: "down",
      cell: (r) => (
        <span data-field="ended" className="text-ink-2">
          {r.ended_ms == null ? "–" : day(r.ended_ms)}
        </span>
      ),
    },
    {
      key: "tasks",
      label: "Tasks",
      width: 190,
      cell: (r) => (
        <span data-field="tasks" className="text-ink-2">
          {progress(r)}
        </span>
      ),
    },
  ];
  const optional = columns.filter((c) => c.key !== "name");
  const hidden = optional.filter((c) => !shown.includes(c.key)).map((c) => c.key);

  return (
    <div className="grid gap-3">
      <NotUpdating late={list.late ?? counts.late} />
      <div role="search" aria-label="Filter the runs" className="flex flex-wrap items-center gap-2 text-sm">
        <Search key={cleared} value={f.search} onChange={(search) => set({ search })} />
        <FilterMenu
          label="Status"
          chosen={f.status}
          onChange={(status) => set({ status })}
          choices={counted(
            Object.entries(STATE).map(([value, label]) => ({ value, label })),
            byState,
          )}
        />
        {!pipeline && (
          <FilterMenu
            label="Pipeline"
            chosen={f.pipeline}
            onChange={(names) => set({ pipeline: names, version: [] })}
            choices={counted(
              pipelines.map((p) => ({ value: p.name, label: p.name })),
              n?.pipelines,
            )}
          />
        )}
        {f.pipeline.length === 1 && (
          <FilterMenu
            label="Version"
            chosen={f.version}
            onChange={(version) => set({ version })}
            choices={counted(
              (pipelines.find((p) => p.name === f.pipeline[0])?.versions ?? []).map((v) => ({ value: v.version, label: v.version })),
              n?.versions,
            )}
          />
        )}
        {everywhere && (
          <FilterMenu
            label="Project"
            chosen={f.project}
            onChange={(p) => set({ project: p })}
            choices={counted([...(projects.data ?? []).map((p) => ({ value: p.key, label: p.name })), { value: "-", label: "No project" }], n?.projects)}
          />
        )}
        <FilterMenu
          label="Sign-off"
          chosen={f["sign-off"]}
          onChange={(v) => set({ "sign-off": v })}
          choices={counted(
            Object.entries(SIGN_OFF).map(([value, label]) => ({ value, label })),
            n?.sign_offs,
          )}
        />
        <FilterMenu
          label="Started by"
          chosen={f.by}
          onChange={(by) => set({ by })}
          choices={counted(
            (choices.data?.started_by ?? []).map((by) => ({ value: by.key, label: who(by.actor, accounts.data) ?? by.key })),
            n?.started_by,
          )}
        />
        <FilterMenu
          label="Started"
          any="Any date"
          chosen={f.started ? [f.started] : between ? ["between"] : []}
          onChange={([v = ""]) => {
            setDates(v === "between");
            set({ started: v === "between" ? "" : v, from: "", to: "" });
          }}
          choices={[
            ...Object.entries(STARTED).map(([value, label]) => ({ value, label })),
            { value: "between", label: "Between two dates", said: datesSaid(f.from, f.to) },
          ]}
        >
          {between && (
            <div className="grid gap-1.5 px-2 py-1.5 text-ink-2">
              <label className="flex items-center justify-between gap-2">
                From
                <input type="date" aria-label="Started from" value={f.from} max={f.to || undefined} onChange={(e) => set({ from: e.target.value })} className={dateClass} />
              </label>
              <label className="flex items-center justify-between gap-2">
                To
                <input type="date" aria-label="Started until" value={f.to} min={f.from || undefined} onChange={(e) => set({ to: e.target.value })} className={dateClass} />
              </label>
            </div>
          )}
        </FilterMenu>
        {filtered && (
          <Button variant="quiet" onClick={clearAll}>
            Clear all
          </Button>
        )}
      </div>
      <div className="flex min-h-9 flex-wrap items-center gap-x-4 gap-y-2 text-sm">
        <span data-field="how-many" role="status" className="font-semibold">
          {found === undefined ? "" : plural(found)}
        </span>
        {ticked.length > 0 && (
          <WithTicked within={all} ticked={ticked} projects={projects.data ?? []} mayMove={mayMove} onMoved={afterMove} onClear={() => tick([])} />
        )}
        <div className="ml-auto">
          <FilterMenu
            label="Columns"
            plain
            chosen={optional.filter((c) => shown.includes(c.key)).map((c) => c.key)}
            // Those that this list doesn't have stay as they were for the others.
            onChange={(keys) => show(COLUMNS.filter((c) => (optional.some((o) => o.key === c) ? keys.includes(c) : shown.includes(c))))}
            choices={optional.map((c) => ({ value: c.key, label: c.label }))}
          >
            <Button variant="quiet" onClick={() => show(USUAL)}>
              Back to the usual columns
            </Button>
          </FilterMenu>
        </div>
      </div>
      <div role="status" className={moved ? "flex flex-wrap items-center gap-2 rounded-md bg-subtle px-3 py-2 text-sm" : "sr-only"}>
        {moved && (
          <>
            <span className="min-w-0 wrap-anywhere">{moved.words}</span>
            {moved.back && <Button onClick={() => void undo()}>Undo</Button>}
            <Button variant="quiet" onClick={() => setMoved(undefined)}>
              Close
            </Button>
          </>
        )}
      </div>
      {list.error && <Problem error={list.error} />}
      {counts.error && !list.error && <Problem error={counts.error} />}
      {!list.data && !before.current && !list.error && <Loading />}
      {(list.data ?? before.current) && !list.error && (
        <Card label="Runs" flush>
          <DataTable
            label="Runs"
            rows={runs}
            rowKey={(r) => r.run_id}
            rowName={runName}
            rowProps={(r) => ({ "data-run": r.run_id })}
            empty="No runs match these filters."
            columns={columns}
            hidden={hidden}
            order={order}
            onOrder={setOrder}
            orders={ORDERS}
            // Choosing a run to compare with is one press on its name.
            ticked={ticked.map((r) => r.run_id)}
            onTicked={choose ? undefined : tick}
            pages={{ page, size, total: found, onPage: setPage, onSize: setSize }}
            stale={!list.data}
          />
        </Card>
      )}
    </div>
  );
}

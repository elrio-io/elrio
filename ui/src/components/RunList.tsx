// The runs of the whole install, of a project or of an analysis, in one table
// with the same filters (ARCHITECTURE.md §15). The server does the
// filtering, because the page holds only some of the runs. The list refreshes
// by itself: every 2 seconds while any run is running, else every 10.
import { useEffect, useRef, useState } from "react";
import { Link } from "react-router";
import {
  countRuns,
  listAccounts,
  listProjects,
  listRuns,
  projectAddress,
  runAddress,
  runChoices,
  runName,
  type RunQuery,
  type RunSummary,
} from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { agreedBy, day, dayOnly, duration, pipelineName, toneOf, toneOfVerdict, VERDICT, verdictWords, who } from "../lib/format";
import { SIGN_OFF, STARTED, STATE, useRunFilters, type FilterName } from "../lib/runFilters";
import { Loading, Problem } from "./common";
import { NotUpdating } from "./NotUpdating";
import { Applied } from "./ui/Applied";
import { Badge } from "./ui/Badge";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";
import { Picker } from "./ui/Picker";
import { ScrollTable } from "./ui/ScrollTable";

const LABEL: Record<FilterName, string> = {
  search: "Search",
  status: "Status",
  pipeline: "Pipeline",
  version: "Version",
  project: "Project",
  "sign-off": "Sign-off",
  by: "Started by",
  started: "Started",
  from: "Started from",
  to: "Started until",
};
const dateClass = "rounded-md border border-line-strong bg-surface px-2 py-1 text-sm text-ink";

function took(r: RunSummary, now: number): string {
  // A lost run never ended: how long it ran is not known.
  if (r.started_ms == null || (r.state === "lost" && r.ended_ms == null)) return "–";
  return duration((r.ended_ms ?? now) - r.started_ms);
}

/** How far a run got, such as "192 of 196 tasks, 3 failed"; nothing for one
 * that succeeded, because it did them all. */
function progress(r: RunSummary): string | undefined {
  const s = r.steps;
  if (r.state === "succeeded") return undefined;
  // Such as a run whose only step runs for some of its rows.
  if (s.total === 0 && s.at_least) return "Number of tasks not known yet";
  const parts = [`${s.done + s.reused} of ${s.at_least ? "at least " : ""}${s.total} ${s.total === 1 ? "task" : "tasks"}`];
  if (s.running) parts.push(`${s.running} running`);
  if (s.queued) parts.push(`${s.queued} waiting for a machine`);
  if (s.failed) parts.push(`${s.failed} failed`);
  if (s.cancelled) parts.push(`${s.cancelled} cancelled`);
  return parts.join(", ");
}

/** How many more runs each press of the button shows. */
const PAGE = 50;
/** The most runs that the server sends at once. */
const MOST = 200;

/** The first `want` runs, in as many answers as that takes. */
async function firstRuns(query: RunQuery, want: number, signal: AbortSignal) {
  const runs = new Map<string, RunSummary>();
  let last: string | undefined;
  for (let asked = 0; asked < want; ) {
    const limit = Math.min(MOST, want - asked);
    const got = await listRuns({ ...query, before: last, limit }, signal);
    // Ordered by time taken, a run can move between two answers.
    for (const r of got) if (!runs.has(r.run_id)) runs.set(r.run_id, r);
    if (got.length < limit) break;
    asked += got.length;
    last = got.at(-1)?.run_id;
  }
  return { want, runs: [...runs.values()] };
}

/** The runs that the query names: the first, and as many more as were asked
 * for. Each look asks for every run shown. Asking only for the newest left
 * the older rows out of date, and left out an older run that came to be at
 * the chosen state. */
function useRuns(query: RunQuery) {
  const key = `runs:${JSON.stringify(query)}`;
  const [asked, setAsked] = useState({ key, want: PAGE });
  const want = asked.key === key ? asked.want : PAGE;
  const list = useFetch(key, (signal) => firstRuns(query, want, signal));
  const { reload } = list;
  useEffect(() => {
    if (want > PAGE) reload();
  }, [want, reload]);
  const runs = list.data?.runs ?? [];
  const showMore = () => setAsked({ key, want: Math.max(want, runs.length) + PAGE });
  return { list, runs, showMore, busy: (list.data?.want ?? 0) < want };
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
  const { filters: f, order, query, set, setOrder, clear } = useRunFilters(pipeline);
  const here = { project, analysis, pipeline };
  const everywhere = project === undefined && analysis === undefined;
  const all: RunQuery = { ...query, ...(everywhere ? {} : { project, analysis }) };
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const { list, runs, showMore, busy } = useRuns(all);
  const { state, order: _order, ...counted } = all;
  // How many there are of each: the rows shown cannot say.
  const counts = useFetch(`run-counts:${JSON.stringify(counted)}`, (signal) => countRuns(counted, signal));
  const choices = useFetch(`run-choices:${JSON.stringify(here)}`, (signal) => runChoices(here, signal));
  const running = (counts.data?.running ?? 0) > 0 || runs.some((r) => r.state === "running");
  // Many rows take several answers, so those are asked for less often.
  useInterval(list.poll, running && runs.length <= MOST ? 2_000 : 10_000, list.data !== undefined);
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

  const now = Date.now();
  const n = counts.data;
  const found = n && (state ? n[state] : n.total);
  const more = (found ?? 0) - runs.length;
  const next = Math.min(PAGE, more);
  const projectName = (k?: string | null) => (k === "-" ? "No project" : (projects.data?.find((p) => p.key === k)?.name ?? k ?? "–"));
  const pipelines = choices.data?.pipelines ?? [];
  const starters = (choices.data?.started_by ?? []).map((s) => ({ value: s.key, label: who(s.actor, accounts.data) ?? s.key }));

  /** Whether the two dates are open to be filled in. */
  const [dates, setDates] = useState(false);
  const between = !f.started && (dates || !!f.from || !!f.to);
  const words: Record<FilterName, string> = {
    ...f,
    status: STATE[f.status as keyof typeof STATE],
    "sign-off": SIGN_OFF[f["sign-off"] as keyof typeof SIGN_OFF],
    started: STARTED[f.started as keyof typeof STARTED],
    project: projectName(f.project),
    by: starters.find((s) => s.value === f.by)?.label ?? f.by,
    from: dayOnly(f.from),
    to: dayOnly(f.to),
  };
  const applied = (Object.keys(LABEL) as FilterName[])
    .filter((k) => f[k] && (everywhere || k !== "project") && (!pipeline || k !== "pipeline"))
    .map((k) => ({
      key: k,
      label: `${LABEL[k]}: ${words[k]}`,
      remove: () => {
        if (k === "from" || k === "to") setDates(false);
        set(k === "pipeline" ? { pipeline: "", version: "" } : { [k]: "" });
      },
    }));
  /** Goes up with "Clear all", which also drops what is typed and not asked for yet. */
  const [cleared, setCleared] = useState(0);
  const clearAll = () => {
    setCleared((c) => c + 1);
    setDates(false);
    clear();
  };

  if (n?.total === 0 && runs.length === 0 && applied.length === 0) {
    return (
      <Card>
        <p className="text-muted">
          No runs {project === "-" ? "outside projects " : project ? "in this project " : analysis ? "in this analysis " : pipeline ? "of this pipeline " : ""}yet.
          {analysis ? " Add one from its own page, or with elrio runs file." : ""}
        </p>
      </Card>
    );
  }
  const sortBy = (down: "newest" | "longest", up: "oldest" | "shortest") => ({
    now: order === down ? ("descending" as const) : order === up ? ("ascending" as const) : undefined,
    onSort: () => setOrder(order === down ? up : down),
  });
  return (
    <div className="grid gap-3">
      <NotUpdating late={list.late ?? counts.late} />
      <div role="search" aria-label="Filter the runs" className="flex flex-wrap items-center gap-2">
        <Search key={cleared} value={f.search} onChange={(search) => set({ search })} />
        <Picker
          label="Status"
          none="Any status"
          value={f.status}
          onChange={(status) => set({ status })}
          options={(Object.keys(STATE) as (keyof typeof STATE)[]).map((s) => ({ value: s, label: n ? `${STATE[s]} (${n[s]})` : STATE[s] }))}
        />
        {!pipeline && (
          <Picker
            label="Pipeline"
            none="Any pipeline"
            value={f.pipeline}
            onChange={(name) => set({ pipeline: name, version: "" })}
            options={pipelines.map((p) => ({ value: p.name, label: p.name }))}
          />
        )}
        {f.pipeline && (
          <Picker
            label="Version"
            none="Any version"
            value={f.version}
            onChange={(version) => set({ version })}
            options={(pipelines.find((p) => p.name === f.pipeline)?.versions ?? []).map((v) => ({ value: v.version, label: v.version }))}
          />
        )}
        {everywhere && (
          <Picker
            label="Project"
            none="Any project"
            value={f.project}
            onChange={(p) => set({ project: p })}
            options={[...(projects.data ?? []).map((p) => ({ value: p.key, label: p.name })), { value: "-", label: "No project" }]}
          />
        )}
        <Picker
          label="Sign-off"
          none="Any sign-off"
          value={f["sign-off"]}
          onChange={(v) => set({ "sign-off": v })}
          options={Object.entries(SIGN_OFF).map(([value, label]) => ({ value, label }))}
        />
        <Picker label="Started by" none="Anyone" value={f.by} onChange={(by) => set({ by })} options={starters} />
        <Picker
          label="Date"
          none="Any date"
          value={f.started || (between ? "between" : "")}
          onChange={(v) => {
            setDates(v === "between");
            set({ started: v === "between" ? "" : v, from: "", to: "" });
          }}
          options={[...Object.entries(STARTED).map(([value, label]) => ({ value, label })), { value: "between", label: "Between two dates" }]}
        />
        {between && (
          <span className="flex flex-wrap items-center gap-2 text-sm text-ink-2">
            <input type="date" aria-label="Started from" value={f.from} max={f.to || undefined} onChange={(e) => set({ from: e.target.value })} className={dateClass} />
            to
            <input type="date" aria-label="Started until" value={f.to} min={f.from || undefined} onChange={(e) => set({ to: e.target.value })} className={dateClass} />
          </span>
        )}
      </div>
      <div className="flex min-h-8 flex-wrap items-center gap-x-3 gap-y-1">
        <span data-field="how-many" role="status" className="font-semibold">
          {found === undefined ? "" : `${found} ${found === 1 ? "run" : "runs"}`}
        </span>
        <Applied filters={applied} onClear={clearAll} />
      </div>
      {list.error && <Problem error={list.error} />}
      {counts.error && !list.error && <Problem error={counts.error} />}
      {!list.data && !list.error && <Loading />}
      {list.data && (
        <Card label="Runs" flush>
          <ScrollTable
            label="Runs"
            height="none"
            wide
            rows={runs}
            rowKey={(r) => r.run_id}
            rowProps={(r) => ({ "data-run": r.run_id })}
            empty="No runs match these filters."
            columns={[
              {
                key: "run",
                label: "Run",
                narrow: "title",
                width: 2,
                cell: (r) => {
                  const to = choose ? choose(r) : runAddress(r);
                  const name = (
                    <>
                      <span data-field="number" className="font-mono font-semibold whitespace-nowrap text-ink">
                        {runName(r)}
                      </span>
                      {r.title && (
                        <span data-field="title" className="wrap-anywhere text-ink-2">
                          {r.title}
                        </span>
                      )}
                    </>
                  );
                  return to ? (
                    <Link to={to} className="grid min-w-0 gap-0.5 hover:underline">
                      {name}
                    </Link>
                  ) : (
                    <span className="grid min-w-0 gap-0.5">
                      {name}
                      <span className="text-xs text-muted">The run you chose first</span>
                    </span>
                  );
                },
              },
              {
                key: "pipeline",
                label: pipeline ? "Version" : "Pipeline",
                width: pipeline ? 0.8 : 1.4,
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
                      width: 1.3,
                      cell: (r: RunSummary) =>
                        r.project ? (
                          <Link to={projectAddress(r.project)} data-field="project" className="block truncate text-ink-2 hover:underline">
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
                width: 2.4,
                cell: (r) => {
                  const far = progress(r);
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
                      {far && (
                        <span data-field="progress" className="text-xs text-muted">
                          {far}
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
                key: "by",
                label: "Started by",
                width: 1.2,
                cell: (r) => (
                  <span data-field="by" className="block truncate text-ink-2" title={agreedBy(r.approved_by, accounts.data)}>
                    {who(r.started_by, accounts.data) ?? "–"}
                  </span>
                ),
              },
              {
                key: "started",
                label: "Started",
                width: 1.4,
                sort: sortBy("newest", "oldest"),
                cell: (r) => (
                  <span data-field="started" className="text-ink-2">
                    {day(r.started_ms)}
                  </span>
                ),
              },
              {
                key: "took",
                label: "Took",
                width: 0.7,
                align: "end",
                sort: sortBy("longest", "shortest"),
                cell: (r) => (
                  <span data-field="took" className="text-ink-2 tabular-nums">
                    {took(r, now)}
                  </span>
                ),
              },
            ]}
          />
          {more > 0 && (
            <div className="flex flex-wrap items-center gap-3 border-t border-line px-4 py-2">
              <Button disabled={busy} onClick={showMore}>
                Show {next} more {next === 1 ? "run" : "runs"}
              </Button>
              <span className="text-xs text-muted">
                {runs.length} of {runs.length + more} shown
              </span>
            </div>
          )}
        </Card>
      )}
    </div>
  );
}

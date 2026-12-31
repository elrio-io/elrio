// A run, live (ARCHITECTURE.md §15): the header,
// banners for failures and lost runs, and one row per step that opens to
// list its tasks, or a step run once in full. Each task links to its own
// page. It follows the run's stream and fetches the run again when the
// history changes.
import { useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react";
import { Link, useNavigate, useParams } from "react-router";
import {
  allowed,
  getPermissions,
  listAccounts,
  fileAddress,
  followRun,
  getRun,
  analysisAddress,
  fileRun,
  listAnalyses,
  listProjects,
  projectAddress,
  runAddress,
  runKey,
  getAnalysis,
  setRunAnalysis,
  runName,
  setRunTitle,
  signOff,
  stepPath,
  whyNotStart,
  type Action,
  type AnalysisSummary,
  type Account,
  type ProjectView,
  type RunView,
  type StepView,
  type Verdict,
} from "../api/client";
import { ApiError } from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { Results } from "../components/Results";
import { StopRun } from "../components/StopRun";
import { WentIn } from "../components/WentIn";
import { WaitingLaunch } from "../components/WaitingLaunch";
import { Loading, Mono, Problem } from "../components/common";
import { peakMb, ranMs, StepDetail, stepTime, type Reading } from "../components/StepDetail";
import { ErrorPage } from "../components/ErrorPage";
import { NotUpdating } from "../components/NotUpdating";
import { Badge } from "../components/ui/Badge";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Chips } from "../components/ui/Chips";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ProgressBar } from "../components/ui/ProgressBar";
import { ScrollTable } from "../components/ui/ScrollTable";
import { StepRows, type StepRow } from "../components/ui/StepRows";
import { agreedBy, bytes, duration, failure, pipelineName, runFailure, sourceFailure, stateWord, toneOf, verdictWords, when, who, type Tone } from "../lib/format";
import { allSkipped, builtSheet, missedInput, shapeOf, toneOfAll, type RunShape } from "../lib/run";

const TONE_TEXT: Record<Tone, string> = {
  ok: "text-ok-ink",
  bad: "font-semibold text-bad-ink",
  run: "text-run-ink",
  warn: "text-warn-ink",
  wait: "text-muted",
};

/** A task's page: one step, for one row or once. */
const taskPath = (run: string, s: StepView) => `/runs/${run}/steps/${stepPath(s.name)}`;

/** Asked to stop, and not over yet. */
const isStopping = (v: RunView) => v.stop != null && v.state === "running";

/** How long stopping may take before the page says what may be wrong. */
const STOPS_WITHIN = 120_000;

/** "3 tasks failed in quant, so merge did not run". */
function failureTitle(failed: StepView[], skipped: string[]): string {
  const groups = [...new Set(failed.map((s) => s.group))];
  let head: string;
  if (groups.length === 1 && failed.length > 1) {
    head = `${failed.length} tasks failed in ${groups[0]}`;
  } else if (failed.length === 1) {
    head = `${failed[0]?.name} failed`;
  } else {
    head = `${failed.length} steps failed`;
  }
  return skipped.length ? `${head}, so ${skipped.join(", ")} did not run` : head;
}

/** "93 done · 3 failed", "96 of 96 done", "not run: quant failed". `total` is
 * how many tasks the step has in all, when that is known, and more of them may
 * start while the run's `state` is running. */
function countWords(list: StepView[], total: number | undefined, state: RunView["state"], why?: string): string {
  const going = state === "running";
  const n = (t: Tone) => list.filter((s) => toneOf(s.state) === t).length;
  const [ok, bad, run, cut] = [n("ok"), n("bad"), n("run"), n("warn")];
  const queued = list.filter((s) => s.state === "queued").length;
  // In a run that succeeded, only a step whose `where` kept no row has no task.
  if (list.length === 0) return going ? "not started yet" : state === "succeeded" ? "no rows to run for" : "did not start";
  if (allSkipped(list)) return why ? `not run: ${why}` : "not run";
  if (total === 1) return stateWord(list[0]?.state ?? "pending");
  const toCome = (total ?? list.length) - list.length;
  const left = list.filter((s) => s.state === "skipped").length;
  if (bad === 0 && run === 0 && queued === 0 && cut === 0 && left === 0 && total !== undefined) return `${ok} of ${total} done`;
  const parts = [`${ok} done`];
  if (run) parts.push(`${run} running`);
  if (queued) parts.push(`${queued} waiting for a machine`);
  if (bad) parts.push(`${bad} failed`);
  if (cut) parts.push(`${cut} cancelled`);
  if (left) parts.push(`${left} not run`);
  if (toCome > 0) parts.push(going ? `${toCome} to start` : `${toCome} did not start`);
  return parts.join(" · ");
}

/** A step's time: the longest that one of its tasks ran. */
function groupTime(list: StepView[], now: number, readings: Record<string, Reading>): string {
  const longest = Math.max(0, ...list.map((s) => ranMs(s, now, readings[s.name]) ?? 0));
  return longest > 0 ? duration(longest) : "–";
}

function Header({
  v,
  now,
  shape,
  project,
  analysis,
  accounts,
  actions,
}: {
  v: RunView;
  now: number;
  shape: RunShape;
  /** What the person may do with the run. */
  actions: ReactNode;
  project?: string;
  analysis?: string;
  accounts: Account[];
}) {
  const pv = v.pipeline_version;
  const steps = shape.order.length;
  const tasks = shape.ordered.length + shape.toCome;
  // How many rows a step runs for is not always known before it starts.
  const more = [...shape.totals.values()].includes(undefined);
  const nameOf = (r: string) => runName({ run_id: r, number: v.numbers?.[r] });
  const name = pv?.name ?? v.pipeline ?? undefined;
  const what = pv?.name || v.pipeline ? pipelineName(pv, v.pipeline) : undefined;
  const facts: ReactNode[] = [];
  // With a title of its own, which says more, the pipeline is a fact.
  if (v.title && what) facts.push(<span data-field="run-pipeline">{what}</span>);
  // Where it is filed, and what it is for (ARCHITECTURE.md §18).
  if (v.analysis) {
    facts.push(
      <span>
        Analysis{" "}
        <Link to={analysisAddress(v.analysis)} data-field="run-analysis" className="text-link">
          {analysis ?? v.analysis}
        </Link>
      </span>,
    );
  }
  if (v.project) {
    facts.push(
      <span>
        In{" "}
        <Link to={projectAddress(v.project)} data-field="run-project" className="text-link">
          {project ?? v.project}
        </Link>
      </span>,
    );
  }
  // Its verdict within its analysis (ARCHITECTURE.md §18).
  if (v.verdict) {
    const [first, ...rest] = verdictWords(v.verdict.verdict, nameOf).split(": ");
    const by = who(v.verdict.by, accounts);
    facts.push(
      <span data-field="run-verdict" className="font-semibold text-ink">
        {`${first}${by ? ` by ${by}` : ""}${rest.length ? `: ${rest.join(": ")}` : ""}`}
      </span>,
    );
  }
  // Who stopped it, or asked for that (ARCHITECTURE.md §15).
  if (v.stop) {
    const agreed = agreedBy(v.stop.approved_by, accounts);
    const asked = v.state === "cancelled" ? "Stopped" : "Asked to stop";
    facts.push(
      <span data-field="run-stop" className="font-semibold text-ink">
        {`${asked} by ${who(v.stop.by, accounts)}${agreed ? `, ${agreed}` : ""}`}
      </span>,
    );
  }
  facts.push(
    `${steps} ${steps === 1 ? "step" : "steps"}${more && tasks === 0 ? "" : ` · ${more ? "at least " : ""}${tasks} ${tasks === 1 ? "task" : "tasks"}`}`,
    `Started ${when(v.started_ms)}${who(v.started_by, accounts) ? ` by ${who(v.started_by, accounts)}` : ""}${
      v.approved_by ? `, ${agreedBy(v.approved_by, accounts)}` : ""
    }`,
  );
  if (v.started_ms != null) facts.push(`${v.ended_ms ? "Took" : "Running for"} ${duration((v.ended_ms ?? now) - v.started_ms)}`);
  for (const [sheet, location] of Object.entries(v.samplesheets ?? {})) {
    const built = builtSheet(location);
    facts.push(
      built ? (
        <>
          Samplesheet{" "}
          <Link to={fileAddress(built, { run: runKey(v) })} className="text-link">
            built in the launch form
          </Link>
        </>
      ) : (
        <span title={location}>
          Samplesheet <Mono>{location.slice(location.lastIndexOf("/") + 1) || sheet}</Mono>
        </span>
      ),
    );
  }
  if (v.reuse_from) {
    facts.push(
      <span data-field="reuse-from">
        Reuses steps from{" "}
        <Link to={runAddress({ run_id: v.reuse_from, number: v.numbers?.[v.reuse_from] })} className="font-mono text-link">
          {nameOf(v.reuse_from)}
        </Link>
      </span>,
    );
  }
  const id = v.number ?? v.run_id;
  const title = v.title ? (
    <>
      {id} · <span data-field="run-title">{v.title}</span>
    </>
  ) : what ? (
    `${id} · ${what}`
  ) : (
    `Run ${id}`
  );
  const state = isStopping(v) ? "Stopping" : v.state.charAt(0).toUpperCase() + v.state.slice(1);
  return (
    <PageHeader
      crumbs={[
        { label: "Runs", to: "/" },
        ...(v.project ? [{ label: project ?? v.project, to: projectAddress(v.project) }] : []),
        { label: <Mono>{id}</Mono> },
      ]}
      title={title}
      tab={[id, v.title ?? what].filter(Boolean).join(" · ")}
      badge={
        <span data-field="run-state">
          <Badge tone={toneOf(v.state)}>{state}</Badge>
        </span>
      }
      actions={
        <>
          {name && pv?.version && (
            <Button to={`/pipelines/${encodeURIComponent(name)}/${encodeURIComponent(pv.version)}`}>Graph of steps</Button>
          )}
          {actions}
        </>
      }
      facts={facts}
    />
  );
}

/** The launch form, filled in as it was for a run of the catalogue. */
const againAddress = (v: RunView) =>
  `/pipelines/${encodeURIComponent(v.pipeline_version?.name ?? "")}/${encodeURIComponent(v.pipeline_version?.version ?? "")}/start?like=${encodeURIComponent(runKey(v))}`;

/** What can be done after a run that did not get to its end. */
function WhatNext({ v, again }: { v: RunView; again: boolean }) {
  const pv = v.pipeline_version;
  const target = pv?.name && pv.version ? `${pv.name}@${pv.version} ` : "";
  const finished = Object.values(v.steps).some((s) => toneOf(s.state) === "ok");
  if (!again && !finished) return null;
  return (
    <p data-field="what-next" className="max-w-prose text-ink-2">
      {again && "Run again opens the form with the same inputs, and runs every step. "}
      {finished && (
        <>
          To keep the steps that finished, ask your agent to resume this run, or type <Mono>{`elrio run ${target}… --resume ${v.number ?? v.run_id}`}</Mono> with
          the same inputs.
        </>
      )}
    </p>
  );
}

/** A step's tasks: state, time, memory and reason, filtered by state. */
function StepTasks({
  run,
  group,
  list,
  toCome,
  now,
  readings,
}: {
  run: string;
  group: string;
  list: StepView[];
  /** In words, how many more tasks it has. */
  toCome?: string;
  now: number;
  readings: Record<string, Reading>;
}) {
  const [filter, setFilter] = useState<"all" | Tone>("all");
  const count = (t: Tone) => list.filter((s) => toneOf(s.state) === t).length;
  const words: Record<Tone, string> = { bad: "Failed", run: "Running", ok: "Done", wait: "Waiting", warn: "Cancelled" };
  const chips = [
    { value: "all" as const, label: `All ${list.length}` },
    ...(["bad", "run", "ok", "warn", "wait"] as const)
      .filter((t) => count(t) > 0)
      .map((t) => ({ value: t, label: `${words[t]} ${count(t)}` })),
  ];
  const shown = list.filter((s) => filter === "all" || toneOf(s.state) === filter);
  return (
    <div className="grid gap-2">
      <div className="flex flex-wrap items-center gap-3">
        <span className="font-semibold">
          {group}: {list.length} {list.length === 1 ? "task" : "tasks"}
          {toCome && <span className="font-normal text-muted">, and {toCome}</span>}
        </span>
        <Chips label={`Show tasks of ${group}`} options={chips} value={filter} onChange={setFilter} />
      </div>
      <div className="overflow-hidden rounded-md border border-line bg-surface">
        <ScrollTable
          label={`Tasks of ${group}`}
          rows={shown}
          rowKey={(s) => s.name}
          rowProps={(s) => ({ "data-task": s.key ?? s.name })}
          empty="No tasks in this state."
          columns={[
            {
              key: "task",
              label: "Task",
              narrow: "title",
              width: 2.4,
              cell: (s) => (
                <Link to={taskPath(run, s)} className="block truncate font-mono text-link">
                  {s.key}
                </Link>
              ),
            },
            { key: "state", label: "State", width: 1.4, cell: (s) => <span className={TONE_TEXT[toneOf(s.state)]}>{stateWord(s.state)}</span> },
            {
              key: "time",
              label: "Time",
              width: 0.8,
              align: "end",
              cell: (s) => <span className="text-ink-2 tabular-nums">{stepTime(s, now, readings[s.name]) || "–"}</span>,
            },
            {
              key: "peak",
              label: "Peak memory",
              width: 1,
              align: "end",
              cell: (s) => {
                const m = peakMb(s);
                return <span className="text-ink-2 tabular-nums">{m === undefined ? "–" : `${m.toLocaleString("en-GB")} MB`}</span>;
              },
            },
            {
              key: "reason",
              label: "Reason",
              narrow: "whole",
              width: 2,
              cell: (s) => <span className="block truncate text-ink-2">{s.failure ? failure(s.failure) : ""}</span>,
            },
          ]}
        />
      </div>
    </div>
  );
}

/** What a run is called and where it is filed, with
 * `elrio serve --allow-launch` (ARCHITECTURE.md §18). The run keeps its
 * number. */
function EditDetails({
  v,
  projects,
  analyses,
  can,
  onChanged,
  onClose,
}: {
  v: RunView;
  projects: ProjectView[];
  analyses: AnalysisSummary[];
  can: (action: Action) => boolean;
  onChanged: () => void;
  onClose: () => void;
}) {
  // What they were when the form opened. Only what is changed here is sent,
  // so that a title that somebody else gives the run meanwhile stays.
  const [was] = useState({ title: v.title ?? "", project: v.project ?? "", analysis: v.analysis ? String(v.analysis) : "" });
  const [title, setTitle] = useState(was.title);
  const [project, setProject] = useState(was.project);
  const [analysis, setAnalysis] = useState(was.analysis);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const run = v.number ?? v.run_id;
  const mayFile = can("file-run-in-analysis");
  const save = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    try {
      if (title.trim() !== was.title) await setRunTitle(run, title);
      if (analysis !== was.analysis) await setRunAnalysis(run, analysis);
      // A run in an analysis is in the analysis's project.
      if (analysis === "" && project !== was.project) await fileRun(run, project);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
      onChanged();
    }
  };
  return (
    <Card title="Details">
      <form onSubmit={(e) => void save(e)} data-field="edit-details" className="grid gap-3">
        <div className="grid gap-3 sm:grid-cols-3">
          {can("title-run") && (
            <Field id="run-title-input" label="Title" hint="What the run is for. Leave empty to clear it.">
              <input id="run-title-input" className={inputClass} value={title} maxLength={200} onChange={(e) => setTitle(e.target.value)} />
            </Field>
          )}
          {mayFile && (
            <Field id="run-analysis-input" label="Analysis" hint="The run is then in the analysis's project.">
              <select id="run-analysis-input" className={inputClass} value={analysis} onChange={(e) => setAnalysis(e.target.value)}>
                <option value="">No analysis</option>
                {analyses.map((a) => (
                  <option key={a.number} value={String(a.number)}>
                    {a.number}: {a.name}
                  </option>
                ))}
              </select>
            </Field>
          )}
          {can("file-run") && analysis === "" && (
            <Field id="run-project-input" label="Project" hint="The run keeps its number.">
              <select id="run-project-input" className={inputClass} value={project} onChange={(e) => setProject(e.target.value)}>
                <option value="">No project</option>
                {projects.map((p) => (
                  <option key={p.key} value={p.key}>
                    {p.name} ({p.key})
                  </option>
                ))}
              </select>
            </Field>
          )}
        </div>
        <div className="flex flex-wrap gap-2">
          <Button variant="primary" type="submit" disabled={busy}>
            Save
          </Button>
          <Button variant="quiet" disabled={busy} onClick={onClose}>
            Cancel
          </Button>
        </div>
        {error && <Problem error={error} />}
      </form>
    </Card>
  );
}

/** A person's verdict on a run, within its analysis (ARCHITECTURE.md §18). */
function SignOff({ v, onChanged, onClose }: { v: RunView; onChanged: () => void; onClose: () => void }) {
  const [verdict, setVerdict] = useState<Verdict["type"]>("accepted");
  // Rejecting it again keeps the reason, unless someone changes it.
  const given = v.verdict?.verdict;
  const [reason, setReason] = useState((given?.type === "rejected" && given.reason) || "");
  const [supersededBy, setSupersededBy] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  // The other runs of its analysis, which may supersede it.
  const inAnalysis = useFetch(`analysis:${v.analysis ?? ""}`, (signal) =>
    v.analysis ? getAnalysis(v.analysis, signal).then((a) => a.runs.filter((r) => r.run_id !== v.run_id)) : Promise.resolve([]),
  );
  const accepted = (inAnalysis.data ?? []).filter((r) => r.verdict?.verdict.type === "accepted");
  const save = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    try {
      const chosen: Verdict =
        verdict === "rejected"
          ? { type: "rejected", ...(reason.trim() && { reason }) }
          : verdict === "superseded"
            ? { type: "superseded", by_run: supersededBy }
            : { type: verdict };
      await signOff(v.number ?? v.run_id, chosen);
      onClose();
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Card title="Sign off">
      <form onSubmit={(e) => void save(e)} className="grid gap-3">
        <div className="flex flex-wrap items-end gap-3">
          <Field id="run-verdict-input" label="Verdict" hint="Within its analysis. Only a run that succeeded can be accepted.">
            <select id="run-verdict-input" className={inputClass} value={verdict} onChange={(e) => setVerdict(e.target.value as Verdict["type"])}>
              <option value="accepted">Accepted: these are the results to use</option>
              <option value="rejected">Rejected: these are not to be used</option>
              <option value="superseded">Superseded by another run</option>
              <option value="cleared">No verdict</option>
            </select>
          </Field>
          {verdict === "rejected" && (
            <Field id="run-reason-input" label="Reason" hint="Optional, such as wrong annotation.">
              <input id="run-reason-input" className={inputClass} value={reason} maxLength={500} onChange={(e) => setReason(e.target.value)} />
            </Field>
          )}
          {verdict === "superseded" && (
            <Field id="run-superseded-input" label="Superseded by" hint="Another run in the same analysis.">
              <select id="run-superseded-input" className={inputClass} value={supersededBy} required onChange={(e) => setSupersededBy(e.target.value)}>
                <option value="">Choose a run</option>
                {(inAnalysis.data ?? []).map((r) => (
                  <option key={r.run_id} value={r.run_id}>
                    {r.number ?? r.run_id.slice(0, 12)}
                  </option>
                ))}
              </select>
            </Field>
          )}
          {verdict === "accepted" && accepted.length > 0 && (
            <p data-field="already-accepted" className="basis-full text-warn-ink">
              {accepted.map(runName).join(", ")} {accepted.length === 1 ? "is" : "are"} already accepted in this analysis. Accept this one too only if both are to be used, such as one
              for each batch. Otherwise mark the old one as superseded.
            </p>
          )}
        </div>
        <div className="flex flex-wrap gap-2">
          <Button variant="primary" type="submit" disabled={busy}>
            Save the verdict
          </Button>
          <Button variant="quiet" disabled={busy} onClick={onClose}>
            Cancel
          </Button>
        </div>
        {error && <Problem error={error} />}
      </form>
    </Card>
  );
}

export function Run() {
  const { run = "" } = useParams();
  const navigate = useNavigate();
  const view = useFetch(`run:${run}`, (signal) => getRun(run, signal));
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const analyses = useFetch("analyses", (signal) => listAnalyses(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const can = (action: Action) => allowed(permissions.data, action);
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  // A link with the run ID, or in capitals, opens the page at the run's
  // number in lowercase.
  const number = view.data?.number;
  useEffect(() => {
    if (number && run !== number.toLowerCase()) navigate(runAddress({ run_id: run, number }), { replace: true });
  }, [number, run, navigate]);
  const [readings, setReadings] = useState<Record<string, Reading>>({});
  const [clock, setNow] = useState(Date.now());
  // A lost run's steps stopped when it was last seen.
  const now = view.data?.state === "lost" ? (view.data.lost?.last_seen_ms ?? clock) : clock;
  // undefined: not chosen yet, so open the step that needs attention.
  const [opened, setOpened] = useState<string | null>();
  const [panel, setPanel] = useState<"details" | "verdict" | "stop">();
  const toggle = (which: typeof panel) => setPanel(panel === which ? undefined : which);
  // What is open belongs to one run: a link leads from one to another.
  useEffect(() => setPanel(undefined), [view.data?.run_id]);
  const reload = useRef(view.reload);
  reload.current = view.reload;

  // A run that has not started yet has no stream.
  const found = view.data !== undefined;
  const [followed, setFollowed] = useState(true);
  useEffect(() => {
    if (!found) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // Fetch the run again shortly after its history changes, once per burst.
    const changed = () => {
      if (timer) return;
      timer = setTimeout(() => {
        timer = undefined;
        reload.current();
      }, 300);
    };
    const close = followRun(run, {
      entry: changed,
      waiting: changed,
      connected: setFollowed,
      reading: (r) => setReadings((m) => ({ ...m, [r.step]: r.reading })),
    });
    const tick = setInterval(() => setNow(Date.now()), 1000);
    return () => {
      close();
      clearInterval(tick);
      if (timer) clearTimeout(timer);
    };
  }, [run, found]);

  // Whether a worker machine can start is not in the history. While its
  // stream is away, the page asks instead.
  useInterval(view.poll, followed ? 30_000 : 2_000, view.data?.state === "running");

  const shape = useMemo(() => shapeOf(view.data), [view.data]);

  if (view.error) {
    // A launch may still wait for its images: it has no run yet.
    if (view.error instanceof ApiError && view.error.status === 404) {
      return <WaitingLaunch run={run} notFound={view.error} onStarted={view.reload} />;
    }
    return <ErrorPage error={view.error} what="run" name={run} on={{ label: "See all runs", to: "/" }} />;
  }
  if (!view.data)
    return (
      <>
        <NotUpdating late={view.late} />
        <Loading />
      </>
    );
  const v = view.data;
  const { groups, order, totals, ordered, failed, skipped } = shape;
  const going = v.state === "running";

  const canRunAgain = !going && v.pipeline_version?.version != null && permissions.data !== undefined && whyNotStart(permissions.data) === undefined;
  const canStop = going && !v.stop && can("stop-run");
  // A run is signed off only within its analysis.
  const canSignOff = v.analysis != null && can("sign-off");
  const canEdit =
    (can("title-run") || can("file-run-in-analysis") || (!v.analysis && can("file-run"))) && projects.data !== undefined && analyses.data !== undefined;
  const changed = () => {
    view.reload();
    projects.reload();
    analyses.reload();
  };

  // Open to begin with: the first step that failed, else one that runs.
  const first = failed[0] ?? ordered.find((s) => s.state === "running");
  const open = opened === undefined ? first?.group : opened;
  const failedGroups = [...new Set(failed.map((s) => s.group))];

  const rows: StepRow[] = order.map((group) => {
    const list = groups.get(group) ?? [];
    const many = shape.fanned.includes(group);
    const total = totals.get(group);
    const toCome = (total ?? list.length) - list.length;
    const single = list[0];
    const missed = [...new Set(list.map((s) => missedInput(v, s)))];
    const why = missed.every((i) => i !== undefined)
      ? `${missed.length === 1 ? `input ${missed[0]}` : `${missed.length} inputs`} could not be copied`
      : failedGroups.length
        ? `${failedGroups.join(", ")} failed`
        : undefined;
    const n = (t: Tone) => list.filter((s) => toneOf(s.state) === t).length;
    return {
      name: group,
      note: many ? "once per row" : "once",
      tone: toneOfAll(list),
      total: total ?? list.length,
      done: n("ok"),
      running: n("run"),
      failed: n("bad"),
      count: countWords(list, total, v.state, why),
      time: many ? groupTime(list, now, readings) : single ? stepTime(single, now, readings[single.name]) || "–" : "–",
      open: open === group,
      canOpen: list.length > 0 && !allSkipped(list),
      onToggle: () => setOpened(open === group ? null : group),
      children: many ? (
        <StepTasks
          run={run}
          group={group}
          list={list}
          toCome={toCome > 0 ? `${toCome} more ${going ? "to start" : "that did not start"}` : undefined}
          now={now}
          readings={readings}
        />
      ) : single ? (
        <StepDetail run={run} numbers={v.numbers} s={single} reading={readings[single.name]} now={now} named={false} />
      ) : null,
    };
  });
  const tally = (t: Tone) => ordered.filter((s) => toneOf(s.state) === t).length;
  const queued = ordered.filter((s) => s.state === "queued").length;
  // The steps that a failure stopped will not come, however long the run goes on.
  const left = ordered.filter((s) => s.state === "skipped").length;
  const toCome = going ? tally("wait") - queued - left + shape.toCome : 0;
  const notRun = going ? left : tally("wait") - queued + shape.toCome;
  const copying = v.inputs.copied + Object.keys(v.inputs.failed).length < v.inputs.total;

  return (
    <div className="grid gap-4">
      <Header
        v={v}
        now={now}
        shape={shape}
        project={projects.data?.find((p) => p.key === v.project)?.name}
        analysis={analyses.data?.find((a) => a.number === v.analysis)?.name}
        accounts={accounts.data ?? []}
        actions={
          <>
            {canRunAgain && <Button to={againAddress(v)}>Run again</Button>}
            {canEdit && (
              <Button aria-expanded={panel === "details"} onClick={() => toggle("details")}>
                Edit details
              </Button>
            )}
            {canSignOff && (
              <Button aria-expanded={panel === "verdict"} onClick={() => toggle("verdict")}>
                Sign off
              </Button>
            )}
            {canStop && (
              <Button aria-expanded={panel === "stop"} onClick={() => toggle("stop")}>
                Stop this run
              </Button>
            )}
          </>
        }
      />
      <NotUpdating late={view.late} />
      {canStop && panel === "stop" && (
        <StopRun run={run} name={v.number ?? "this run"} started onStopped={view.reload} onClose={() => setPanel(undefined)} />
      )}
      {canSignOff && panel === "verdict" && <SignOff v={v} onChanged={changed} onClose={() => setPanel(undefined)} />}
      {canEdit && panel === "details" && (
        <EditDetails
          v={v}
          projects={projects.data ?? []}
          analyses={analyses.data ?? []}
          can={can}
          onChanged={changed}
          onClose={() => setPanel(undefined)}
        />
      )}
      {isStopping(v) && now - (v.stop?.ts_ms ?? now) > STOPS_WITHIN && (
        <Banner tone="warn" title="This run has not stopped yet">
          <p data-field="still-stopping" className="border-t border-warn-line px-4 py-2">
            It was asked to stop {duration(now - (v.stop?.ts_ms ?? now))} ago. A run that started on an older version of elrio may not hear that, and then goes on to its end.
          </p>
        </Banner>
      )}
      {failed.length > 0 && (
        <div data-field="failures">
          <Banner tone="bad" title={failureTitle(failed, skipped)}>
            <ul className="max-h-box overflow-y-auto">
              {failed.map((s) => (
                <li
                  key={s.name}
                  data-failed={s.name}
                  className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-bad-line px-4 py-2 hover:bg-subtle"
                >
                  <Link to={taskPath(run, s)} className="font-mono text-link">
                    {s.key ?? s.name}
                  </Link>
                  <span className="text-ink-2">{s.failure ? failure(s.failure) : "failed"}</span>
                </li>
              ))}
            </ul>
            {/* That a step failed is what the list above says. */}
            {v.reason && v.reason.type !== "steps" && (
              <p data-field="run-reason" className="border-t border-bad-line px-4 py-1.5 text-xs text-muted">
                {runFailure(v.reason)}
              </p>
            )}
          </Banner>
        </div>
      )}
      {failed.length === 0 && v.reason && <Banner tone="bad" title={<span data-field="run-reason">{runFailure(v.reason)}</span>} />}
      {v.state === "lost" && (
        <Banner tone="bad" title="The run was lost">
          <p data-field="lost" className="border-t border-bad-line px-4 py-2">
            Its orchestrator stopped before it finished
            {v.host && ` (on ${v.host}`}
            {v.lost && `, last seen ${when(v.lost.last_seen_ms)}`}
            {v.host && ")"}.
          </p>
        </Banner>
      )}
      {["failed", "cancelled", "lost"].includes(v.state) && <WhatNext v={v} again={canRunAgain} />}
      {v.no_workers && (
        <Banner tone="warn" title="Worker machines are not starting">
          <p data-field="no-workers" className="border-t border-warn-line px-4 py-2">
            {v.no_workers}
          </p>
        </Banner>
      )}
      {Object.entries(v.inputs.failed).map(([source, c]) => (
        <Banner key={source} tone="bad" title={`Input ${source} could not be copied: ${sourceFailure(c)}`} />
      ))}
      {Object.entries(v.inputs.retrying).map(([source, r]) => (
        <Banner key={source} tone="warn" title={`Retrying input ${source}: try ${r.attempt} failed: ${sourceFailure(r.cause)}`} />
      ))}
      {copying && v.state === "running" && (
        <Card label="Inputs">
          <ProgressBar
            total={v.inputs.total}
            done={v.inputs.copied}
            label={`Copying inputs: ${v.inputs.copied} of ${v.inputs.total}, ${bytes(v.inputs.copied_bytes)}`}
          />
          {(v.inputs.waiting_for_worker ?? 0) > 0 && !v.no_workers && (
            <p data-field="inputs-waiting" className="mt-2 text-ink-2">
              {v.inputs.waiting_for_worker === 1 ? "1 copy is" : `${v.inputs.waiting_for_worker} copies are`} waiting for a worker. On AWS, a worker machine can take a
              few minutes to start.
            </p>
          )}
        </Card>
      )}

      {/* Before the end, a file that no step has read yet may still be read. */}
      {v.state === "succeeded" && <Results v={v} tasks={ordered} />}
      <Card
        title="Steps"
        flush
        actions={
          <p className="flex flex-wrap gap-x-4 text-ink-2">
            <span className="font-semibold text-ok-ink">{tally("ok")} done</span>
            {tally("run") > 0 && <span className="font-semibold text-run-ink">{tally("run")} running</span>}
            {tally("bad") > 0 && <span className="font-semibold text-bad-ink">{tally("bad")} failed</span>}
            {tally("warn") > 0 && <span className="font-semibold text-warn-ink">{tally("warn")} cancelled</span>}
            {queued > 0 && <span>{queued} waiting for a machine</span>}
            {toCome > 0 && <span>{toCome} to come</span>}
            {notRun > 0 && <span>{notRun} not run</span>}
          </p>
        }
      >
        <StepRows label="Steps" rows={rows} />
      </Card>
      <WentIn v={v} order={order} groups={groups} />
    </div>
  );
}

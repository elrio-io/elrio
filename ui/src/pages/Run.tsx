// A run, live (ARCHITECTURE.md §15): what it is and how it went, and under
// that its tabs, each with an address of its own. The page follows the run's
// stream and fetches the run again when the history changes.
import { useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react";
import { Link, useNavigate, useParams, useSearchParams } from "react-router";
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
  getPipeline,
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
import { CleanUpRun } from "../components/CleanUpRun";
import { FilesBetween, Results } from "../components/Results";
import { RunHistory } from "../components/RunHistory";
import { RunSteps } from "../components/RunSteps";
import { StopRun } from "../components/StopRun";
import { WentIn } from "../components/WentIn";
import { WaitingLaunch } from "../components/WaitingLaunch";
import { Loading, Mono, Problem } from "../components/common";
import { groupTime, stepTime, type Reading } from "../components/StepDetail";
import { ErrorPage } from "../components/ErrorPage";
import { NotUpdating } from "../components/NotUpdating";
import { Badge } from "../components/ui/Badge";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Facts, type Fact } from "../components/ui/Facts";
import { Field, inputClass } from "../components/ui/Field";
import { Menu } from "../components/ui/Menu";
import { PageHeader } from "../components/ui/PageHeader";
import { ProgressBar } from "../components/ui/ProgressBar";
import { StepRows, type StepRow } from "../components/ui/StepRows";
import { Tabs } from "../components/ui/Tabs";
import { agreedBy, bytes, day, duration, failure, files, pipelineName, runFailure, sourceFailure, toneOf, toneOfVerdict, VERDICT, when, who, type Tone } from "../lib/format";
import { pipelineAddress, Source } from "../lib/pipeline";
import { builtSheet, countWords, isGoing, missedInput, shapeOf, toneOfAll, type RunShape } from "../lib/run";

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

/** How many tasks it has, and how they went: "193, all done". */
function tasksWords(shape: RunShape, over: boolean): string {
  const tasks = shape.ordered.length + shape.toCome;
  // How many rows a step runs for is not always known before it starts.
  const more = [...shape.totals.values()].includes(undefined);
  if (more && tasks === 0) return "Not known yet";
  const n = (t: Tone) => shape.ordered.filter((s) => toneOf(s.state) === t).length;
  const [ok, bad, stopped] = [n("ok"), n("bad"), n("warn")];
  const missed = over ? n("wait") + shape.toCome : 0;
  if (ok === tasks && !more) return `${tasks}, all done`;
  return `${more ? "at least " : ""}${tasks}: ${[`${ok} done`, bad && `${bad} failed`, stopped && `${stopped} cancelled`, missed && `${missed} not run`].filter(Boolean).join(", ")}`;
}

function Header({
  v,
  now,
  shape,
  project,
  analysis,
  accounts,
  actions,
  tabs,
}: {
  v: RunView;
  now: number;
  shape: RunShape;
  /** What the person may do with the run. */
  actions: ReactNode;
  tabs: ReactNode;
  project?: string;
  analysis?: string;
  accounts: Account[];
}) {
  const pv = v.pipeline_version;
  const nameOf = (r: string) => ({ run_id: r, number: v.numbers?.[r] });
  const what = pv?.name || v.pipeline ? pipelineName(pv, v.pipeline) : undefined;
  // What the run is, on the left; how it went, on the right. One that is
  // empty, such as no project, is left out.
  const is: Fact[] = [];
  const went: Fact[] = [];
  if (what) {
    is.push({
      label: "Pipeline",
      field: "run-pipeline",
      value:
        pv?.name && pv.version ? (
          <Link to={pipelineAddress(pv.name, pv.version)} className="text-link hover:underline">
            {what}
          </Link>
        ) : (
          what
        ),
    });
  }
  // Where it is filed, and what it is for (ARCHITECTURE.md §18).
  if (v.project) {
    is.push({
      label: "Project",
      field: "run-project",
      value: (
        <Link to={projectAddress(v.project)} className="text-link hover:underline">
          {project ?? v.project}
        </Link>
      ),
    });
  }
  if (v.analysis) {
    is.push({
      label: "Analysis",
      field: "run-analysis",
      value: (
        <Link to={analysisAddress(v.analysis)} className="text-link hover:underline">
          {analysis ?? v.analysis}
        </Link>
      ),
    });
  }
  if (v.reuse_from) {
    is.push({
      label: "Reuses",
      field: "reuse-from",
      value: (
        <>
          steps from{" "}
          <Link to={runAddress(nameOf(v.reuse_from))} className="font-mono text-link underline">
            {runName(nameOf(v.reuse_from))}
          </Link>
        </>
      ),
    });
  }
  const by = who(v.started_by, accounts);
  went.push({
    label: "Started",
    field: "run-started",
    value: `${day(v.started_ms)}${by ? `, by ${by}` : ""}${v.approved_by ? `, ${agreedBy(v.approved_by, accounts)}` : ""}`,
  });
  if (v.started_ms != null) went.push({ label: v.ended_ms ? "Took" : "Running for", value: duration((v.ended_ms ?? now) - v.started_ms) });
  went.push({ label: "Tasks", field: "run-tasks", value: tasksWords(shape, !isGoing(v.state)) });
  const taken = v.taken_over ?? [];
  const last = taken[taken.length - 1];
  if (last)
    went.push({
      label: "Taken over",
      field: "run-taken-over",
      value: `${day(last.ts_ms)}, on ${last.host}, after ${last.from_host} went silent${taken.length > 1 ? ` (${taken.length} times in all)` : ""}`,
    });
  // Who stopped it, or asked for that (ARCHITECTURE.md §15).
  if (v.stop) {
    const agreed = agreedBy(v.stop.approved_by, accounts);
    went.push({
      label: v.state === "cancelled" ? "Stopped" : "Asked to stop",
      field: "run-stop",
      value: `by ${who(v.stop.by, accounts)}${agreed ? `, ${agreed}` : ""}`,
    });
  }
  // Its cleanup (ARCHITECTURE.md §16.9).
  if (v.cleanup) {
    const c = v.cleanup;
    const agreed = agreedBy(c.approved_by, accounts);
    const how = c.by ? `by ${who(c.by, accounts)}${agreed ? `, ${agreed}` : ""}` : "as its project is set";
    went.push({
      label: c.done ? "Cleaned up" : "Being cleaned up",
      field: "run-cleanup",
      value: `${day(c.ts_ms)}, ${how}: ${files(c.files)} deleted, ${bytes(c.bytes)}`,
    });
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
  // Its verdict within its analysis (ARCHITECTURE.md §18).
  const given = v.verdict?.verdict;
  const signer = who(v.verdict?.by, accounts);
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
        <span className="flex flex-wrap gap-1">
          <span data-field="run-state">
            <Badge tone={toneOf(v.state)}>{state}</Badge>
          </span>
          {given && (
            <span data-field="run-verdict-badge">
              <Badge tone={toneOfVerdict(given)}>{VERDICT[given.type]}</Badge>
            </span>
          )}
        </span>
      }
      actions={actions}
      about={
        <div data-field="run-facts" className="grid max-w-4xl gap-2 pt-1">
          <div className="grid gap-x-8 gap-y-2 sm:grid-cols-2">
            {is.length > 0 && <Facts facts={is} />}
            <Facts facts={went} />
          </div>
          {given && (
            <Facts
              facts={[
                {
                  label: "Sign-off",
                  field: "run-verdict",
                  value: (
                    <>
                      {given.type === "superseded" ? (
                        <>
                          Superseded by{" "}
                          <Link to={runAddress(nameOf(given.by_run))} className="font-mono text-link underline">
                            {runName(nameOf(given.by_run))}
                          </Link>
                          {signer && `, said ${signer}`}
                        </>
                      ) : (
                        `${VERDICT[given.type]}${signer ? ` by ${signer}` : ""}`
                      )}
                      , {day(v.verdict?.ts_ms)}
                      {given.type === "rejected" && given.reason && `. “${given.reason}”`}
                    </>
                  ),
                },
              ]}
            />
          )}
        </div>
      }
      tabs={tabs}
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

const VERDICTS: { value: Verdict["type"]; label: string; about: string }[] = [
  { value: "accepted", label: "Accepted", about: "These are the results to use." },
  { value: "rejected", label: "Rejected", about: "These results are not to be used." },
  { value: "superseded", label: "Superseded", about: "Another run's results are to be used." },
  { value: "cleared", label: "No verdict", about: "Takes back a sign-off." },
];

/** A person's verdict on a run, within its analysis (ARCHITECTURE.md §18). */
function SignOff({ v, onChanged, onClose }: { v: RunView; onChanged: () => void; onClose: () => void }) {
  // It opens at the verdict that stands, and rejecting the run again keeps
  // the reason, unless someone changes it.
  const given = v.verdict?.verdict;
  const succeeded = v.state === "succeeded";
  const [verdict, setVerdict] = useState<Verdict["type"]>(given?.type ?? (succeeded ? "accepted" : "rejected"));
  const [reason, setReason] = useState((given?.type === "rejected" && given.reason) || "");
  const [supersededBy, setSupersededBy] = useState(given?.type === "superseded" ? given.by_run : "");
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
        <fieldset className="grid gap-1.5">
          <legend className="mb-1.5 font-mono font-semibold">Verdict</legend>
          {VERDICTS.filter((c) => (c.value === "accepted" ? succeeded : c.value !== "cleared" || given)).map((c) => (
            <label key={c.value} className="flex items-baseline gap-2">
              <input type="radio" name="verdict" value={c.value} checked={verdict === c.value} onChange={() => setVerdict(c.value)} />
              <span>
                <span className="font-semibold">{c.label}</span> <span className="text-ink-2">{c.about}</span>
              </span>
            </label>
          ))}
          {!succeeded && <p className="text-muted">Only a run that succeeded can be accepted.</p>}
        </fieldset>
        <div className="grid max-w-xl gap-3">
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
            <p data-field="already-accepted" className="text-warn-ink">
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

/** A samplesheet that the run read: its name, or a link to the one that the
 * launch form built. */
function Samplesheets({ v }: { v: RunView }) {
  const sheets = Object.entries(v.samplesheets ?? {});
  if (sheets.length === 0) return null;
  return (
    <Card title={sheets.length === 1 ? "Samplesheet" : "Samplesheets"}>
      <ul data-field="samplesheets" className="grid gap-1">
        {sheets.map(([sheet, location]) => {
          const built = builtSheet(location);
          return (
            <li key={sheet} className="wrap-anywhere">
              {built ? (
                <Link to={fileAddress(built, { run: runKey(v) })} className="text-link underline">
                  Built in the launch form
                </Link>
              ) : (
                <Mono>{location}</Mono>
              )}
            </li>
          );
        })}
      </ul>
    </Card>
  );
}

/** Which files the pipeline was, and the run's own ID. */
function Origin({ v }: { v: RunView }) {
  const pv = v.pipeline_version;
  const version = useFetch(`pipeline:${pv?.name ?? ""}@${pv?.version ?? ""}`, (signal) =>
    pv?.name && pv.version ? getPipeline(pv.name, pv.version, signal) : Promise.resolve(undefined),
  );
  return (
    <Card title="Pipeline">
      <Facts
        facts={[
          ...(v.pipeline || pv?.name
            ? [
                {
                  label: "Version",
                  value:
                    pv?.name && pv.version ? (
                      <Link to={pipelineAddress(pv.name, pv.version)} className="text-link underline">
                        {pipelineName(pv, v.pipeline)}
                      </Link>
                    ) : (
                      pipelineName(pv, v.pipeline)
                    ),
                },
              ]
            : []),
          ...(version.data ? [{ label: "Source", field: "source", value: <Source source={version.data.source} /> }] : []),
          { label: "Run ID", field: "run-id", value: <Mono>{v.run_id}</Mono> },
        ]}
      />
    </Card>
  );
}

const TABS = { overview: "Overview", steps: "Steps", results: "Results", inputs: "Inputs", history: "History" };
type TabName = keyof typeof TABS;

export function Run() {
  const { run = "" } = useParams();
  const navigate = useNavigate();
  const [at] = useSearchParams();
  const search = at.toString();
  const fetched = useFetch(`run:${run}`, (signal) => getRun(run, signal));
  // The address changes from the run's ID to its name once that is known. It
  // is the same run, so it stays on the page while it is asked for again.
  const last = useRef<RunView>(undefined);
  if (fetched.data) last.current = fetched.data;
  const same = [last.current?.run_id, last.current?.number?.toLowerCase()].includes(run);
  const view = { ...fetched, data: fetched.data ?? (same ? last.current : undefined) };
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const analyses = useFetch("analyses", (signal) => listAnalyses(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const can = (action: Action) => allowed(permissions.data, action);
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  // A link with the run ID, or in capitals, opens the page at the run's
  // number in lowercase.
  const number = view.data?.number;
  useEffect(() => {
    if (number && run !== number.toLowerCase()) navigate(`${runAddress({ run_id: run, number })}${search && `?${search}`}`, { replace: true });
  }, [number, run, search, navigate]);
  const [readings, setReadings] = useState<Record<string, Reading>>({});
  const [clock, setNow] = useState(Date.now());
  // A lost run's steps stopped when it was last seen.
  const now = view.data?.state === "lost" ? (view.data.lost?.last_seen_ms ?? clock) : clock;
  const [panel, setPanel] = useState<"details" | "verdict" | "stop" | "cleanup">();
  /** Whether the run's address was copied, or why not. */
  const [copied, setCopied] = useState<"yes" | "no">();
  const toggle = (which: typeof panel) => setPanel(panel === which ? undefined : which);
  // What is open belongs to one run: a link leads from one to another.
  useEffect(() => {
    setPanel(undefined);
    setCopied(undefined);
  }, [view.data?.run_id]);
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
  useInterval(view.poll, followed ? 30_000 : 2_000, view.data !== undefined && isGoing(view.data.state));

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
  const going = isGoing(v.state);

  const canRunAgain = !going && v.pipeline_version?.version != null && permissions.data !== undefined && whyNotStart(permissions.data) === undefined;
  const canStop = going && !v.stop && can("stop-run");
  const canCleanUp = v.state === "succeeded" && !v.cleanup && can("clean-up-run");
  // A run is signed off only within its analysis.
  const canSignOff = v.analysis != null && can("sign-off");
  const canEdit =
    (can("title-run") || can("file-run-in-analysis") || (!v.analysis && can("file-run"))) && projects.data !== undefined && analyses.data !== undefined;
  const changed = () => {
    view.reload();
    projects.reload();
    analyses.reload();
  };

  const asked = at.get("tab") ?? "";
  const tab: TabName = Object.hasOwn(TABS, asked) ? (asked as TabName) : "overview";
  const address = (t: TabName, step?: string) =>
    runAddress(v) + (t === "overview" ? "" : `?tab=${t}${step ? `&step=${encodeURIComponent(step)}` : ""}`);
  const failedGroups = [...new Set(failed.map((s) => s.group))];
  /** Why none of a step's tasks ran. */
  const why = (group: string) => {
    const missed = [...new Set((groups.get(group) ?? []).map((s) => missedInput(v, s)))];
    return missed.every((i) => i !== undefined)
      ? `${missed.length === 1 ? `input ${missed[0]}` : `${missed.length} inputs`} could not be copied`
      : failedGroups.length
        ? `${failedGroups.join(", ")} failed`
        : undefined;
  };
  const copyAddress = async () => {
    try {
      await navigator.clipboard.writeText(location.origin + runAddress(v));
      setCopied("yes");
    } catch {
      // A browser lets a page copy only at https:// or on this computer.
      setCopied("no");
    }
  };

  const rows: StepRow[] = order.map((group) => {
    const list = groups.get(group) ?? [];
    const many = shape.fanned.includes(group);
    const total = totals.get(group);
    const single = list[0];
    const n = (t: Tone) => list.filter((s) => toneOf(s.state) === t).length;
    return {
      name: group,
      to: address("steps", group),
      note: many ? "once per row" : "once",
      tone: toneOfAll(list),
      total: total ?? list.length,
      done: n("ok"),
      running: n("run"),
      failed: n("bad"),
      count: countWords(list, total, v.state, why(group), shape.waits.get(group)),
      time: many ? groupTime(list, now, readings) : single ? stepTime(single, now, readings[single.name]) || "–" : "–",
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
            {canSignOff && (
              <Button aria-expanded={panel === "verdict"} onClick={() => toggle("verdict")}>
                Sign off
              </Button>
            )}
            {canRunAgain && <Button to={againAddress(v)}>Run again</Button>}
            {canStop && (
              <Button aria-expanded={panel === "stop"} onClick={() => toggle("stop")}>
                Stop this run
              </Button>
            )}
            <Menu
              items={[
                ...(canEdit ? [{ label: "Edit details", onChoose: () => setPanel("details") }] : []),
                { label: "Compare with another run", onChoose: () => navigate(`${runAddress(v)}/compare`) },
                { label: "Copy the run's address", onChoose: () => void copyAddress() },
                ...(canCleanUp ? [{ label: "Clean up this run", onChoose: () => setPanel("cleanup") }] : []),
              ]}
            />
          </>
        }
        tabs={<Tabs label="Parts of this run" tabs={(Object.keys(TABS) as TabName[]).map((t) => ({ label: TABS[t], to: address(t), here: t === tab }))} />}
      />
      <NotUpdating late={view.late} />
      <div role="status" className="empty:hidden">
        {copied === "yes" && <p className="text-ink-2">Copied the run's address.</p>}
        {copied === "no" && (
          <p className="text-ink-2">
            Your browser did not let elrio copy the address. It is <Mono>{location.origin + runAddress(v)}</Mono>
          </p>
        )}
      </div>
      {canStop && panel === "stop" && (
        <StopRun run={run} name={v.number ?? "this run"} started interrupted={v.state === "interrupted"} onStopped={view.reload} onClose={() => setPanel(undefined)} />
      )}
      {canCleanUp && panel === "cleanup" && (
        <CleanUpRun run={run} name={v.number ?? "this run"} onCleaned={view.reload} onClose={() => setPanel(undefined)} />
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
      {tab === "overview" && (
        <>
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
          {v.interrupted && (
            <Banner tone="warn" title="This run is interrupted">
              <p data-field="interrupted" className="border-t border-warn-line px-4 py-2">
                The elrio that ran it, on {v.interrupted.host}, was last seen {when(v.interrupted.last_seen_ms)}. The run waits until {when(v.interrupted.until_ms)} for another to
                take it over, as <Mono>elrio serve</Mono> does by itself. Steps that were running go on, and no more start until then.
                {v.stop && " It was asked to stop, and does so once it is taken over."}
              </p>
            </Banner>
          )}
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
            {Object.keys(v.left_out ?? {}).length > 0 && (
              <ul data-field="left-out" className="grid gap-0.5 border-t border-line px-4 py-2.5 text-ink-2">
                {Object.entries(v.left_out ?? {}).map(([name, why]) => (
                  <li key={name} className="wrap-anywhere">
                    <Mono>{name}</Mono> was left out: {why}
                  </li>
                ))}
              </ul>
            )}
          </Card>
        </>
      )}
      {tab === "steps" && (
        <RunSteps
          key={v.run_id}
          v={v}
          run={run}
          shape={shape}
          why={why}
          now={now}
          readings={readings}
          asked={at.get("step") ?? undefined}
          onChoose={(step) => navigate(address("steps", step), { replace: true })}
        />
      )}
      {tab === "results" && (
        <>
          <Results v={v} tasks={ordered} />
          <FilesBetween v={v} tasks={ordered} />
        </>
      )}
      {tab === "inputs" && (
        <>
          <Samplesheets v={v} />
          <WentIn v={v} order={order} groups={groups} />
          <Origin v={v} />
        </>
      )}
      {tab === "history" && <RunHistory v={v} projects={projects.data ?? []} analyses={analyses.data ?? []} accounts={accounts.data ?? []} />}
    </div>
  );
}

// Every run, newest first, one row each (ARCHITECTURE.md §15),
// or one project's runs (ARCHITECTURE.md §18). The list refreshes by
// itself: every 2 seconds while any run is running, else every 10.
import { useEffect, useState, type FormEvent } from "react";
import { Link, useNavigate, useParams } from "react-router";
import {
  addMember,
  addProjectFolder,
  allowed,
  countRuns,
  getPermissions,
  listAccounts,
  listMembers,
  listProjectFolders,
  listProjects,
  listRuns,
  projectAddress,
  removeMember,
  removeProjectFolder,
  runAddress,
  runName,
  type Account,
  type RunSummary,
  type Verdict,
} from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { NotUpdating } from "../components/NotUpdating";
import { ErrorPage } from "../components/ErrorPage";
import { AskFirst, type Question } from "../components/ui/AskFirst";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Chips } from "../components/ui/Chips";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ProgressBar } from "../components/ui/ProgressBar";
import { ScrollTable } from "../components/ui/ScrollTable";
import { day, duration, pipelineName, toneOf, toneOfVerdict, verdictWords, who } from "../lib/format";

type Filter = "all" | RunSummary["state"];

/** On a server with logins, who sees a project's runs, and, for an admin,
 * adding and removing them (ARCHITECTURE.md §18). */
function Members({ projectKey, manage, accounts }: { projectKey: string; manage: boolean; accounts: Account[] }) {
  const members = useFetch(`members:${projectKey}`, (signal) => listMembers(projectKey, signal));
  const [chosen, setChosen] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const [asking, setAsking] = useState<Question>();
  const act = async (what: () => Promise<unknown>) => {
    setBusy(true);
    setError(undefined);
    try {
      await what();
      setChosen("");
      members.reload();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  const all = members.data ?? [];
  const others = accounts.filter((a) => !a.removed && !all.some((m) => m.number === a.number));
  return (
    <Card title="Members">
      <div data-field="members" className="grid gap-3 p-4">
        <p className="text-sm text-muted">Only members see this project's runs. Admins see every project.</p>
        {members.error && <Problem error={members.error} />}
        {members.data && (
          <ul className="grid gap-1">
            {all.length === 0 && <li className="text-muted">No members yet.</li>}
            {all.map((m) => (
              <li key={m.number} className="flex flex-wrap items-center gap-3">
                <span className="font-semibold text-ink">{m.name}</span>
                <Mono>{m.email}</Mono>
                {manage && (
                  <Button
                    variant="quiet"
                    disabled={busy}
                    onClick={() =>
                      setAsking({
                        title: `Remove ${m.name} from this project?`,
                        children: <p>{`${m.name} no longer sees this project's runs, unless they are an admin.`}</p>,
                        yes: "Remove from the project",
                        act: () => removeMember(projectKey, m.number).then(members.reload),
                      })
                    }
                  >
                    Remove {m.name}
                  </Button>
                )}
              </li>
            ))}
          </ul>
        )}
        {manage && (
          <form
            className="flex flex-wrap items-end gap-3"
            onSubmit={(e: FormEvent) => {
              e.preventDefault();
              void act(() => addMember(projectKey, chosen));
            }}
          >
            <Field id="add-member" label="Add a member">
              <select id="add-member" className={inputClass} value={chosen} required onChange={(e) => setChosen(e.target.value)}>
                <option value="">Choose an account</option>
                {others.map((a) => (
                  <option key={a.number} value={String(a.number)}>
                    {a.name} ({a.email})
                  </option>
                ))}
              </select>
            </Field>
            <Button variant="primary" type="submit" disabled={busy || chosen === ""}>
              Add
            </Button>
          </form>
        )}
        {error && <Problem error={error} />}
        {asking && <AskFirst {...asking} onClose={() => setAsking(undefined)} />}
      </div>
    </Card>
  );
}

/** The project's S3 folders: on a server with logins, only its members and
 * admins may browse them or start runs on their files. */
function Folders({ projectKey, manage }: { projectKey: string; manage: boolean }) {
  const folders = useFetch(`folders:${projectKey}`, (signal) => listProjectFolders(projectKey, signal));
  const [folder, setFolder] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const [asking, setAsking] = useState<Question>();
  const act = async (what: () => Promise<unknown>) => {
    setBusy(true);
    setError(undefined);
    try {
      await what();
      setFolder("");
      folders.reload();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  const all = folders.data ?? [];
  return (
    <Card title="S3 folders">
      <div data-field="project-folders" className="grid gap-3 p-4">
        <p className="text-sm text-muted">
          Only this project's members and admins can browse these folders or start runs on their files. A folder that no project lists is open to
          anyone who may start runs.
        </p>
        {folders.error && <Problem error={folders.error} />}
        {folders.data && (
          <ul className="grid gap-1">
            {all.length === 0 && <li className="text-muted">No folders yet.</li>}
            {all.map((f) => (
              <li key={f.folder} className="flex flex-wrap items-center gap-3">
                <Mono>{f.folder}</Mono>
                {manage && (
                  <Button
                    variant="quiet"
                    disabled={busy}
                    onClick={() =>
                      setAsking({
                        title: `Remove ${f.folder}?`,
                        children: (
                          <p>
                            The files stay where they are. Unless another project lists this folder, anyone who may start runs can then browse it and
                            start runs on its files.
                          </p>
                        ),
                        yes: "Remove the folder",
                        act: () => removeProjectFolder(projectKey, f.folder).then(folders.reload),
                      })
                    }
                  >
                    Remove {f.folder}
                  </Button>
                )}
              </li>
            ))}
          </ul>
        )}
        {manage && (
          <form
            className="flex flex-wrap items-end gap-3"
            onSubmit={(e: FormEvent) => {
              e.preventDefault();
              void act(() => addProjectFolder(projectKey, folder.trim()));
            }}
          >
            <Field id="add-folder" label="Add an S3 folder" hint="Such as s3://lab-data/client-a/.">
              <input id="add-folder" className={inputClass} value={folder} required onChange={(e) => setFolder(e.target.value)} />
            </Field>
            <Button variant="primary" type="submit" disabled={busy || folder.trim() === ""}>
              Add the folder
            </Button>
          </form>
        )}
        {error && <Problem error={error} />}
        {asking && <AskFirst {...asking} onClose={() => setAsking(undefined)} />}
      </div>
    </Card>
  );
}

const STATE: Record<string, string> = { running: "Running", failed: "Failed", succeeded: "Succeeded", cancelled: "Cancelled", lost: "Lost" };
const VERDICT: Record<Verdict["type"], string> = { accepted: "Accepted", rejected: "Rejected", superseded: "Superseded", cleared: "" };

function took(r: RunSummary, now: number): string {
  // A lost run never ended: how long it ran is not known.
  if (r.started_ms == null || (r.state === "lost" && r.ended_ms == null)) return "–";
  return duration((r.ended_ms ?? now) - r.started_ms);
}

function progress(r: RunSummary): string {
  const s = r.steps;
  // Such as a run whose only step runs for some of its rows.
  if (s.total === 0 && s.at_least) return "Number of tasks not known yet";
  const parts = [`${s.done + s.reused} of ${s.at_least ? "at least " : ""}${s.total} ${s.total === 1 ? "task" : "tasks"}`];
  if (s.reused) parts.push(`${s.reused} reused`);
  if (s.running) parts.push(`${s.running} running`);
  if (s.queued) parts.push(`${s.queued} waiting for a machine`);
  if (s.failed) parts.push(`${s.failed} failed`);
  if (s.cancelled) parts.push(`${s.cancelled} cancelled`);
  return parts.join(" · ");
}

/** How many more runs each press of the button shows. */
const PAGE = 50;
/** The most runs that the server sends at once. */
const MOST = 200;

/** The newest `want` runs, in as many answers as that takes. */
async function newestRuns(opts: Parameters<typeof listRuns>[0], want: number, signal: AbortSignal) {
  const runs: RunSummary[] = [];
  while (runs.length < want) {
    const limit = Math.min(MOST, want - runs.length);
    const got = await listRuns({ ...opts, before: runs.at(-1)?.run_id, limit }, signal);
    runs.push(...got);
    if (got.length < limit) break;
  }
  return { want, runs };
}

/** The runs of a project, or all of them, at one state or any: the newest,
 * and as many older ones as were asked for. Each look asks for every run
 * shown. Asking only for the newest left the older rows out of date, and
 * left out an older run that came to be at the chosen state. */
function useRuns(project: string | undefined, state: RunSummary["state"] | undefined) {
  const key = `runs:${project ?? ""}:${state ?? ""}`;
  const [asked, setAsked] = useState({ key, want: PAGE });
  const want = asked.key === key ? asked.want : PAGE;
  const list = useFetch(key, (signal) => newestRuns({ project, state }, want, signal));
  const { reload } = list;
  useEffect(() => {
    if (want > PAGE) reload();
  }, [want, reload]);
  const runs = list.data?.runs ?? [];
  const showOlder = () => setAsked({ key, want: Math.max(want, runs.length) + PAGE });
  return { list, runs, showOlder, busy: (list.data?.want ?? 0) < want };
}

export function Runs() {
  const params = useParams();
  const navigate = useNavigate();
  // Keys are read in any case; the address is always lowercase.
  const key = params.key?.toUpperCase();
  useEffect(() => {
    if (params.key && params.key !== params.key.toLowerCase()) navigate(projectAddress(params.key), { replace: true });
  }, [params.key, navigate]);
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const projectName = (k?: string | null) => projects.data?.find((p) => p.key === k)?.name ?? k ?? "–";
  const [filter, setFilter] = useState<Filter>("all");
  const { list, runs, showOlder, busy } = useRuns(key, filter === "all" ? undefined : filter);
  // How many there are of each: the rows shown cannot say.
  const counts = useFetch(`run-counts:${key ?? ""}`, (signal) => countRuns(key, signal));
  const running = (counts.data?.running ?? 0) > 0 || runs.some((r) => r.state === "running");
  // Many rows take several answers, so those are asked for less often.
  useInterval(list.poll, running && runs.length <= MOST ? 2_000 : 10_000, list.data !== undefined);
  useInterval(counts.poll, 10_000, true);
  // A run that started or ended changes them at once.
  const states = runs.map((r) => `${r.run_id}:${r.state}`).join();
  const recount = counts.reload;
  useEffect(() => {
    if (states) recount();
  }, [states, recount]);
  const now = Date.now();
  const n = counts.data;
  const none = n?.total === 0 && runs.length === 0;
  // The list shows before its counts are known, and without them.
  const any = runs.length > 0 || (n?.total ?? 0) > 0;
  // The chosen filter stays, though its last run may have moved on.
  const chips = [
    { value: "all" as const, label: n ? `All ${n.total}` : "All" },
    ...(["running", "failed", "succeeded", "cancelled", "lost"] as const)
      .filter((f) => (n?.[f] ?? 0) > 0 || f === filter)
      .map((f) => ({ value: f, label: `${STATE[f]} ${n?.[f] ?? 0}` })),
  ];
  const facts = n ? [n.running ? `${n.running} running` : "Nothing running", n.failed ? `${n.failed} failed` : ""].filter(Boolean) : [];
  const more = (n ? (filter === "all" ? n.total : n[filter]) : 0) - runs.length;
  const next = Math.min(PAGE, more);
  if (key && projects.data && !projects.data.some((p) => p.key === key)) {
    return <ErrorPage what="project" name={key} on={{ label: "See all projects", to: "/projects" }} />;
  }
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={key ? [{ label: "Projects", to: "/projects" }] : []}
        title={key ? projectName(key) : "Runs"}
        facts={key ? [<Mono key="key">{key}</Mono>, ...facts] : facts}
      />
      <NotUpdating late={list.late ?? counts.late} />
      {list.error && <Problem error={list.error} />}
      {counts.error && !list.error && <Problem error={counts.error} />}
      {!any && !none && !list.error && !counts.error && <Loading />}
      {none && (
        <Card>
          <p className="text-muted">
            No runs {key ? "in this project " : ""}yet. Start one from a pipeline's page, under{" "}
            <Link to="/pipelines" className="text-link underline">
              Pipelines
            </Link>
            .
          </p>
        </Card>
      )}
      {any && (
        <Card title={key ? "Runs, newest first" : "Every run, newest first"} flush actions={<Chips label="Show runs" options={chips} value={filter} onChange={setFilter} />}>
          <ScrollTable
            label="Runs"
            height="none"
            wide
            rows={runs}
            rowKey={(r) => r.run_id}
            rowProps={(r) => ({ "data-run": r.run_id })}
            empty={list.data ? "No runs in this state." : "Loading…"}
            columns={[
              {
                key: "run",
                label: "Run",
                width: 3,
                cell: (r) => (
                  <Link to={runAddress(r)} className="grid min-w-0 gap-0.5 hover:underline">
                    <span className="flex min-w-0 items-baseline gap-2">
                      <span data-field="number" className="font-mono font-semibold whitespace-nowrap text-ink">
                        {runName(r)}
                      </span>
                      <span data-field="pipeline" className="truncate text-xs text-muted">
                        {pipelineName(r.pipeline_version, r.pipeline)}
                      </span>
                    </span>
                    {r.title && (
                      <span data-field="title" className="wrap-anywhere text-ink-2">
                        {r.title}
                      </span>
                    )}
                  </Link>
                ),
              },
              ...(key
                ? []
                : [
                    {
                      key: "project",
                      label: "Project",
                      width: 1.1,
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
                  ]),
              {
                key: "state",
                label: "Status",
                width: 1.2,
                cell: (r) => (
                  <span className="flex flex-wrap gap-1">
                    <span data-field="state">
                      <Badge tone={toneOf(r.state)}>{STATE[r.state] ?? r.state}</Badge>
                    </span>
                    {r.verdict && (
                      <span data-field="verdict" title={verdictWords(r.verdict.verdict)}>
                        <Badge tone={toneOfVerdict(r.verdict.verdict)}>{VERDICT[r.verdict.verdict.type]}</Badge>
                      </span>
                    )}
                  </span>
                ),
              },
              {
                key: "progress",
                label: "Progress",
                width: 1.7,
                cell: (r) => (
                  <ProgressBar
                    total={r.steps.total}
                    done={r.steps.done + r.steps.reused}
                    running={r.steps.running}
                    failed={r.steps.failed}
                    label={progress(r)}
                  />
                ),
              },
              {
                key: "by",
                label: "Started by",
                width: 1.1,
                cell: (r) => (
                  <span
                    data-field="by"
                    className="block truncate text-ink-2"
                    title={who(r.approved_by) ? `agreed in ${who(r.approved_by, accounts.data)}` : undefined}
                  >
                    {who(r.started_by, accounts.data) ?? "–"}
                  </span>
                ),
              },
              { key: "started", label: "Started", width: 1.5, cell: (r) => <span data-field="started" className="text-ink-2">{day(r.started_ms)}</span> },
              {
                key: "took",
                label: "Took",
                width: 0.6,
                align: "end",
                cell: (r) => (
                  <span data-field="took" className="text-ink-2 tabular-nums">
                    {took(r, now)}
                  </span>
                ),
              },
            ]}
          />
          {more > 0 && list.data && (
            <div className="flex flex-wrap items-center gap-3 border-t border-line px-4 py-2">
              <Button disabled={busy} onClick={showOlder}>
                Show {next} older {next === 1 ? "run" : "runs"}
              </Button>
              <span className="text-xs text-muted">
                {runs.length} of {runs.length + more} shown
              </span>
            </div>
          )}
        </Card>
      )}
      {key && permissions.data?.account && (
        <Members projectKey={key} manage={allowed(permissions.data, "manage-accounts")} accounts={accounts.data ?? []} />
      )}
      {key && permissions.data?.account && <Folders projectKey={key} manage={allowed(permissions.data, "manage-accounts")} />}
    </section>
  );
}

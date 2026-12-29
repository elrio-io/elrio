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
  const parts = [`${s.done + s.reused} of ${s.total} ${s.total === 1 ? "task" : "tasks"}`];
  if (s.reused) parts.push(`${s.reused} reused`);
  if (s.running) parts.push(`${s.running} running`);
  if (s.queued) parts.push(`${s.queued} waiting for a machine`);
  if (s.failed) parts.push(`${s.failed} failed`);
  if (s.cancelled) parts.push(`${s.cancelled} cancelled`);
  return parts.join(" · ");
}

/** How many runs are fetched at a time. */
const PAGE = 50;

/** The runs of a project, or all of them, at one state or any: the newest,
 * kept up to date, then the older ones that were asked for. */
function useRuns(project: string | undefined, state: RunSummary["state"] | undefined) {
  const key = `runs:${project ?? ""}:${state ?? ""}`;
  const newest = useFetch(key, (signal) => listRuns({ project, state, limit: PAGE }, signal));
  // Every run shown when older ones were last asked for, and those. A run
  // that newer ones push off the first page is still here.
  const [kept, setKept] = useState<{ key: string; runs: RunSummary[] }>({ key, runs: [] });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const first = newest.data ?? [];
  const firstIds = new Set(first.map((r) => r.run_id));
  const old = kept.key === key ? kept.runs : [];
  // Nothing in common: more runs started than fit on a page since the last
  // look, so what lies between is not known. Start again from the newest.
  const rest = old.some((r) => firstIds.has(r.run_id)) ? old.filter((r) => !firstIds.has(r.run_id)) : [];
  const runs = [...first, ...rest];

  const showOlder = async () => {
    const last = runs.at(-1);
    if (!last) return;
    setBusy(true);
    setError(undefined);
    try {
      const older = await listRuns({ project, state, before: last.run_id, limit: PAGE });
      setKept({ key, runs: [...runs, ...older] });
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  /** Asks again for each older run that had not ended. */
  const refreshOlder = async () => {
    for (const [i, r] of runs.entries()) {
      if (firstIds.has(r.run_id) || r.state !== "running") continue;
      const before = runs[i - 1]?.run_id;
      // One that fails is asked for again next time.
      const [now] = await listRuns({ project, before, limit: 1 }).catch(() => []);
      if (now?.run_id !== r.run_id) continue;
      setKept((k) => (k.key === key ? { key, runs: k.runs.map((x) => (x.run_id === now.run_id ? now : x)) } : k));
    }
  };
  useInterval(() => void refreshOlder(), 5_000, rest.some((r) => r.state === "running"));
  return { newest, runs, showOlder, busy, error };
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
  const list = useRuns(key, filter === "all" ? undefined : filter);
  const { newest } = list;
  // How many there are of each: the rows shown cannot say.
  const counts = useFetch(`run-counts:${key ?? ""}`, (signal) => countRuns(key, signal));
  const running = (counts.data?.running ?? 0) > 0 || list.runs.some((r) => r.state === "running");
  useInterval(newest.poll, running ? 2_000 : 10_000, newest.data !== undefined);
  useInterval(counts.poll, 10_000, true);
  // A run that started or ended changes them at once.
  const states = (newest.data ?? []).map((r) => `${r.run_id}:${r.state}`).join();
  const recount = counts.reload;
  useEffect(() => {
    if (states) recount();
  }, [states, recount]);
  const now = Date.now();
  const n = counts.data;
  const none = n?.total === 0 && list.runs.length === 0;
  // The list shows before its counts are known, and without them.
  const any = list.runs.length > 0 || (n?.total ?? 0) > 0;
  // The chosen filter stays, though its last run may have moved on.
  const chips = [
    { value: "all" as const, label: n ? `All ${n.total}` : "All" },
    ...(["running", "failed", "succeeded", "cancelled", "lost"] as const)
      .filter((f) => (n?.[f] ?? 0) > 0 || f === filter)
      .map((f) => ({ value: f, label: `${STATE[f]} ${n?.[f] ?? 0}` })),
  ];
  const facts = n ? [n.running ? `${n.running} running` : "Nothing running", n.failed ? `${n.failed} failed` : ""].filter(Boolean) : [];
  const more = (n ? (filter === "all" ? n.total : n[filter]) : 0) - list.runs.length;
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
      <NotUpdating late={newest.late ?? counts.late} />
      {newest.error && <Problem error={newest.error} />}
      {counts.error && !newest.error && <Problem error={counts.error} />}
      {!any && !none && !newest.error && !counts.error && <Loading />}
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
            rows={list.runs}
            rowKey={(r) => r.run_id}
            rowProps={(r) => ({ "data-run": r.run_id })}
            empty={newest.data ? "No runs in this state." : "Loading…"}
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
          {(more > 0 || list.error) && newest.data && (
            <div className="flex flex-wrap items-center gap-3 border-t border-line px-4 py-2">
              <Button disabled={list.busy} onClick={() => void list.showOlder()}>
                Show {next} older {next === 1 ? "run" : "runs"}
              </Button>
              <span className="text-xs text-muted">
                {list.runs.length} of {list.runs.length + more} shown
              </span>
              {list.error && <Problem error={list.error} />}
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

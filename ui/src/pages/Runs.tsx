// Every run, newest first, one row each (ARCHITECTURE.md §15),
// or one project's runs (ARCHITECTURE.md §18). The list refreshes by
// itself: every 2 seconds while any run is running, else every 10.
import { useEffect, useState, type FormEvent } from "react";
import { Link, useNavigate, useParams } from "react-router";
import {
  addMember,
  addProjectFolder,
  allowed,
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
  type Account,
  type RunSummary,
} from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { NotUpdating } from "../components/NotUpdating";
import { AskFirst, type Question } from "../components/ui/AskFirst";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Chips } from "../components/ui/Chips";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ProgressBar } from "../components/ui/ProgressBar";
import { ScrollTable } from "../components/ui/ScrollTable";
import { duration, pipelineName, toneOf, when, who } from "../lib/format";

type Filter = "all" | "running" | "failed" | "succeeded" | "lost";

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

const STATE: Record<string, string> = { running: "Running", failed: "Failed", succeeded: "Succeeded", lost: "Lost" };

function took(r: RunSummary, now: number): string {
  // A lost run never ended: how long it ran is not known.
  if (r.started_ms == null || (r.state === "lost" && r.ended_ms == null)) return "–";
  return duration((r.ended_ms ?? now) - r.started_ms);
}

function progress(r: RunSummary): string {
  const s = r.steps;
  const parts = [`${s.done + s.reused} of ${s.total} steps`];
  if (s.reused) parts.push(`${s.reused} reused`);
  if (s.running) parts.push(`${s.running} running`);
  if (s.queued) parts.push(`${s.queued} waiting for a machine`);
  if (s.failed) parts.push(`${s.failed} failed`);
  return parts.join(" · ");
}

export function Runs() {
  const params = useParams();
  const navigate = useNavigate();
  // Keys are read in any case; the address is always lowercase.
  const key = params.key?.toUpperCase();
  useEffect(() => {
    if (params.key && params.key !== params.key.toLowerCase()) navigate(projectAddress(params.key), { replace: true });
  }, [params.key, navigate]);
  const runs = useFetch(`runs:${key ?? ""}`, (signal) => listRuns({ project: key }, signal));
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const projectName = (k?: string | null) => projects.data?.find((p) => p.key === k)?.name ?? k ?? "–";
  const [filter, setFilter] = useState<Filter>("all");
  const running = runs.data?.some((r) => r.state === "running") ?? false;
  useInterval(runs.poll, running ? 2_000 : 10_000, runs.data !== undefined);
  const now = Date.now();
  const all = runs.data ?? [];
  const count = (f: Filter) => all.filter((r) => r.state === f).length;
  const shown = all.filter((r) => filter === "all" || r.state === filter);
  const chips = [
    { value: "all" as const, label: `All ${all.length}` },
    ...(["running", "failed", "succeeded", "lost"] as const)
      .filter((f) => count(f) > 0)
      .map((f) => ({ value: f, label: `${STATE[f]} ${count(f)}` })),
  ];
  const facts = [count("running") ? `${count("running")} running` : "Nothing running", count("failed") ? `${count("failed")} failed` : ""].filter(Boolean);
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={key ? [{ label: "Projects", to: "/projects" }] : []}
        title={key ? projectName(key) : "Runs"}
        facts={runs.data ? (key ? [<Mono key="key">{key}</Mono>, ...facts] : facts) : []}
      />
      <NotUpdating late={runs.late} />
      {runs.error && <Problem error={runs.error} />}
      {!runs.data && !runs.error && <Loading />}
      {runs.data && all.length === 0 && (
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
      {all.length > 0 && (
        <Card title={key ? "Runs, newest first" : "Every run, newest first"} flush actions={<Chips label="Show runs" options={chips} value={filter} onChange={setFilter} />}>
          <ScrollTable
            label="Runs"
            height="none"
            wide
            rows={shown}
            rowKey={(r) => r.run_id}
            rowProps={(r) => ({ "data-run": r.run_id })}
            empty="No runs in this state."
            columns={[
              {
                key: "run",
                label: "Run",
                width: 2.2,
                cell: (r) => (
                  <Link to={runAddress(r)} className="grid min-w-0 gap-0.5 hover:underline">
                    <span className="flex min-w-0 items-baseline gap-2">
                      <Mono>
                        <span data-field="number" className="font-semibold text-ink">
                          {r.number ?? r.run_id.slice(0, 12)}
                        </span>
                      </Mono>
                      {r.title && (
                        <span data-field="title" className="truncate text-ink-2">
                          {r.title}
                        </span>
                      )}
                    </span>
                    <span data-field="pipeline" className="truncate text-xs text-muted">
                      {pipelineName(r.pipeline_version, r.pipeline)}
                    </span>
                  </Link>
                ),
              },
              ...(key
                ? []
                : [
                    {
                      key: "project",
                      label: "Project",
                      width: 1.2,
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
                width: 1.1,
                cell: (r) => (
                  <span data-field="state">
                    <Badge tone={toneOf(r.state)}>{STATE[r.state] ?? r.state}</Badge>
                  </span>
                ),
              },
              {
                key: "progress",
                label: "Progress",
                width: 2,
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
                key: "tasks",
                label: "Tasks",
                width: 0.8,
                align: "end",
                cell: (r) => (
                  <span data-field="tasks" className="tabular-nums">
                    {r.steps.total || "–"}
                  </span>
                ),
              },
              {
                key: "by",
                label: "Started by",
                width: 1.4,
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
              { key: "started", label: "Started", width: 1.2, cell: (r) => <span className="text-ink-2">{when(r.started_ms)}</span> },
              {
                key: "took",
                label: "Took",
                width: 0.8,
                align: "end",
                cell: (r) => (
                  <span data-field="took" className="text-ink-2 tabular-nums">
                    {took(r, now)}
                  </span>
                ),
              },
            ]}
          />
        </Card>
      )}
      {key && permissions.data?.account && (
        <Members projectKey={key} manage={allowed(permissions.data, "manage-accounts")} accounts={accounts.data ?? []} />
      )}
      {key && permissions.data?.account && <Folders projectKey={key} manage={allowed(permissions.data, "manage-accounts")} />}
    </section>
  );
}

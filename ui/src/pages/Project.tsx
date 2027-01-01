// One project (ARCHITECTURE.md §18): its runs, its analyses and, on a server
// with logins, who sees them and its S3 folders, each a tab with an address.
// `/projects/-` has the runs and analyses that are in no project.
import { useEffect, useState, type FormEvent } from "react";
import { useNavigate, useParams, useSearchParams } from "react-router";
import {
  addMember,
  addProjectFolder,
  allowed,
  getPermissions,
  listAccounts,
  listAnalyses,
  listMembers,
  listProjectFolders,
  listProjects,
  NO_PROJECT,
  projectAddress,
  removeMember,
  removeProjectFolder,
  setProjectCleanup,
  type Account,
} from "../api/client";
import { useFetch } from "../api/useFetch";
import { BucketsCard } from "../components/BucketsCard";
import { AddAnalysis, AnalysisTable } from "../components/AnalysisTable";
import { Loading, Mono, Problem } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { NewRunButton, WhichPipeline } from "../components/NewRun";
import { RunList } from "../components/RunList";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { AskFirst, type Question } from "../components/ui/AskFirst";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ScrollTable } from "../components/ui/ScrollTable";
import { Tabs } from "../components/ui/Tabs";

/** On a server with logins, who sees a project's runs, and, for an admin,
 * adding and removing them (ARCHITECTURE.md §18). */
function Members({ projectKey, manage, accounts }: { projectKey: string; manage: boolean; accounts: Account[] }) {
  const members = useFetch(`members:${projectKey}`, (signal) => listMembers(projectKey, signal));
  const [chosen, setChosen] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const adding = useAdding();
  const [asking, setAsking] = useState<Question>();
  const act = async (what: () => Promise<unknown>) => {
    setBusy(true);
    setError(undefined);
    try {
      await what();
      setChosen("");
      adding.stop();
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
    <Card title="Members" flush actions={manage && <AddButton adding={adding} secondary>Add a member</AddButton>}>
      <div data-field="members">
        <p className="px-4 py-3 text-ink-2">Only members see this project's runs. Admins see every project.</p>
        {manage && adding.open && (
          <form
            className="flex flex-wrap items-end gap-3 border-t border-line p-4"
            onSubmit={(e: FormEvent) => {
              e.preventDefault();
              void act(() => addMember(projectKey, chosen));
            }}
          >
            <Field id="add-member" label="Member">
              <select id="add-member" autoFocus className={inputClass} value={chosen} required onChange={(e) => setChosen(e.target.value)}>
                <option value="">Choose an account</option>
                {others.map((a) => (
                  <option key={a.number} value={String(a.number)}>
                    {a.name} ({a.email})
                  </option>
                ))}
              </select>
            </Field>
            <Button type="submit" disabled={busy || chosen === ""}>
              Add
            </Button>
          </form>
        )}
        {error && <Problem error={error} />}
        {members.error && <Problem error={members.error} />}
        {members.data && (
          <ScrollTable
            label="Members"
            height="none"
            rows={all}
            rowKey={(m) => String(m.number)}
            rowProps={(m) => ({ "data-member": m.email })}
            empty="No members yet."
            columns={[
              { key: "name", label: "Name", narrow: "title", cell: (m) => <span className="font-semibold">{m.name}</span> },
              { key: "email", label: "Email", width: 1.6, cell: (m) => <Mono>{m.email}</Mono> },
              ...(manage
                ? [
                    {
                      key: "remove",
                      label: "",
                      align: "end" as const,
                      width: 0.6,
                      cell: (m: Account) => (
                        <Button
                          variant="quiet"
                          disabled={busy}
                          aria-label={`Remove ${m.name}`}
                          onClick={() =>
                            setAsking({
                              title: `Remove ${m.name} from this project?`,
                              children: <p>{`${m.name} no longer sees this project's runs, unless they are an admin.`}</p>,
                              yes: "Remove from the project",
                              act: () => removeMember(projectKey, m.number).then(members.reload),
                            })
                          }
                        >
                          Remove
                        </Button>
                      ),
                    },
                  ]
                : []),
            ]}
          />
        )}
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
  const adding = useAdding();
  const [asking, setAsking] = useState<Question>();
  const act = async (what: () => Promise<unknown>) => {
    setBusy(true);
    setError(undefined);
    try {
      await what();
      setFolder("");
      adding.stop();
      folders.reload();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  const all = folders.data ?? [];
  return (
    <Card title="S3 folders" flush actions={manage && <AddButton adding={adding} secondary>Add a folder</AddButton>}>
      <div data-field="project-folders">
        <p className="px-4 py-3 text-ink-2">
          Only this project's members and admins can browse these folders or start runs on their files. A folder that no project lists is open to
          anyone who may start runs, unless it is in one of your own buckets.
        </p>
        {manage && adding.open && (
          <form
            className="flex flex-wrap items-end gap-3 border-t border-line p-4"
            onSubmit={(e: FormEvent) => {
              e.preventDefault();
              void act(() => addProjectFolder(projectKey, folder.trim()));
            }}
          >
            <Field id="add-folder" label="Folder" hint="Such as s3://lab-data/client-a/.">
              <input id="add-folder" autoFocus className={inputClass} value={folder} required onChange={(e) => setFolder(e.target.value)} />
            </Field>
            <Button type="submit" disabled={busy || folder.trim() === ""}>
              Add the folder
            </Button>
          </form>
        )}
        {error && <Problem error={error} />}
        {folders.error && <Problem error={folders.error} />}
        {folders.data && (
          <ScrollTable
            label="S3 folders"
            height="none"
            rows={all}
            rowKey={(f) => f.folder}
            rowProps={(f) => ({ "data-folder": f.folder })}
            empty="No folders yet."
            columns={[
              { key: "folder", label: "Folder", narrow: "title", width: 3, cell: (f) => <Mono>{f.folder}</Mono> },
              ...(manage
                ? [
                    {
                      key: "remove",
                      label: "",
                      align: "end" as const,
                      width: 0.6,
                      cell: (f: { folder: string }) => (
                        <Button
                          variant="quiet"
                          disabled={busy}
                          aria-label={`Remove ${f.folder}`}
                          onClick={() =>
                            setAsking({
                              title: `Remove ${f.folder}?`,
                              children: (
                                <p>
                                  The files stay where they are. Unless another project lists this folder, anyone who may start runs can then browse it and
                                  start runs on its files, unless it is in one of your own buckets.
                                </p>
                              ),
                              yes: "Remove the folder",
                              act: () => removeProjectFolder(projectKey, f.folder).then(folders.reload),
                            })
                          }
                        >
                          Remove
                        </Button>
                      ),
                    },
                  ]
                : []),
            ]}
          />
        )}
        {asking && <AskFirst {...asking} onClose={() => setAsking(undefined)} />}
      </div>
    </Card>
  );
}

/** When the project's runs are cleaned up by themselves (ARCHITECTURE.md
 * §16.9), which an admin changes. */
function Storage({ projectKey, afterDays, manage, onChanged }: { projectKey: string; afterDays: number | undefined; manage: boolean; onChanged: () => void }) {
  const [itself, setItself] = useState(afterDays !== undefined);
  const [days, setDays] = useState(String(afterDays ?? 30));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const [saved, setSaved] = useState(false);
  const save = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    setSaved(false);
    try {
      await setProjectCleanup(projectKey, itself ? Number(days) : undefined);
      setSaved(true);
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Card title="Clean up runs">
      <div data-field="project-cleanup" className="grid gap-3">
        <p className="max-w-prose text-ink-2">
          Cleaning up a run deletes the files that its steps made for each other, to save storage. Its results, history and logs stay.
        </p>
        <p data-field="cleanup-now">
          {afterDays === undefined
            ? "Runs of this project are cleaned up only by hand, from each run's page."
            : `Runs of this project are cleaned up ${afterDays} ${afterDays === 1 ? "day" : "days"} after they succeed. Accepted runs stay as they are, and so do those of a pipeline that marks no output as a result.`}
        </p>
        {manage && (
          <form className="grid gap-3" onSubmit={(e) => void save(e)}>
            <label className="flex items-center gap-2">
              <input type="checkbox" checked={itself} onChange={(e) => setItself(e.target.checked)} />
              Clean up this project's runs by themselves
            </label>
            {itself && (
              <Field id="cleanup-days" label="Days after a run succeeds" hint="Runs that have succeeded already get this many days from now.">
                <input id="cleanup-days" type="number" min={1} step={1} required className={inputClass} value={days} onChange={(e) => setDays(e.target.value)} />
              </Field>
            )}
            <div>
              <Button type="submit" disabled={busy}>
                Save
              </Button>
            </div>
            <div role="status" className="empty:hidden">
              {saved && "Saved."}
            </div>
            {error && <Problem error={error} />}
          </form>
        )}
      </div>
    </Card>
  );
}

/** The analyses of a project, or with "-" those in none. */
function Analyses({ projectKey, mayAdd }: { projectKey: string; /** Absent until the server has said. */ mayAdd: boolean | undefined }) {
  const analyses = useFetch("analyses", (signal) => listAnalyses(signal));
  const adding = useAdding();
  const mine = analyses.data?.filter((a) => (a.project ?? NO_PROJECT) === projectKey);
  return (
    <>
      {mayAdd && (
        <div className="flex justify-end">
          <AddButton adding={adding} secondary>Add an analysis</AddButton>
        </div>
      )}
      {mayAdd && adding.open && <AddAnalysis project={projectKey === NO_PROJECT ? "" : projectKey} onCancel={adding.stop} />}
      {analyses.error && <Problem error={analyses.error} />}
      {!mine && !analyses.error && <Loading />}
      {mine && <AnalysisTable analyses={mine} />}
      {mayAdd === false && (
        <p className="text-sm text-muted">
          Add, rename or file an analysis with <Mono>elrio analyses</Mono> on the command line.
        </p>
      )}
    </>
  );
}

const TABS = { runs: "Runs", analyses: "Analyses", members: "Members and folders", storage: "Storage" };
type TabName = keyof typeof TABS;

export function Project() {
  const params = useParams();
  const navigate = useNavigate();
  const [at] = useSearchParams();
  const search = at.toString();
  // Keys are read in any case; the address is always lowercase.
  const key = (params.key ?? "").toUpperCase();
  const none = key === NO_PROJECT;
  useEffect(() => {
    if (params.key && params.key !== params.key.toLowerCase()) navigate(`${projectAddress(params.key)}${search && `?${search}`}`, { replace: true });
  }, [params.key, search, navigate]);
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const adding = useAdding();
  const project = projects.data?.find((p) => p.key === key);
  if (!none && projects.data && !project) {
    return <ErrorPage what="project" name={key} on={{ label: "See all projects", to: "/projects" }} />;
  }
  // Without logins, everyone sees every project.
  const shown = (Object.keys(TABS) as TabName[]).filter((t) => (t !== "members" || !!permissions.data?.account) && (!none || (t !== "members" && t !== "storage")));
  const tab = shown.find((t) => t === at.get("tab")) ?? "runs";
  const manage = allowed(permissions.data, "manage-project");
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[{ label: "Projects", to: "/projects" }, { label: none ? "No project" : (project?.name ?? key) }]}
        title={none ? "No project" : (project?.name ?? key)}
        badge={none ? undefined : <span className="font-mono text-muted">{key}</span>}
        actions={<NewRunButton adding={adding} />}
        tabs={
          <Tabs
            label="Parts of this project"
            tabs={shown.map((t) => ({ label: TABS[t], to: projectAddress(key) + (t === "runs" ? "" : `?tab=${t}`), here: t === tab }))}
          />
        }
      />
      <WhichPipeline adding={adding} into={none ? undefined : `project=${encodeURIComponent(key)}`} />
      {tab === "runs" && <RunList key={key} project={key} />}
      {tab === "analyses" && <Analyses key={key} projectKey={key} mayAdd={allowed(permissions.data, "add-analysis")} />}
      {tab === "storage" && project && (
        <Storage key={key} projectKey={key} afterDays={project.cleanup_after_days ?? undefined} manage={manage} onChanged={projects.reload} />
      )}
      {tab === "members" && (
        <>
          <Members projectKey={key} manage={manage} accounts={accounts.data ?? []} />
          <BucketsCard key={key} projectKey={key} permissions={permissions.data} />
          <Folders projectKey={key} manage={manage} />
        </>
      )}
    </section>
  );
}

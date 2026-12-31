// The runs page: every run, or one project's runs (ARCHITECTURE.md §18),
// with who sees the project and its S3 folders below.
import { useEffect, useState, type FormEvent } from "react";
import { useNavigate, useParams } from "react-router";
import {
  addMember,
  addProjectFolder,
  allowed,
  getPermissions,
  listAccounts,
  listMembers,
  listProjectFolders,
  listProjects,
  projectAddress,
  removeMember,
  removeProjectFolder,
  type Account,
} from "../api/client";
import { useFetch } from "../api/useFetch";
import { Mono, Problem } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { NewRunButton, WhichPipeline } from "../components/NewRun";
import { RunList } from "../components/RunList";
import { useAdding } from "../components/ui/AddButton";
import { AskFirst, type Question } from "../components/ui/AskFirst";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";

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
            <Button type="submit" disabled={busy || chosen === ""}>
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
            <Button type="submit" disabled={busy || folder.trim() === ""}>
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
  const adding = useAdding();
  const project = projects.data?.find((p) => p.key === key);
  if (key && projects.data && !project) {
    return <ErrorPage what="project" name={key} on={{ label: "See all projects", to: "/projects" }} />;
  }
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={key ? [{ label: "Projects", to: "/projects" }] : []}
        title={key ? (project?.name ?? key) : "Runs"}
        facts={key ? [<Mono key="key">{key}</Mono>] : []}
        actions={<NewRunButton adding={adding} />}
      />
      <WhichPipeline adding={adding} into={key && `project=${encodeURIComponent(key)}`} />
      <RunList key={key ?? ""} project={key} />
      {key && permissions.data?.account && (
        <Members projectKey={key} manage={allowed(permissions.data, "manage-accounts")} accounts={accounts.data ?? []} />
      )}
      {key && permissions.data?.account && <Folders projectKey={key} manage={allowed(permissions.data, "manage-accounts")} />}
    </section>
  );
}

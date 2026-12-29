// Every project, with how many runs it holds, each leading to its own page
// of runs, and, with `elrio serve --allow-launch`, a button to add one
// (ARCHITECTURE.md §18).
import { useState, type FormEvent } from "react";
import { Link } from "react-router";
import { addProject, allowed, getPermissions, listProjects, projectAddress } from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ScrollTable } from "../components/ui/ScrollTable";
import { day } from "../lib/format";

function AddProject({ onAdded, onCancel }: { onAdded: () => void; onCancel: () => void }) {
  const [name, setName] = useState("");
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    try {
      await addProject(name.trim(), key.trim() || undefined);
      onAdded();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
      setBusy(false);
    }
  };
  return (
    <Card title="Add a project">
      <form onSubmit={(e) => void submit(e)} className="grid gap-3 p-4 sm:grid-cols-2">
        <Field id="project-name" label="Name" hint="Such as Tumour atlas.">
          <input id="project-name" autoFocus className={inputClass} value={name} required maxLength={100} onChange={(e) => setName(e.target.value)} />
        </Field>
        <Field id="project-key" label="Key" hint="2 to 10 capital letters or digits, such as ATLAS. It never changes. Left empty, one is suggested.">
          <input
            id="project-key"
            className={inputClass}
            value={key}
            maxLength={10}
            pattern="[A-Z][A-Z0-9]{1,9}"
            onChange={(e) => setKey(e.target.value.toUpperCase())}
          />
        </Field>
        <div className="flex items-center gap-3 sm:col-span-2">
          <Button variant="primary" type="submit" disabled={busy || name.trim() === ""}>
            Add the project
          </Button>
          <Button onClick={onCancel} disabled={busy}>
            Cancel
          </Button>
          {error && <Problem error={error} />}
        </div>
      </form>
    </Card>
  );
}

export function Projects() {
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const adding = useAdding();
  const all = projects.data ?? [];
  const mayAdd = allowed(permissions.data, "add-project");
  return (
    <section className="grid gap-4">
      <PageHeader
        title="Projects"
        facts={projects.data ? [`${all.length} ${all.length === 1 ? "project" : "projects"}`] : []}
        actions={mayAdd && <AddButton adding={adding}>Add a project</AddButton>}
      />
      {mayAdd && adding.open && (
        <AddProject
          onAdded={() => {
            adding.stop();
            projects.reload();
          }}
          onCancel={adding.stop}
        />
      )}
      {projects.error && <Problem error={projects.error} />}
      {!projects.data && !projects.error && <Loading />}
      {projects.data && all.length === 0 && <p className="text-sm text-muted">No projects yet. A project holds the runs of one piece of work.</p>}
      {all.length > 0 && (
        <Card title="Every project" flush>
          <ScrollTable
            label="Projects"
            height="none"
            rows={all}
            rowKey={(p) => p.key}
            rowProps={(p) => ({ "data-project": p.key })}
            empty="No projects."
            columns={[
              {
                key: "name",
                label: "Project",
                narrow: "title",
                width: 2.4,
                cell: (p) => (
                  <Link to={projectAddress(p.key)} className="font-semibold text-ink hover:underline">
                    {p.name}
                  </Link>
                ),
              },
              { key: "key", label: "Key", width: 1, cell: (p) => <Mono>{p.key}</Mono> },
              {
                key: "runs",
                label: "Runs",
                width: 0.8,
                align: "end",
                cell: (p) => (
                  <span data-field="runs" className="tabular-nums">
                    {p.runs} {p.runs === 1 ? "run" : "runs"}
                  </span>
                ),
              },
              { key: "created", label: "Added", width: 1.2, cell: (p) => <span className="text-ink-2">{day(p.created_ms)}</span> },
            ]}
          />
        </Card>
      )}
      {permissions.data && !mayAdd && (
        <p className="text-sm text-muted">
          Add or rename a project with <Mono>elrio projects</Mono> on the command line.
        </p>
      )}
    </section>
  );
}

// Every project, with how many runs and analyses it holds, each leading to its
// own page, and, with `elrio serve --allow-launch`, a button to add one
// (ARCHITECTURE.md §18).
import { useState, type FormEvent } from "react";
import { Link } from "react-router";
import { addProject, allowed, getPermissions, listAnalyses, listProjects, NO_PROJECT, projectAddress, runPlaces } from "../api/client";
import type { RunPlace } from "../api/types";
import { useFetch, useInterval } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ScrollTable } from "../components/ui/ScrollTable";
import { cx } from "../lib/cx";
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

/** A number, or "…" until it is known. */
function Count({ field, n }: { field: string; n: number | undefined }) {
  return (
    <span data-field={field} className="tabular-nums">
      {n ?? "…"}
    </span>
  );
}

export function Projects() {
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const analyses = useFetch("analyses", (signal) => listAnalyses(signal));
  const places = useFetch("run-places", (signal) => runPlaces(signal));
  useInterval(places.poll, 10_000, true);
  /** Where its runs are: in each of its analyses, and in none. */
  const filedIn = (key: string) => (places.data?.places ?? []).filter((r) => (r.project ?? NO_PROJECT) === key);
  const sum = (key: string, of: (r: RunPlace) => number) => (places.data ? filedIn(key).reduce((n, r) => n + of(r), 0) : undefined);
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
      {projects.data && (
        <Card label="Projects" flush>
          <ScrollTable
            label="Projects"
            height="none"
            // Runs and analyses may be in no project: those come last.
            rows={[...all.map((p) => ({ key: p.key, name: p.name })), { key: NO_PROJECT, name: "No project" }]}
            rowKey={(p) => p.key}
            rowProps={(p) => ({ "data-project": p.key })}
            columns={[
              {
                key: "name",
                label: "Project",
                narrow: "title",
                width: 2.4,
                cell: (p) => (
                  <>
                    <Link to={projectAddress(p.key)} className={cx("hover:underline", p.key === NO_PROJECT ? "text-ink-2" : "font-semibold text-ink")}>
                      {p.name}
                    </Link>{" "}
                    {p.key !== NO_PROJECT && <span className="font-mono text-xs text-muted">{p.key}</span>}
                  </>
                ),
              },
              { key: "runs", label: "Runs", width: 0.6, align: "end", cell: (p) => <Count field="runs" n={sum(p.key, (r) => r.runs)} /> },
              { key: "running", label: "Running", width: 0.7, align: "end", cell: (p) => <Count field="running" n={sum(p.key, (r) => r.running)} /> },
              {
                key: "analyses",
                label: "Analyses",
                width: 0.7,
                align: "end",
                cell: (p) => <Count field="analyses" n={analyses.data?.filter((a) => (a.project ?? NO_PROJECT) === p.key).length} />,
              },
              {
                key: "last",
                label: "Last run",
                width: 1.3,
                align: "end",
                cell: (p) => {
                  const last = Math.max(0, ...filedIn(p.key).map((r) => r.last_ms));
                  return (
                    <span data-field="last-run" className={last ? "text-ink-2" : "text-muted"}>
                      {last ? day(last) : places.data ? "Never" : "…"}
                    </span>
                  );
                },
              },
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

// Every analysis, with its project and how many runs it holds, each leading
// to its own page, and, with `elrio serve --allow-launch`, a button to add one
// (ARCHITECTURE.md §18).
import { useState, type FormEvent } from "react";
import { Link, useNavigate } from "react-router";
import { addAnalysis, allowed, analysisAddress, getPermissions, listAnalyses, listProjects, projectAddress, type ProjectView } from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ScrollTable } from "../components/ui/ScrollTable";
import { day } from "../lib/format";

function AddAnalysis({ projects, onCancel }: { projects: ProjectView[]; onCancel: () => void }) {
  const navigate = useNavigate();
  const [name, setName] = useState("");
  const [project, setProject] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    try {
      const added = await addAnalysis(name.trim(), project || undefined);
      void navigate(analysisAddress(added.number));
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
      setBusy(false);
    }
  };
  return (
    <Card title="Add an analysis">
      <form onSubmit={(e) => void submit(e)} className="grid gap-3 p-4 sm:grid-cols-2">
        <Field id="analysis-name" label="Name" hint="What its runs try to answer, such as Batch 3 quantification.">
          <input id="analysis-name" autoFocus className={inputClass} value={name} required maxLength={100} onChange={(e) => setName(e.target.value)} />
        </Field>
        <Field id="analysis-project" label="Project" hint="Its runs will be in this project too.">
          <select id="analysis-project" className={inputClass} value={project} onChange={(e) => setProject(e.target.value)}>
            <option value="">No project</option>
            {projects.map((p) => (
              <option key={p.key} value={p.key}>
                {p.name} ({p.key})
              </option>
            ))}
          </select>
        </Field>
        <div className="flex items-center gap-3 sm:col-span-2">
          <Button variant="primary" type="submit" disabled={busy || name.trim() === ""}>
            Add the analysis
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

export function Analyses() {
  const analyses = useFetch("analyses", (signal) => listAnalyses(signal));
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const adding = useAdding();
  const all = analyses.data ?? [];
  const mayAdd = allowed(permissions.data, "add-analysis");
  const projectName = (key: string) => projects.data?.find((p) => p.key === key)?.name ?? key;
  return (
    <section className="grid gap-4">
      <PageHeader
        title="Analyses"
        facts={analyses.data ? [`${all.length} ${all.length === 1 ? "analysis" : "analyses"}`] : []}
        actions={mayAdd && <AddButton adding={adding}>Add an analysis</AddButton>}
      />
      {mayAdd && adding.open && <AddAnalysis projects={projects.data ?? []} onCancel={adding.stop} />}
      {analyses.error && <Problem error={analyses.error} />}
      {!analyses.data && !analyses.error && <Loading />}
      {analyses.data && all.length === 0 && (
        <p className="text-sm text-muted">No analyses yet. An analysis holds the runs that tried to answer one question.</p>
      )}
      {all.length > 0 && (
        <Card title="Every analysis" flush>
          <ScrollTable
            label="Analyses"
            height="none"
            rows={all}
            rowKey={(a) => String(a.number)}
            rowProps={(a) => ({ "data-analysis": String(a.number) })}
            empty="No analyses."
            columns={[
              { key: "number", label: "Number", width: 0.7, cell: (a) => <Mono>{a.number}</Mono> },
              {
                key: "name",
                label: "Analysis",
                narrow: "title",
                width: 2.4,
                cell: (a) => (
                  <Link to={analysisAddress(a.number)} className="font-semibold text-ink hover:underline">
                    {a.name}
                  </Link>
                ),
              },
              {
                key: "project",
                label: "Project",
                width: 1.4,
                cell: (a) =>
                  a.project ? (
                    <Link to={projectAddress(a.project)} className="text-ink-2 hover:underline">
                      {projectName(a.project)}
                    </Link>
                  ) : (
                    <span className="text-ink-2">–</span>
                  ),
              },
              {
                key: "runs",
                label: "Runs",
                width: 0.8,
                align: "end",
                cell: (a) => (
                  <span data-field="runs" className="tabular-nums">
                    {a.runs} {a.runs === 1 ? "run" : "runs"}
                  </span>
                ),
              },
              { key: "created", label: "Added", width: 1.2, cell: (a) => <span className="text-ink-2">{day(a.created_ms)}</span> },
            ]}
          />
        </Card>
      )}
      {permissions.data && !mayAdd && (
        <p className="text-sm text-muted">
          Add, rename or file an analysis with <Mono>elrio analyses</Mono> on the command line.
        </p>
      )}
    </section>
  );
}

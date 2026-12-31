// One analysis: its name, project and runs, starting a run in it of a
// chosen pipeline, its newest run's first, and, with `elrio serve --allow-launch`, renaming it and changing
// its project (ARCHITECTURE.md §18).
import { useState, type FormEvent } from "react";
import { Link, useParams } from "react-router";
import {
  allowed,
  getPermissions,
  fileAnalysis,
  getAnalysis,
  listProjects,
  NO_PROJECT,
  projectAddress,
  renameAnalysis,
  runName,
  type Action,
  type AnalysisView,
  type ProjectView,
} from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Problem } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { NewRunButton, WhichPipeline } from "../components/NewRun";
import { RunList } from "../components/RunList";
import { useAdding } from "../components/ui/AddButton";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { day } from "../lib/format";

function Changes({
  a,
  projects,
  can,
  onChanged,
}: {
  a: AnalysisView;
  projects: ProjectView[];
  can: (action: Action) => boolean;
  onChanged: () => void;
}) {
  const [open, setOpen] = useState<"name" | "project">();
  const [name, setName] = useState(a.name);
  const [project, setProject] = useState(a.project ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const toggle = (which: "name" | "project") => {
    setError(undefined);
    setName(a.name);
    setProject(a.project ?? "");
    setOpen(open === which ? undefined : which);
  };
  const act = async (e: FormEvent, what: () => Promise<unknown>) => {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    try {
      await what();
      setOpen(undefined);
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="grid gap-3">
      <div className="flex flex-wrap gap-2">
        {can("rename-analysis") && (
          <Button variant="quiet" onClick={() => toggle("name")} aria-expanded={open === "name"}>
            Rename
          </Button>
        )}
        {can("file-analysis") && (
          <Button variant="quiet" onClick={() => toggle("project")} aria-expanded={open === "project"}>
            Change the project
          </Button>
        )}
      </div>
      {open === "name" && (
        <form onSubmit={(e) => void act(e, () => renameAnalysis(a.number, name.trim()))} className="flex flex-wrap items-end gap-3">
          <Field id="analysis-rename" label="Name" hint="Its number stays the same.">
            <input id="analysis-rename" className={inputClass} value={name} required maxLength={100} onChange={(e) => setName(e.target.value)} />
          </Field>
          <Button variant="primary" type="submit" disabled={busy || name.trim() === ""}>
            Save the name
          </Button>
        </form>
      )}
      {open === "project" && (
        <form onSubmit={(e) => void act(e, () => fileAnalysis(a.number, project))} className="flex flex-wrap items-end gap-3">
          <Field id="analysis-project-input" label="Project" hint="Its runs move with it.">
            <select id="analysis-project-input" className={inputClass} value={project} onChange={(e) => setProject(e.target.value)}>
              <option value="">No project</option>
              {projects.map((p) => (
                <option key={p.key} value={p.key}>
                  {p.name} ({p.key})
                </option>
              ))}
            </select>
          </Field>
          <Button variant="primary" type="submit" disabled={busy}>
            Save the project
          </Button>
        </form>
      )}
      {error && <Problem error={error} />}
    </div>
  );
}

export function Analysis() {
  const { number = "" } = useParams();
  const view = useFetch(`analysis:${number}`, (signal) => getAnalysis(number, signal));
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const can = (action: Action) => allowed(permissions.data, action);
  const adding = useAdding();
  if (view.error) return <ErrorPage error={view.error} what="analysis" name={number} on={{ label: "See all analyses", to: "/analyses" }} />;
  const a = view.data;
  if (!a) return <Loading />;
  const projectName = a.project ? (projects.data?.find((p) => p.key === a.project)?.name ?? a.project) : undefined;
  const newest = a.runs[0];
  const accepted = a.runs.filter((r) => r.verdict?.verdict.type === "accepted");
  const facts = [
    a.project ? (
      <span>
        In{" "}
        <Link to={projectAddress(a.project)} data-field="analysis-project" className="text-link">
          {projectName}
        </Link>
      </span>
    ) : (
      "In no project"
    ),
    `Analysis ${a.number}`,
    `${a.runs.length} ${a.runs.length === 1 ? "run" : "runs"}`,
    `Added ${day(a.created_ms)}`,
  ];
  return (
    <section className="grid gap-4">
      <PageHeader crumbs={[
          { label: "Projects", to: "/projects" },
          { label: projectName ?? "No project", to: `${projectAddress(a.project ?? NO_PROJECT)}?tab=analyses` },
          { label: `Analysis ${a.number}` },
        ]} title={a.name} facts={facts} actions={<NewRunButton adding={adding} />} />
      <WhichPipeline adding={adding} into={`analysis=${a.number}`} newest={newest?.pipeline_version?.name ?? newest?.pipeline} />
      {(can("rename-analysis") || can("file-analysis")) && projects.data && (
        <Changes
          key={`${a.number}:${a.name}:${a.project ?? ""}`}
          a={a}
          projects={projects.data}
          can={can}
          onChanged={() => {
            view.reload();
            projects.reload();
          }}
        />
      )}
      {accepted.length > 1 && (
        <Banner
          tone="warn"
          title={`${accepted.length} runs are accepted: ${accepted.map(runName).join(", ")}`}>
          <p data-field="several-accepted" className="px-4 py-2.5">
            Someone who takes the accepted results from here can't tell which to use. If a newer run replaces an older one, mark the older one as superseded on its page.
          </p>
        </Banner>
      )}
      <RunList key={a.number} analysis={a.number} nameOf={(id) => a.runs.find((x) => x.run_id === id)?.number ?? id.slice(0, 12)} />
    </section>
  );
}

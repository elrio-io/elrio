// One analysis: its name, project and runs, with each run's pipeline and
// version, starting a run in it of a chosen pipeline, suggesting its newest
// run's, and, with `elrio serve --allow-launch`, renaming it and changing
// its project (ARCHITECTURE.md §18).
import { useState, type FormEvent } from "react";
import { Link, useParams } from "react-router";
import {
  allowed,
  getPermissions,
  fileAnalysis,
  getAnalysis,
  listPipelines,
  listProjects,
  projectAddress,
  renameAnalysis,
  runAddress,
  runName,
  whyNotStart,
  type Action,
  type AnalysisView,
  type PipelineListing,
  type ProjectView,
} from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { Badge } from "../components/ui/Badge";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ScrollTable } from "../components/ui/ScrollTable";
import { pipelineName, toneOf, verdictWords, day } from "../lib/format";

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

/** The pipelines a run can be started of: those with a default version
 * that is not retired and can be launched. */
function startable(pipelines: PipelineListing[]): { name: string; version: string }[] {
  return pipelines.flatMap((p) => {
    const v = p.versions.find((x) => x.default && !x.retired && !x.error);
    return v ? [{ name: p.name, version: v.version }] : [];
  });
}

/** Starts a run in the analysis: it has no pipeline of its own, so it asks
 * which, suggesting the one its newest run used. */
function StartRun({ a, pipelines }: { a: AnalysisView; pipelines: PipelineListing[] }) {
  const choices = startable(pipelines);
  const newest = a.runs.map((r) => r.pipeline_version?.name ?? r.pipeline).find((n) => n && choices.some((c) => c.name === n));
  const [chosen, setChosen] = useState(newest ?? choices[0]?.name ?? "");
  const pick = choices.find((c) => c.name === chosen);
  if (choices.length === 0) return null;
  return (
    <div className="flex flex-wrap items-end gap-3">
      <Field id="analysis-start-pipeline" label="Pipeline" hint={newest ? "Suggested: the one its newest run used." : "Which pipeline to run."}>
        <select id="analysis-start-pipeline" className={inputClass} value={chosen} onChange={(e) => setChosen(e.target.value)}>
          {choices.map((c) => (
            <option key={c.name} value={c.name}>
              {c.name} {c.version}
            </option>
          ))}
        </select>
      </Field>
      {pick && (
        <Button variant="primary" to={`/pipelines/${encodeURIComponent(pick.name)}/${encodeURIComponent(pick.version)}/start?analysis=${a.number}`}>
          Start a run
        </Button>
      )}
    </div>
  );
}

export function Analysis() {
  const { number = "" } = useParams();
  const view = useFetch(`analysis:${number}`, (signal) => getAnalysis(number, signal));
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const can = (action: Action) => allowed(permissions.data, action);
  const pipelines = useFetch("pipelines", (signal) => listPipelines(signal));
  if (view.error) return <ErrorPage error={view.error} what="analysis" name={number} on={{ label: "See all analyses", to: "/analyses" }} />;
  const a = view.data;
  if (!a) return <Loading />;
  const projectName = a.project ? (projects.data?.find((p) => p.key === a.project)?.name ?? a.project) : undefined;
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
      <PageHeader crumbs={[{ label: "Analyses", to: "/analyses" }, { label: <Mono>{a.number}</Mono> }]} title={a.name} facts={facts} />
      {pipelines.data && permissions.data && whyNotStart(permissions.data) !== "role" && <StartRun key={a.number} a={a} pipelines={pipelines.data} />}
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
      <Card title="Runs" flush>
        <ScrollTable
          label="Runs in this analysis"
          wide
          height="none"
          rows={a.runs}
          rowKey={(r) => r.run_id}
          rowProps={(r) => ({ "data-run": r.run_id })}
          empty="No runs yet. Add one from its page, or with elrio runs file."
          columns={[
            {
              key: "run",
              label: "Run",
              narrow: "title",
              width: 1.6,
              cell: (r) => (
                <Link to={runAddress(r)} className="font-mono font-semibold text-ink hover:underline">
                  {runName(r)}
                </Link>
              ),
            },
            { key: "title", label: "Title", narrow: "whole", width: 2, cell: (r) => <span className="block wrap-anywhere text-ink-2">{r.title ?? "–"}</span> },
            {
              key: "pipeline",
              label: "Pipeline",
              width: 1.6,
              cell: (r) => <span className="block wrap-anywhere text-ink-2">{pipelineName(r.pipeline_version, r.pipeline)}</span>,
            },
            {
              key: "state",
              label: "Status",
              width: 1.1,
              cell: (r) => <Badge tone={toneOf(r.state)}>{r.state.charAt(0).toUpperCase() + r.state.slice(1)}</Badge>,
            },
            {
              key: "verdict",
              label: "Verdict",
              width: 1.6,
              cell: (r) => (
                <span data-field="verdict" className="block wrap-anywhere text-ink-2">
                  {r.verdict
                    ? verdictWords(r.verdict.verdict, (id) => a.runs.find((x) => x.run_id === id)?.number ?? id.slice(0, 12))
                    : "–"}
                </span>
              ),
            },
            { key: "started", label: "Started", width: 1.2, cell: (r) => <span data-field="started" className="block text-ink-2">{day(r.started_ms)}</span> },
          ]}
        />
      </Card>
    </section>
  );
}

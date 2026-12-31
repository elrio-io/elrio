// Analyses, each with its runs, the ones that were accepted and when the last
// started, and the form that adds one (ARCHITECTURE.md §18).
import { useState, type FormEvent } from "react";
import { Link, useNavigate } from "react-router";
import { addAnalysis, analysisAddress, projectAddress, runAddress, runName, runPlaces, type AnalysisSummary, type ProjectView } from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { day } from "../lib/format";
import { Problem } from "./common";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";
import { Field, inputClass } from "./ui/Field";
import { ScrollTable } from "./ui/ScrollTable";

/** `project` is the key of the one it goes in, or "" for none; without it, a
 * person chooses among `projects`. */
export function AddAnalysis({ projects = [], project: into, onCancel }: { projects?: ProjectView[]; project?: string; onCancel: () => void }) {
  const navigate = useNavigate();
  const [name, setName] = useState("");
  const [project, setProject] = useState(into ?? "");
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
        {into === undefined && (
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
        )}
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

/** How many accepted runs a row names: an analysis rarely has two. */
const NAMED = 3;

export function AnalysisTable({ analyses, projects }: { analyses: AnalysisSummary[]; /** Given where they are of several projects. */ projects?: ProjectView[] }) {
  const places = useFetch("run-places", (signal) => runPlaces(signal));
  useInterval(places.poll, 10_000, true);
  if (analyses.length === 0) return <p className="text-muted">No analyses yet. An analysis holds the runs that tried to answer one question.</p>;
  const place = (n: number) => places.data?.places.find((p) => p.analysis === n);
  return (
    <Card label="Analyses" flush>
      <ScrollTable
        label="Analyses"
        height="none"
        rows={analyses}
        rowKey={(a) => String(a.number)}
        rowProps={(a) => ({ "data-analysis": String(a.number) })}
        columns={[
          {
            key: "name",
            label: "Analysis",
            narrow: "title",
            width: 2.4,
            cell: (a) => (
              <>
                <Link to={analysisAddress(a.number)} className="font-semibold text-ink hover:underline">
                  {a.name}
                </Link>{" "}
                <span className="font-mono text-xs text-muted">{a.number}</span>
              </>
            ),
          },
          ...(projects
            ? [
                {
                  key: "project",
                  label: "Project",
                  width: 1.4,
                  cell: (a: AnalysisSummary) =>
                    a.project ? (
                      <Link to={projectAddress(a.project)} className="text-ink-2 hover:underline">
                        {projects.find((p) => p.key === a.project)?.name ?? a.project}
                      </Link>
                    ) : (
                      <span className="text-muted">None</span>
                    ),
                },
              ]
            : []),
          {
            key: "accepted",
            label: "Accepted run",
            width: 1.4,
            cell: (a) => {
              const accepted = place(a.number)?.accepted ?? [];
              return (
                <span data-field="accepted" className="flex flex-wrap gap-x-3">
                  {accepted.length === 0 && <span className="text-muted">{places.data ? "None yet" : "…"}</span>}
                  {accepted.slice(0, NAMED).map((r) => (
                    <Link key={r.run_id} to={runAddress(r)} className="font-mono text-link hover:underline">
                      {runName(r)}
                    </Link>
                  ))}
                  {accepted.length > NAMED && <span className="text-muted">and {accepted.length - NAMED} more</span>}
                </span>
              );
            },
          },
          {
            key: "last",
            label: "Last run",
            width: 1.3,
            cell: (a) => {
              const last = place(a.number)?.last_ms;
              return (
                <span data-field="last-run" className={last ? "text-ink-2" : "text-muted"}>
                  {last ? day(last) : places.data ? "Never" : "…"}
                </span>
              );
            },
          },
          {
            key: "runs",
            label: "Runs",
            width: 0.6,
            align: "end",
            cell: (a) => (
              <span data-field="runs" className="tabular-nums">
                {a.runs}
              </span>
            ),
          },
        ]}
      />
    </Card>
  );
}

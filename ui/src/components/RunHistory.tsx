// What people and agents did to a run, newest first. The rest of the page
// shows only how things stand now: a rejection that was later changed is
// only here.
import { useEffect, useRef, type ReactNode } from "react";
import { Link } from "react-router";
import { analysisAddress, getRunHistory, projectAddress, runAddress, runName, type Account, type AnalysisSummary, type ProjectView, type RunView } from "../api/client";
import type { Deed, RunNumber } from "../api/types";
import { useFetch } from "../api/useFetch";
import { agreedBy, bytes, day, who } from "../lib/format";
import { Loading, Problem } from "./common";
import { Card } from "./ui/Card";

function What({
  d,
  numbers,
  projects,
  analyses,
}: {
  d: Deed;
  numbers: Record<string, RunNumber>;
  projects: ProjectView[];
  analyses: AnalysisSummary[];
}): ReactNode {
  switch (d.type) {
    case "started":
      return "Started the run";
    case "titled":
      return d.title ? `Gave it the title “${d.title}”` : "Took away its title";
    case "stop_asked":
      return "Asked it to stop";
    case "cleaned_up":
      return `Cleaned it up, deleting ${bytes(d.bytes)}${d.after_days ? `: its project cleans up runs after ${d.after_days} ${d.after_days === 1 ? "day" : "days"}` : ""}`;
    case "filed": {
      if (d.hidden) return "Moved it to a project that you can't see";
      const project = d.project && (
        <Link to={projectAddress(d.project)} className="text-link underline">
          {projects.find((p) => p.key === d.project)?.name ?? d.project}
        </Link>
      );
      if (d.analysis)
        return (
          <>
            Moved it to the analysis{" "}
            <Link to={analysisAddress(d.analysis)} className="text-link underline">
              {analyses.find((a) => a.number === d.analysis)?.name ?? d.analysis}
            </Link>
            {project && <> in {project}</>}
          </>
        );
      return project ? <>Moved it to {project}</> : "Took it out of its project";
    }
    case "signed_off": {
      const verdict = d.verdict;
      if (verdict.type === "accepted") return "Accepted it";
      if (verdict.type === "rejected") return `Rejected it${verdict.reason ? `: “${verdict.reason}”` : ""}`;
      if (verdict.type === "cleared") return "Took back the sign-off";
      const by = { run_id: verdict.by_run, number: numbers[verdict.by_run] };
      return (
        <>
          Marked it as superseded by{" "}
          <Link to={runAddress(by)} className="font-mono text-link underline">
            {runName(by)}
          </Link>
        </>
      );
    }
  }
}

export function RunHistory({ v, projects, analyses, accounts }: { v: RunView; projects: ProjectView[]; analyses: AnalysisSummary[]; accounts: Account[] }) {
  const history = useFetch(`run-history:${v.run_id}`, (signal) => getRunHistory(v.run_id, signal));
  // Only these change it, while the page follows the run.
  const stands = JSON.stringify([v.title, v.project, v.analysis, v.verdict, v.stop]);
  const { reload } = history;
  const shown = useRef(stands);
  useEffect(() => {
    if (shown.current === stands) return;
    shown.current = stands;
    reload();
  }, [stands, reload]);
  if (history.error) return <Problem error={history.error} />;
  if (!history.data) return <Loading />;
  const { deeds, numbers = {} } = history.data;
  return (
    <Card label="History" flush>
      <ol data-field="history" className="divide-y divide-line">
        {deeds.map((d) => {
          const agreed = agreedBy(d.approved_by, accounts);
          return (
            <li key={d.seq} data-deed={d.type} className="grid gap-x-4 gap-y-0.5 px-4 py-2.5 sm:grid-cols-5">
              <span className="text-muted">{day(d.ts_ms)}</span>
              <span className="font-semibold wrap-anywhere">{who(d.by, accounts) ?? "Not recorded"}</span>
              <span className="wrap-anywhere sm:col-span-3">
                <What d={d} numbers={numbers} projects={projects} analyses={analyses} />
                {agreed && `, ${agreed}`}
              </span>
            </li>
          );
        })}
      </ol>
    </Card>
  );
}

// The analyses of every project (ARCHITECTURE.md §18). Each project's own are
// on its page; this one is for addresses that lead here.
import { allowed, getPermissions, listAnalyses, listProjects } from "../api/client";
import { useFetch } from "../api/useFetch";
import { AddAnalysis, AnalysisTable } from "../components/AnalysisTable";
import { Loading, Mono, Problem } from "../components/common";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { PageHeader } from "../components/ui/PageHeader";

export function Analyses() {
  const analyses = useFetch("analyses", (signal) => listAnalyses(signal));
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const adding = useAdding();
  const n = analyses.data?.length ?? 0;
  const mayAdd = allowed(permissions.data, "add-analysis");
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[{ label: "Projects", to: "/projects" }, { label: "Analyses" }]}
        title="Analyses"
        facts={analyses.data ? [`${n} ${n === 1 ? "analysis" : "analyses"}, of every project`] : []}
        actions={mayAdd && <AddButton adding={adding}>Add an analysis</AddButton>}
      />
      {mayAdd && adding.open && <AddAnalysis projects={projects.data ?? []} onCancel={adding.stop} />}
      {analyses.error && <Problem error={analyses.error} />}
      {!analyses.data && !analyses.error && <Loading />}
      {analyses.data && <AnalysisTable analyses={analyses.data} projects={projects.data ?? []} />}
      {permissions.data && !mayAdd && (
        <p className="text-sm text-muted">
          Add, rename or file an analysis with <Mono>elrio analyses</Mono> on the command line.
        </p>
      )}
    </section>
  );
}

// The runs page: every run (ARCHITECTURE.md §18). A project's own are on its
// page (Project.tsx).
import { NewRunButton, WhichPipeline } from "../components/NewRun";
import { RunList } from "../components/RunList";
import { useAdding } from "../components/ui/AddButton";
import { PageHeader } from "../components/ui/PageHeader";

export function Runs() {
  const adding = useAdding();
  return (
    <section className="grid gap-4">
      <PageHeader title="Runs" actions={<NewRunButton adding={adding} />} />
      <WhichPipeline adding={adding} />
      <RunList />
    </section>
  );
}

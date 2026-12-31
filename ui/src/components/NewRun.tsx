// "New run", at the top right of a list of runs: it asks which pipeline, and
// opens that pipeline's form.
import { Link } from "react-router";
import { getPermissions, listPipelines, whyNotStart, type PipelineListing } from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Problem } from "./common";
import { AddButton, type Adding } from "./ui/AddButton";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";

/** Nothing for a person whose role can't start runs. */
export function NewRunButton({ adding }: { adding: Adding }) {
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  if (!permissions.data || whyNotStart(permissions.data) === "role") return null;
  return <AddButton adding={adding}>New run</AddButton>;
}

/** The pipelines a run can be started of: those with a default version
 * that is not retired and can be launched. */
function startable(pipelines: PipelineListing[]): { name: string; version: string; description?: string | null }[] {
  return pipelines.flatMap((p) => {
    const v = p.versions.find((x) => x.default && !x.retired && !x.error);
    return v ? [{ name: p.name, version: v.version, description: v.description }] : [];
  });
}

/** Kept outside, so that it is called once and not at every render. */
const takeFocus = (el: HTMLAnchorElement | null) => el?.focus();

export function WhichPipeline({
  adding,
  into,
  newest,
}: {
  adding: Adding;
  /** What the form fills in already, such as `analysis=1`. */
  into?: string;
  /** The pipeline of the newest run here: it comes first. */
  newest?: string | null;
}) {
  const pipelines = useFetch("pipelines", (signal) => listPipelines(signal));
  if (!adding.open) return null;
  const all = startable(pipelines.data ?? []);
  const choices = [...all.filter((p) => p.name === newest), ...all.filter((p) => p.name !== newest)];
  return (
    <Card
      title="Which pipeline?"
      flush
      actions={
        <Button variant="quiet" onClick={adding.stop}>
          Cancel
        </Button>
      }
    >
      {pipelines.error && <Problem error={pipelines.error} />}
      {!pipelines.data && !pipelines.error && <Loading />}
      {pipelines.data && choices.length === 0 && <p className="p-4 text-muted">No pipeline can be started yet. Add one with elrio pipelines add.</p>}
      <ul data-field="which-pipeline">
        {choices.map((p, i) => (
          <li key={p.name} className="border-b border-line last:border-b-0">
            <Link
              ref={i === 0 ? takeFocus : undefined}
              to={`/pipelines/${encodeURIComponent(p.name)}/${encodeURIComponent(p.version)}/start${into ? `?${into}` : ""}`}
              className="grid items-baseline gap-x-4 px-4 py-2.5 hover:bg-subtle sm:grid-cols-5"
            >
              <span className="font-mono font-semibold wrap-anywhere text-ink">{p.name}</span>
              <span className="wrap-anywhere text-ink-2 sm:col-span-3">{p.description}</span>
              <span className="text-xs text-muted sm:text-right">
                {p.version}
                {p.name === newest && ", as the newest run here"}
              </span>
            </Link>
          </li>
        ))}
      </ul>
    </Card>
  );
}

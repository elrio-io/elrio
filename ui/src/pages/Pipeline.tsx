// One version of a pipeline: its graph of steps, the steps in order, and
// the chosen step's container, resources and inputs.
import { useState } from "react";
import { Link, useParams } from "react-router";
import { allowed, buildImages, getPermissions, getPipeline, whyNotStart, type GraphNode, type ImagesBuilding, type PipelineVersionView } from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { PipelineGraph } from "../components/PipelineGraph";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { Split } from "../components/ui/Split";
import { cx } from "../lib/cx";
import { after, inOrder, inputSource, resources } from "../lib/pipeline";
import { source } from "./Pipelines";

function Details({ view, step }: { view: PipelineVersionView; step: GraphNode | undefined }) {
  if (!step) return <p className="text-muted">Choose a step in the graph or the list to see its details.</p>;
  const g = view.graph;
  const into = g.edges.filter((e) => e.to === step.id);
  const gate = into.find((e) => e.kind === "only_if");
  return (
    <div className="grid gap-2">
      <p>{step.for_each ? `Runs once per row of ${step.for_each}.` : "Runs once."}</p>
      {step.kind === "decision" && <p>Records a decision that later steps depend on.</p>}
      {gate?.kind === "only_if" && (
        <p>
          Runs only if {g.nodes.find((n) => n.id === gate.from)?.name} decided {gate.equals}.
        </p>
      )}
      {step.variants_by && (
        <p>
          Variants chosen by <Mono>{step.variants_by}</Mono>.
        </p>
      )}
      <p className="break-words">
        {step.image ? (
          <>
            Runs in the container <Mono>{step.image}</Mono>.
          </>
        ) : (
          "Runs as a host process."
        )}
      </p>
      <p>Asks for {resources(step)}.</p>
      <h3 className="mt-2 font-semibold">Inputs</h3>
      <ul className="grid gap-1">
        {into
          .filter((e) => e.kind !== "only_if")
          .flatMap((e) =>
            e.inputs.length
              ? e.inputs.map((input) => (
                  <li key={`${e.from}:${input}`} data-input={input}>
                    <Mono>{input}</Mono> from {inputSource(g, e)}
                  </li>
                ))
              : [
                  <li key={e.from} className="text-muted">
                    Its rows come from {inputSource(g, e)}.
                  </li>,
                ],
          )}
      </ul>
      <h3 className="mt-2 font-semibold">Outputs</h3>
      <p>
        {(step.outputs ?? []).map((o, i) => (
          <span key={o}>
            {i > 0 && ", "}
            <Mono>{o}</Mono>
          </span>
        ))}
      </p>
    </div>
  );
}

/** Starts builds of the version's images that are not built yet, so that
 * its launches need not wait (ARCHITECTURE.md §6.7). */
function BuildImages({ name, version }: { name: string; version: string }) {
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState<ImagesBuilding>();
  const [error, setError] = useState<Error>();
  const ask = async () => {
    setBusy(true);
    setError(undefined);
    try {
      setDone(await buildImages(name, version));
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };
  const steps = (l: ImagesBuilding["building"]) => l.map((w) => w.steps.join(", ")).join("; ");
  return (
    <Card title="Images">
      <div className="grid gap-2">
        <p className="text-ink-2">Some steps run in images built from their pixi.lock. Building them now means its runs need not wait.</p>
        <div>
          <Button disabled={busy} onClick={() => void ask()}>
            Build images
          </Button>
        </div>
        {done && (
          <p data-field="build-images-result" className="text-ink-2">
            {done.building.length > 0 ? `Building the images of ${steps(done.building)}. ` : "Its images are built. "}
            <Link to="/builds" className="underline-offset-2 hover:underline">
              See the builds
            </Link>
          </p>
        )}
        {error && <Problem error={error} />}
      </div>
    </Card>
  );
}

export function Pipeline() {
  const { name = "", version = "default" } = useParams();
  const view = useFetch(`pipeline:${name}:${version}`, (signal) => getPipeline(name, version, signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const [chosen, setChosen] = useState<string>();
  const v = view.data;
  if (view.error) return <ErrorPage error={view.error} what="pipeline" name={`${name} ${version}`} on={{ label: "See all pipelines", to: "/pipelines" }} />;
  if (!v) return <Loading />;
  const ordered = inOrder(v.graph);
  const step = ordered.find((s) => s.name === chosen);
  const at = `/pipelines/${encodeURIComponent(v.name)}/${encodeURIComponent(v.version)}`;
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[{ label: "Pipelines", to: "/pipelines" }, { label: v.name }]}
        title={`${v.name} ${v.version}`}
        badge={v.retired ? <Badge tone="wait">retired</Badge> : v.default ? <Badge tone="ok">default</Badge> : undefined}
        actions={
          !v.retired && !v.error && permissions.data && whyNotStart(permissions.data) !== "role" ? (
            <Button variant="primary" to={`${at}/start`}>
              Start a run
            </Button>
          ) : undefined
        }
        facts={[
          <span className="wrap-anywhere">
            {v.retired ? "Retired: it cannot be launched. " : ""}From {source(v.source)}
          </span>,
        ]}
      />
      {v.description && (
        <p data-field="description" className="wrap-anywhere">
          {v.description}
        </p>
      )}
      <Card title="Graph of steps" flush>
        <PipelineGraph graph={v.graph} selected={chosen} onSelect={setChosen} />
      </Card>
      {!v.retired &&
        permissions.data?.can_change &&
        (!permissions.data.account || allowed(permissions.data, "start-run")) &&
        v.graph.nodes.some((n) => n.image?.endsWith("pixi.lock")) && <BuildImages name={v.name} version={v.version} />}
      <Split
        main={
          <Card title="Steps in order">
            <ol className="grid gap-1">
              {ordered.map((s) => {
                const runsAfter = after(v.graph, s);
                return (
                  <li key={s.id} data-step-item={s.name}>
                    <button
                      type="button"
                      onClick={() => setChosen(s.name)}
                      aria-pressed={chosen === s.name}
                      className={cx("text-left", chosen === s.name && "font-semibold")}
                    >
                      <span className="font-mono text-link">{s.name}</span>
                      {s.for_each && <span> · once per row of {s.for_each}</span>}
                      {runsAfter && <span className="text-muted"> · after {runsAfter}</span>}
                    </button>
                  </li>
                );
              })}
            </ol>
          </Card>
        }
        side={
          <div data-field="step-details" aria-live="polite">
            <Card title={step ? <span className="font-mono">{step.name}</span> : "Choose a step"}>
              <Details view={v} step={step} />
            </Card>
          </div>
        }
      />
    </section>
  );
}

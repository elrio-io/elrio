// The steps of a pipeline or of a run: the graph, and the chosen step beside
// it. One step is always chosen.
import { useState, type ReactNode } from "react";
import type { GraphNode, PipelineGraph as Graph } from "../api/client";
import { cx } from "../lib/cx";
import { TONE_TEXT } from "../lib/format";
import { after, inOrder, inputSource, resources } from "../lib/pipeline";
import { Mono } from "./common";
import { PipelineGraph, type StepLook } from "./PipelineGraph";
import { Card } from "./ui/Card";
import { Facts } from "./ui/Facts";

function Needs({ graph, step }: { graph: Graph; step: GraphNode }) {
  const into = graph.edges.filter((e) => e.to === step.id && e.kind !== "only_if");
  if (into.length === 0) return "Nothing";
  return (
    <ul className="grid gap-1">
      {into.flatMap((e) =>
        e.inputs.length
          ? e.inputs.map((input) => (
              <li key={`${e.from}:${e.kind}:${input}`} data-input={input}>
                <Mono>{input}</Mono> from {inputSource(graph, e)}
              </li>
            ))
          : [
              <li key={`${e.from}:${e.kind}`} className="text-muted">
                Its rows come from {inputSource(graph, e)}.
              </li>,
            ],
      )}
    </ul>
  );
}

function Command({ step }: { step: GraphNode }) {
  const commands = step.commands ?? [];
  if (commands.length === 0) return "–";
  const several = commands.length > 1;
  return (
    <details>
      <summary className="cursor-pointer text-link">Show</summary>
      <div className="mt-2 grid gap-2">
        {commands.map((c) => (
          <div key={c.variant ?? ""} data-field="command" className="grid gap-1">
            {(several || c.variant) && (
              <p className="text-xs text-muted">
                {c.variant ? (
                  <>
                    Where <Mono>{step.variants_by}</Mono> is <Mono>{c.variant}</Mono>
                  </>
                ) : (
                  "Every other task"
                )}
              </p>
            )}
            <pre className="rounded-md bg-subtle p-3 font-mono text-xs wrap-anywhere whitespace-pre-wrap">{c.command}</pre>
          </div>
        ))}
      </div>
    </details>
  );
}

function Details({ graph, step }: { graph: Graph; step: GraphNode }) {
  const gate = graph.edges.find((e) => e.to === step.id && e.kind === "only_if");
  return (
    <div className="grid gap-4">
      <div className="text-ink-2">
        <h3 className="font-mono text-md font-semibold text-ink">{step.name}</h3>
        <p>{step.for_each ? `Runs once per row of ${step.for_each}.` : "Runs once."}</p>
        {step.kind === "decision" && <p>Records a decision that later steps depend on.</p>}
        {gate?.kind === "only_if" && (
          <p>
            Runs only if {graph.nodes.find((n) => n.id === gate.from)?.name} decided {gate.equals}.
          </p>
        )}
        {!!step.only_if?.length && <p data-field="only-if">Runs only if {step.only_if.join(" and ")}.</p>}
        {step.variants_by && (
          <p>
            Variants chosen by <Mono>{step.variants_by}</Mono>.
          </p>
        )}
      </div>
      <Facts
        facts={[
          { label: "Needs", value: <Needs graph={graph} step={step} /> },
          {
            label: "Makes",
            field: "makes",
            value: (step.outputs ?? []).length ? <Mono>{(step.outputs ?? []).join(", ")}</Mono> : "Nothing",
          },
          { label: "Asks for", value: resources(step) },
          { label: "Image", value: step.image ? <Mono>{step.image}</Mono> : "None: it runs as a host process" },
          { label: "Command", value: <Command key={step.id} step={step} /> },
        ]}
      />
    </div>
  );
}

/** The steps as a list, for the keyboard, for screen readers and for a
 * phone, where a wide graph is hard to read. It is all there is where no
 * graph is known. */
function List({
  steps,
  chosen,
  onChoose,
  alone,
}: {
  steps: { name: string; about: ReactNode }[];
  chosen: string;
  onChoose: (step: string) => void;
  alone: boolean;
}) {
  return (
    <ol aria-label="Steps in order" className={cx("grid gap-1 p-4", !alone && "md:sr-only md:focus-within:not-sr-only md:focus-within:p-4")}>
      {steps.map((s) => (
        <li key={s.name} data-step-item={s.name}>
          <button type="button" onClick={() => onChoose(s.name)} aria-pressed={chosen === s.name} className={cx("text-left", chosen === s.name && "font-semibold")}>
            <span className="font-mono text-link">{s.name}</span>
            {s.about}
          </button>
        </li>
      ))}
    </ol>
  );
}

/** A graph of steps with a list that chooses the same, and the details of
 * the chosen one beside it. */
export function StepsBox({
  graph,
  order,
  looks,
  chosen,
  onChoose,
  children,
}: {
  graph: Graph | undefined;
  /** The steps to list where there is no graph. */
  order: string[];
  /** How each step went, on a run's page. */
  looks?: Record<string, StepLook>;
  chosen: string;
  onChoose: (step: string) => void;
  children: ReactNode;
}) {
  const known = !!graph && graph.nodes.length > 0;
  const nodes = known ? inOrder(graph) : [];
  const about = (name: string) => {
    const s = nodes.find((n) => n.name === name);
    const runsAfter = s && graph ? after(graph, s) : "";
    return (
      <>
        {looks?.[name] && <span className={TONE_TEXT[looks[name].tone]}> · {looks[name].words}</span>}
        {s?.for_each && <span> · once per row of {s.for_each}</span>}
        {!!s?.only_if?.length && <span> · only if {s.only_if.join(" and ")}</span>}
        {runsAfter && <span className="text-muted"> · after {runsAfter}</span>}
      </>
    );
  };
  const names = known ? nodes.map((n) => n.name) : order;
  return (
    <Card title="Steps" flush>
      <div className="grid lg:grid-cols-5">
        <div className="min-w-0 border-b border-line lg:col-span-3 lg:border-r lg:border-b-0">
          <List steps={names.map((name) => ({ name, about: about(name) }))} chosen={chosen} onChoose={onChoose} alone={!known} />
          {known && <PipelineGraph graph={graph} looks={looks} selected={chosen} onSelect={onChoose} />}
        </div>
        <div
          data-field="step-details"
          data-chosen={chosen}
          role="group"
          tabIndex={0}
          aria-label="The chosen step"
          className="min-w-0 p-4 lg:col-span-2 lg:max-h-box-tall lg:overflow-y-auto"
        >
          {children}
        </div>
      </div>
    </Card>
  );
}

/** A pipeline's steps, apart from any run. */
export function StepsCard({ graph }: { graph: Graph }) {
  const [asked, setAsked] = useState<string>();
  const ordered = inOrder(graph);
  const step = ordered.find((s) => s.name === asked) ?? ordered[0];
  if (!step) return null;
  return (
    <StepsBox graph={graph} order={[]} chosen={step.name} onChoose={setAsked}>
      <div aria-live="polite">
        <Details graph={graph} step={step} />
      </div>
    </StepsBox>
  );
}

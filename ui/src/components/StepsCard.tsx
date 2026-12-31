// A pipeline's steps: its graph, and beside it what the chosen step reads,
// makes and runs. One step is always chosen.
import { useState } from "react";
import type { GraphNode, PipelineGraph as Graph } from "../api/client";
import { cx } from "../lib/cx";
import { after, inOrder, inputSource, resources } from "../lib/pipeline";
import { Mono } from "./common";
import { PipelineGraph } from "./PipelineGraph";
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
 * phone, where a wide graph is hard to read. */
function List({ graph, chosen, onChoose }: { graph: Graph; chosen: string; onChoose: (step: string) => void }) {
  return (
    <ol aria-label="Steps in order" className="grid gap-1 p-4 md:sr-only md:focus-within:not-sr-only md:focus-within:p-4">
      {inOrder(graph).map((s) => {
        const runsAfter = after(graph, s);
        return (
          <li key={s.id} data-step-item={s.name}>
            <button type="button" onClick={() => onChoose(s.name)} aria-pressed={chosen === s.name} className={cx("text-left", chosen === s.name && "font-semibold")}>
              <span className="font-mono text-link">{s.name}</span>
              {s.for_each && <span> · once per row of {s.for_each}</span>}
              {runsAfter && <span className="text-muted"> · after {runsAfter}</span>}
            </button>
          </li>
        );
      })}
    </ol>
  );
}

export function StepsCard({ graph }: { graph: Graph }) {
  const [asked, setAsked] = useState<string>();
  const ordered = inOrder(graph);
  const step = ordered.find((s) => s.name === asked) ?? ordered[0];
  if (!step) return null;
  return (
    <Card title="Steps" flush>
      <div className="grid lg:grid-cols-5">
        <div className="min-w-0 border-b border-line lg:col-span-3 lg:border-r lg:border-b-0">
          <List graph={graph} chosen={step.name} onChoose={setAsked} />
          <PipelineGraph graph={graph} selected={step.name} onSelect={setAsked} />
        </div>
        <div
          data-field="step-details"
          role="group"
          tabIndex={0}
          aria-label="The chosen step"
          aria-live="polite"
          className="min-w-0 p-4 lg:col-span-2 lg:max-h-box-tall lg:overflow-y-auto"
        >
          <Details graph={graph} step={step} />
        </div>
      </div>
    </Card>
  );
}

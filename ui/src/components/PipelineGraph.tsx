// A pipeline's graph of steps, drawn as our own SVG (design D6): inputs and
// tables on top, a step run once per row of a table as a stack, and each
// arrow marked with how the step reads what it comes from. It is one picture:
// the list of steps beside it (StepsCard) is what the keyboard and screen
// readers use.
import type { GraphEdge, GraphNode, PipelineGraph as Graph } from "../api/client";
import { curve, layout, NODE_HEIGHT } from "../lib/layout";
import type { Tone } from "../lib/format";
import { linkWords, nodeNote } from "../lib/pipeline";

/** How a step went in a run. */
export interface StepLook {
  tone: Tone;
  /** Such as "93 of 96 done". */
  words: string;
}

const MARK: Record<Tone, string> = { ok: "✓ ", run: "● ", bad: "✕ ", warn: "! ", wait: "" };
const LOOK: Record<Tone, { fill: string; line: string; ink: string }> = {
  ok: { fill: "var(--color-ok-soft)", line: "var(--color-ok)", ink: "var(--color-ok-ink)" },
  run: { fill: "var(--color-run-soft)", line: "var(--color-run)", ink: "var(--color-run-ink)" },
  bad: { fill: "var(--color-bad-soft)", line: "var(--color-bad)", ink: "var(--color-bad-ink)" },
  warn: { fill: "var(--color-warn-soft)", line: "var(--color-warn)", ink: "var(--color-warn-ink)" },
  wait: { fill: "var(--color-surface)", line: "var(--color-muted)", ink: "var(--color-muted)" },
};

const CHAR = 7.4;
const STACK = 5;

/** The second line of a box: how the step went, or else how it runs. */
const noteOf = (n: GraphNode, look?: StepLook) => (look ? MARK[look.tone] + look.words : nodeNote(n));

function boxWidth(n: GraphNode, look?: StepLook): number {
  const longest = Math.max(n.name.length * CHAR * 1.1, noteOf(n, look).length * CHAR * 0.85);
  return Math.round(Math.max(88, longest + 28));
}

function Node({
  node,
  look,
  x,
  y,
  width,
  selected,
  onSelect,
}: {
  node: GraphNode;
  look?: StepLook;
  x: number;
  y: number;
  width: number;
  selected: boolean;
  onSelect?: () => void;
}) {
  const step = node.kind === "step" || node.kind === "decision";
  const stack = step && node.for_each != null;
  const left = x - width / 2;
  const note = noteOf(node, look);
  const paint = look && LOOK[look.tone];
  return (
    <g
      data-node={node.id}
      data-stack={String(stack)}
      data-tone={look?.tone}
      onClick={onSelect}
      className={step ? "cursor-pointer" : undefined}
    >
      {stack &&
        [2, 1].map((k) => (
          <rect
            key={k}
            x={left + k * STACK}
            y={y + k * STACK}
            width={width}
            height={NODE_HEIGHT}
            rx={6}
            fill="var(--color-subtle)"
            stroke="var(--color-muted)"
          />
        ))}
      <rect
        x={left}
        y={y}
        width={width}
        height={NODE_HEIGHT}
        rx={step ? 6 : NODE_HEIGHT / 2}
        fill={paint?.fill ?? (step ? "var(--color-surface)" : "var(--color-subtle)")}
        stroke={selected ? "var(--color-link)" : (paint?.line ?? "var(--color-muted)")}
        strokeWidth={selected ? 2.5 : 1}
        strokeDasharray={node.kind === "decision" ? "5 3" : undefined}
      />
      <text x={x} y={y + (note ? 20 : 29)} textAnchor="middle" fill="var(--color-ink)" fontSize={14} fontWeight={step ? 600 : 400}>
        {node.name}
      </text>
      {note && (
        <text x={x} y={y + 37} textAnchor="middle" fill={paint?.ink ?? "var(--color-muted)"} fontSize={11.5}>
          {note}
        </text>
      )}
    </g>
  );
}

function Edge({ edge, points }: { edge: GraphEdge; points: [number, number][] }) {
  const words = linkWords(edge);
  // The label sits halfway along the arrow's last stretch, so the labels of
  // arrows meeting one step do not overlap.
  const [ax, ay] = points[points.length - 2]!;
  const [bx, by] = points[points.length - 1]!;
  const [x, y] = [(ax + bx) / 2, (ay + by) / 2 + 12];
  const labelWidth = words.length * 6.6 + 10;
  return (
    <g data-edge={`${edge.from}->${edge.to}`} data-kind={edge.kind}>
      <path
        d={curve(points)}
        fill="none"
        stroke={edge.kind === "only_if" ? "var(--color-warn)" : "var(--color-muted)"}
        strokeWidth={edge.kind === "all_rows" ? 2.5 : 1.5}
        strokeDasharray={edge.kind === "only_if" ? "6 4" : undefined}
        markerEnd="url(#arrow)"
      />
      {words && (
        <g>
          <rect x={x - labelWidth / 2} y={y - 30} width={labelWidth} height={17} rx={3} fill="var(--color-surface)" />
          <text x={x} y={y - 18} textAnchor="middle" fontSize={11.5} fill="var(--color-ink)">
            {words}
          </text>
        </g>
      )}
    </g>
  );
}

export function PipelineGraph({
  graph,
  looks = {},
  selected,
  onSelect,
}: {
  graph: Graph;
  /** On a run's page, how each step went, by its name. */
  looks?: Record<string, StepLook>;
  selected?: string;
  onSelect: (step: string) => void;
}) {
  // An input can have the name of a step.
  const lookOf = (n: GraphNode) => (n.id.startsWith("steps.") ? looks[n.name] : undefined);
  const laid = layout(
    graph.nodes.map((n) => ({ id: n.id, width: boxWidth(n, lookOf(n)) })),
    graph.edges,
  );
  return (
    <div
      data-field="graph"
      role="group"
      tabIndex={0}
      aria-label="Graph of steps, scrolls"
      className="h-full overflow-auto bg-subtle max-md:hidden lg:max-h-box-tall"
    >
      <svg
        role="img"
        aria-label="Graph of steps"
        width={laid.width}
        height={laid.height}
        viewBox={`0 0 ${laid.width} ${laid.height}`}
        className="mx-auto block"
      >
        <defs>
          <marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto">
            <path d="M0,0 L10,5 L0,10 z" fill="var(--color-muted)" />
          </marker>
        </defs>
        {graph.edges.map((e) => {
          const points = laid.edges.find((l) => l.from === e.from && l.to === e.to)?.points;
          return points && <Edge key={`${e.from}->${e.to}:${e.kind}`} edge={e} points={points} />;
        })}
        {graph.nodes.map((n) => {
          const p = laid.nodes.get(n.id)!;
          return (
            <Node
              key={n.id}
              node={n}
              look={lookOf(n)}
              x={p.x}
              y={p.y}
              width={p.width}
              selected={selected === n.name && n.id.startsWith("steps.")}
              onSelect={n.id.startsWith("steps.") ? () => onSelect(n.name) : undefined}
            />
          );
        })}
      </svg>
    </div>
  );
}

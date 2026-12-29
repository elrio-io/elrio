// A pipeline's graph of steps, drawn as our own SVG (design D6): inputs and
// tables on top, a step run once per row of a table as a stack, and each
// arrow marked with how the step reads what it comes from.
import type { KeyboardEvent } from "react";
import type { GraphEdge, GraphNode, PipelineGraph as Graph } from "../api/client";
import { curve, layout, NODE_HEIGHT } from "../lib/layout";
import { linkWords, nodeNote } from "../lib/pipeline";

const CHAR = 7.4;
const STACK = 5;

function boxWidth(n: GraphNode): number {
  const longest = Math.max(n.name.length * CHAR * 1.1, nodeNote(n).length * CHAR * 0.85);
  return Math.round(Math.max(88, longest + 28));
}

function Node({
  node,
  x,
  y,
  width,
  selected,
  onSelect,
}: {
  node: GraphNode;
  x: number;
  y: number;
  width: number;
  selected: boolean;
  onSelect?: () => void;
}) {
  const step = node.kind === "step" || node.kind === "decision";
  const stack = step && node.for_each != null;
  const left = x - width / 2;
  const note = nodeNote(node);
  const keys = (e: KeyboardEvent) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      onSelect?.();
    }
  };
  return (
    <g
      data-node={node.id}
      data-stack={String(stack)}
      {...(step
        ? {
            role: "button",
            tabIndex: 0,
            "aria-pressed": selected,
            "aria-label": `${node.name}${note ? `, ${note}` : ""}`,
            onClick: onSelect,
            onKeyDown: keys,
            className: "cursor-pointer outline-none focus-visible:[&>rect:last-of-type]:stroke-link",
          }
        : { role: "img", "aria-label": `${node.kind === "input" ? "input" : "table"} ${node.name}` })}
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
        fill={step ? "var(--color-surface)" : "var(--color-subtle)"}
        stroke={selected ? "var(--color-link)" : "var(--color-muted)"}
        strokeWidth={selected ? 2.5 : 1}
        strokeDasharray={node.kind === "decision" ? "5 3" : undefined}
      />
      <text x={x} y={y + (note ? 20 : 29)} textAnchor="middle" fill="var(--color-ink)" fontSize={14} fontWeight={step ? 600 : 400}>
        {node.name}
      </text>
      {note && (
        <text x={x} y={y + 37} textAnchor="middle" fill="var(--color-muted)" fontSize={11.5}>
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
  selected,
  onSelect,
}: {
  graph: Graph;
  selected?: string;
  onSelect: (step: string) => void;
}) {
  const laid = layout(
    graph.nodes.map((n) => ({ id: n.id, width: boxWidth(n) })),
    graph.edges,
  );
  return (
    <div className="overflow-x-auto bg-subtle" data-field="graph">
      <svg
        role="group"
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

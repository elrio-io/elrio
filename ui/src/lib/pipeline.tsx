// Plain words for a pipeline's graph of steps.
import type { GraphEdge, GraphNode, PipelineGraph } from "../api/client";
import type { LaunchSetting, ParamValue, PipelineSource, SheetColumn } from "../api/types";
import { megabytes } from "./format";

/** A version's page. */
export const pipelineAddress = (name: string, version: string) => `/pipelines/${encodeURIComponent(name)}/${encodeURIComponent(version)}`;

/** Where a version's files came from: a folder, or a place in git. */
export function Source({ source: s }: { source: PipelineSource }) {
  if (s.type === "local") return <span className="wrap-anywhere">The folder {s.path}</span>;
  return (
    <span className="grid wrap-anywhere">
      {s.repository}
      <span className="text-muted">{[s.folder, s.asked_for, `commit ${s.commit.slice(0, 12)}`].filter(Boolean).join(", ")}</span>
    </span>
  );
}

/** What a samplesheet's column holds. */
export function holds(c: SheetColumn, local: boolean): string {
  if (c.kind === "key") return "a name for the row. Several rows may share one, such as two lanes of one sample";
  if (c.kind === "file" && local) return "a file: its path, whole or from the samplesheet's folder, or its s3:// address";
  if (c.kind === "file") return "a file: its s3:// address, or its path from the samplesheet's folder";
  const choices = (c.choices ?? []).map((v) => v || "nothing");
  if (choices.length === 0) return "a value that the pipeline uses";
  return choices.length === 1 ? choices[0]! : `${choices.slice(0, -1).join(", ")} or ${choices[choices.length - 1]}`;
}

/** A setting's value, such as `yes`, `3` or `broad`. */
export const settingWords = (v: ParamValue): string => (v === true ? "yes" : v === false ? "no" : v === "" ? "nothing" : Array.isArray(v) ? v.join(", ") : String(v));

/** What a setting can be, such as "A whole number from 1 to 9". */
export function takes(s: LaunchSetting): string {
  if (s.type === "yes_no") return "Yes or no";
  if (s.type === "text") return "Text";
  if (s.type === "options") return "Options for a program, such as --name 3";
  if (s.type === "choice") {
    const all = s.choices ?? [];
    return all.length > 1 ? `${all.slice(0, -1).join(", ")} or ${all[all.length - 1]}` : all.join("");
  }
  const [min, max] = [s.min ?? undefined, s.max ?? undefined];
  if (min !== undefined && max !== undefined) return `A whole number from ${min} to ${max}`;
  if (min !== undefined) return `A whole number, ${min} or more`;
  return max !== undefined ? `A whole number, ${max} or less` : "A whole number";
}

/** What an arrow's label says; nothing for a plain one. */
export function linkWords(e: GraphEdge): string {
  switch (e.kind) {
    case "each_row":
      return "each row";
    case "all_rows":
      return "all rows";
    case "one_row":
      return `row ${e.key}`;
    case "only_if":
      return `only if ${e.equals}`;
    case "one":
      return e.from.startsWith("tables.") ? "whole table" : "";
    case "rows":
      return e.from.startsWith("steps.") ? "rows" : "";
  }
}

/** The second line of a node's box. */
export function nodeNote(n: GraphNode): string {
  if (n.kind === "input") return n.optional ? "optional input" : "input";
  if (n.kind === "table") return "table";
  const parts: string[] = [];
  if (n.kind === "decision") parts.push("decision");
  if (n.for_each) parts.push("per row");
  if (n.only_if?.length) parts.push(`if ${n.only_if.join(" and ")}`);
  return parts.join(", ");
}

export function steps(graph: PipelineGraph): GraphNode[] {
  return graph.nodes.filter((n) => n.id.startsWith("steps."));
}

/** A node's name from its id, such as `merge` from `steps.merge`. */
function nameOf(graph: PipelineGraph, id: string): string {
  return graph.nodes.find((n) => n.id === id)?.name ?? id;
}

/** The steps in an order they can run in: each after everything it reads. */
export function inOrder(graph: PipelineGraph): GraphNode[] {
  const all = steps(graph);
  const done = new Set(graph.nodes.filter((n) => !n.id.startsWith("steps.")).map((n) => n.id));
  const out: GraphNode[] = [];
  while (out.length < all.length) {
    const ready = all.filter(
      (s) => !done.has(s.id) && graph.edges.every((e) => e.to !== s.id || done.has(e.from)),
    );
    // A cycle: list what is left as it is, rather than hang.
    const next = ready.length ? ready : all.filter((s) => !done.has(s.id));
    for (const s of next) {
      done.add(s.id);
      out.push(s);
    }
  }
  return out;
}

/** The steps a step runs after, such as `merge (each row), prefix`. */
export function after(graph: PipelineGraph, step: GraphNode): string {
  const words = graph.edges
    .filter((e) => e.to === step.id && e.from.startsWith("steps."))
    .map((e) => {
      const how = linkWords(e);
      return [nameOf(graph, e.from), how ? `${nameOf(graph, e.from)} (${how})` : nameOf(graph, e.from)] as const;
    })
    .sort((a, b) => a[0].localeCompare(b[0]))
    .map(([, w]) => w);
  return [...new Set(words)].join(", ");
}

/** Where an input of a step comes from, such as `merge, each row`. */
export function inputSource(graph: PipelineGraph, e: GraphEdge): string {
  const name = nameOf(graph, e.from);
  if (e.from.startsWith("inputs.")) return `the input ${name}`;
  if (e.from.startsWith("tables.")) return e.kind === "one" ? `the whole table ${name}` : `the table ${name}, this task's row`;
  if (e.kind === "rows") return `a table that ${name} makes, this task's row`;
  const how = linkWords(e);
  return how ? `${name}, ${how}` : name;
}

export function resources(n: GraphNode): string {
  const cpus = n.resources?.cpus ?? 1;
  const mb = n.resources?.memory_mb ?? 1024;
  return `${cpus} ${cpus === 1 ? "CPU" : "CPUs"}, ${megabytes(mb)}`;
}

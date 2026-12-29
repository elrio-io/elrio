// What a run made: its end results first, the files that no step of it went
// on to read, and every file when asked.
import { useState } from "react";
import { Link } from "react-router";
import { downloadUrl, fileAddress, runAddress, runKey, stepPath, type RunView, type StepView } from "../api/client";
import { bytes } from "../lib/format";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";
import { Chips } from "./ui/Chips";
import { ScrollTable } from "./ui/ScrollTable";

type Output = StepView["outputs"][number];

export function Results({ v, tasks }: { v: RunView; /** In the order they run in. */ tasks: StepView[] }) {
  const every = tasks.flatMap((task) => task.outputs.map((o) => ({ task, o })));
  const end = every.filter(({ o }) => !o.read_by_a_step);
  const [filter, setFilter] = useState<"end" | "every">("end");
  if (every.length === 0) return null;
  // The last step's come first: what a pipeline is run for is made last.
  const shown = filter === "every" || end.length === 0 ? every : [...end].reverse();
  const run = runKey(v);
  const nameOf = (o: Output) => o.file_name || o.name;
  return (
    <div data-field="results" className="min-w-0">
      <Card
        title="Results"
        flush
        actions={
          end.length > 0 &&
          end.length < every.length && (
            <Chips
              label="Show files"
              options={[
                { value: "end", label: `End results ${end.length}` },
                { value: "every", label: `Every file ${every.length}` },
              ]}
              value={filter}
              onChange={setFilter}
            />
          )
        }
      >
        <ScrollTable
          label="Results"
          wide
          rows={shown}
          rowKey={({ task, o }) => `${task.name}:${o.name}`}
          rowProps={({ task, o }) => ({ "data-result": `${task.name}:${o.name}` })}
          columns={[
            {
              key: "file",
              label: "File",
              narrow: "title",
              width: 2.4,
              cell: ({ task, o }) => (
                <Link to={fileAddress(o.digest, { run, step: task.name })} className="font-mono text-link wrap-anywhere">
                  {nameOf(o)}
                  {o.kind === "dir" ? "/" : ""}
                </Link>
              ),
            },
            {
              key: "step",
              label: "Made by",
              narrow: "whole",
              width: 2,
              cell: ({ task }) => (
                <Link to={`${runAddress(v)}/steps/${stepPath(task.name)}`} className="block truncate font-mono text-ink-2 hover:underline">
                  {task.name}
                </Link>
              ),
            },
            { key: "size", label: "Size", width: 0.8, align: "end", cell: ({ o }) => <span className="text-ink-2 tabular-nums">{o.kind === "dir" ? "folder" : bytes(o.size)}</span> },
            {
              key: "save",
              label: "",
              width: 1,
              align: "end",
              cell: ({ o }) =>
                o.kind === "file" && (
                  <Button variant="quiet" href={downloadUrl(o.digest, nameOf(o))} download aria-label={`Download ${nameOf(o)}`}>
                    Download
                  </Button>
                ),
            },
          ]}
        />
      </Card>
    </div>
  );
}

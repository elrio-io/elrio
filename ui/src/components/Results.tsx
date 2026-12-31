// What a run made: its end results, which are the files that no step of it
// went on to read, and on their own tab the files between its steps too.
import { useState } from "react";
import { Link } from "react-router";
import { downloadUrl, fileAddress, runAddress, runKey, stepPath, type RunView, type StepView } from "../api/client";
import { bytes } from "../lib/format";
import { inputClass } from "./ui/Field";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";
import { ScrollTable } from "./ui/ScrollTable";

type Output = StepView["outputs"][number];
interface Made {
  task: StepView;
  o: Output;
}

const nameOf = (o: Output) => o.file_name || o.name;
const made = (tasks: StepView[]): Made[] => tasks.flatMap((task) => task.outputs.map((o) => ({ task, o })));

/** Before a run's end, a file that no step has read yet may still be read. */
export function endResults(v: RunView, tasks: StepView[]): Made[] {
  if (v.state !== "succeeded") return [];
  // The last step's come first: what a pipeline is run for is made last.
  return made(tasks)
    .filter(({ o }) => !o.read_by_a_step)
    .reverse();
}

function Files({ v, files, label, empty }: { v: RunView; files: Made[]; label: string; empty?: string }) {
  const run = runKey(v);
  return (
    <ScrollTable
      label={label}
      wide
      rows={files}
      rowKey={({ task, o }) => `${task.name}:${o.name}`}
      rowProps={({ task, o }) => ({ "data-result": `${task.name}:${o.name}` })}
      empty={empty}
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
  );
}

/** The run's end results; nothing where it has none. */
export function Results({ v, tasks }: { v: RunView; /** In the order they run in. */ tasks: StepView[] }) {
  const end = endResults(v, tasks);
  if (end.length === 0) return null;
  return (
    <div data-field="results" className="min-w-0">
      <Card title="End results" flush>
        <Files v={v} files={end} label="End results" />
      </Card>
    </div>
  );
}

/** Every file that the run's steps made, but for its end results. */
export function FilesBetween({ v, tasks }: { v: RunView; tasks: StepView[] }) {
  const [search, setSearch] = useState("");
  const end = new Set(endResults(v, tasks).map(({ o }) => o));
  const all = made(tasks).filter(({ o }) => !end.has(o));
  const wanted = search.trim().toLowerCase();
  const shown = all.filter(({ task, o }) => `${nameOf(o)} ${task.name}`.toLowerCase().includes(wanted));
  const over = v.state !== "running";
  return (
    <>
      {v.state !== "succeeded" && (
        <p className="text-ink-2">
          {over ? "This run has no end results, because it did not succeed." : "The end results come once the run has succeeded."}
          {all.length > 0 && ` The files that finished steps made are below.`}
        </p>
      )}
      {all.length > 0 && (
        <div data-field="files-between" className="min-w-0">
          <Card
            title={v.state === "succeeded" ? "Files between steps" : "Files so far"}
            flush
            actions={
              <>
                <span className="text-muted">{wanted ? `${shown.length} of ${all.length}` : `${all.length} ${all.length === 1 ? "file" : "files"}`}</span>
                <span className="w-60 max-w-full">
                  <input
                    type="search"
                    aria-label="Search files"
                    placeholder="Search name or step"
                    className={inputClass}
                    value={search}
                    onChange={(e) => setSearch(e.target.value)}
                  />
                </span>
              </>
            }
          >
            <Files v={v} files={shown} label="Files between steps" empty="No file matches." />
          </Card>
        </div>
      )}
      {v.state === "succeeded" && made(tasks).length === 0 && <p className="text-muted">This run's steps made no files.</p>}
    </>
  );
}

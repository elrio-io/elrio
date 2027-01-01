// What a run made: its end results, which are the files that no step of it
// went on to read and those its pipeline marks as results, and on their own tab the files between its steps too. The
// page has all of a run's files, so it orders and filters them itself.
import { useState } from "react";
import { Link } from "react-router";
import { downloadUrl, fileAddress, runAddress, runKey, stepPath, type RunView, type StepView } from "../api/client";
import { orderOf, orderWord, PAGE_SIZES, pageOf, sizeOf, useAddress } from "../lib/address";
import { cx } from "../lib/cx";
import { bytes } from "../lib/format";
import { isGoing } from "../lib/run";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";
import { DataTable, type Order } from "./ui/DataTable";
import { FilterMenu } from "./ui/FilterMenu";
import { SearchBox } from "./ui/SearchBox";

type Output = StepView["outputs"][number];
interface Made {
  task: StepView;
  o: Output;
  /** Its place among the files, in the order the steps run in. */
  at: number;
}

const FEWEST = PAGE_SIZES[0] ?? 25;
const nameOf = (o: Output) => o.file_name || o.name;
const made = (tasks: StepView[]): Made[] => tasks.flatMap((task) => task.outputs.map((o) => ({ task, o }))).map((m, at) => ({ ...m, at }));

/** Before a run's end, a file that no step has read yet may still be read. */
function endResults(v: RunView, tasks: StepView[]): Made[] {
  return v.state === "succeeded" ? made(tasks).filter(({ o }) => o.result) : [];
}

/** `sample_10` comes after `sample_9`. */
const byName = new Intl.Collator("en", { numeric: true, sensitivity: "base" }).compare;

function ordered(files: Made[], { by, down }: Order): Made[] {
  const way = down ? -1 : 1;
  return [...files].sort((a, b) => {
    if (by === "size") {
      // A folder shows no size, so it comes last either way.
      const folder = Number(a.o.kind === "dir") - Number(b.o.kind === "dir");
      return folder || way * (a.o.size - b.o.size) || a.at - b.at;
    }
    if (by === "file") return way * byName(nameOf(a.o), nameOf(b.o)) || a.at - b.at;
    return way * (a.at - b.at);
  });
}

const ORDERS = [
  { label: "Last step first", order: { by: "step", down: true } },
  { label: "First step first", order: { by: "step", down: false } },
  { label: "By name", order: { by: "file", down: false } },
  { label: "Largest first", order: { by: "size", down: true } },
];

function Files({
  v,
  files,
  title,
  name,
  usual,
  searchable,
}: {
  v: RunView;
  /** In the order the steps run in. */
  files: Made[];
  title: string;
  /** What its choices are called in the address: a page can have two lists. */
  name: string;
  usual: Order;
  /** Whether it can be searched however short it is. */
  searchable: boolean;
}) {
  const [at, change] = useAddress();
  /** Goes up with "Clear all", which also drops what is typed and not asked for yet. */
  const [cleared, setCleared] = useState(0);
  const key = (k: string) => `${name}-${k}`;
  const search = at.get(key("search")) ?? "";
  const steps = at.getAll(key("step")).filter(Boolean);
  const order = orderOf(at.get(key("order")), ["file", "step", "size"], usual);
  const size = sizeOf(at.get(key("rows")), FEWEST);

  const wanted = search.trim().toLowerCase();
  const found = files.filter(({ task, o }) => `${nameOf(o)} ${task.name}`.toLowerCase().includes(wanted));
  const shown = ordered(steps.length ? found.filter(({ task }) => steps.includes(task.group)) : found, order);
  // A search or an address can name a page that isn't there.
  const page = Math.min(pageOf(at.get(key("page"))), Math.max(1, Math.ceil(shown.length / size)));
  const groups = [...new Set(files.map(({ task }) => task.group))];
  const filtered = !!search || steps.length > 0;
  const set = (some: Record<string, string | string[]>) => change({ [key("page")]: "", ...Object.fromEntries(Object.entries(some).map(([k, x]) => [key(k), x])) });
  const count = `${files.length.toLocaleString("en-US")} ${files.length === 1 ? "file" : "files"}`;
  const tools = searchable || files.length > FEWEST || filtered;
  const run = runKey(v);
  const table = (
    <DataTable
      label={title}
      rows={shown.slice((page - 1) * size, page * size)}
      rowKey={({ task, o }) => `${task.name}:${o.name}`}
      rowName={({ o }) => nameOf(o)}
      rowProps={({ task, o }) => ({ "data-result": `${task.name}:${o.name}` })}
      empty="No file matches."
      order={order}
      onOrder={(o) => set({ order: orderWord(o) === orderWord(usual) ? "" : orderWord(o) })}
      orders={ORDERS}
      pages={
        shown.length > FEWEST
          ? {
              page,
              size,
              total: shown.length,
              onPage: (n) => set({ page: n > 1 ? String(n) : "" }),
              onSize: (n) => set({ rows: n === FEWEST ? "" : String(n) }),
            }
          : undefined
      }
      columns={[
        {
          key: "file",
          label: "File",
          narrow: "title",
          width: 260,
          grows: true,
          sort: "up",
          cell: ({ task, o }) => (
            <Link to={fileAddress(o.digest, { run, step: task.name })} className={cx("font-mono wrap-anywhere", o.deleted ? "text-muted" : "text-link")}>
              {nameOf(o)}
              {o.kind === "dir" ? "/" : ""}
            </Link>
          ),
        },
        {
          key: "step",
          label: "Made by",
          narrow: "whole",
          width: 280,
          sort: "up",
          cell: ({ task }) => (
            <Link to={`${runAddress(v)}/steps/${stepPath(task.name)}`} className="font-mono text-ink-2 wrap-anywhere hover:underline">
              {task.name}
            </Link>
          ),
        },
        {
          key: "size",
          label: "Size",
          width: 100,
          align: "end",
          sort: "down",
          cell: ({ o }) => <span className="text-ink-2 tabular-nums">{o.kind === "dir" ? "folder" : bytes(o.size)}</span>,
        },
        {
          key: "save",
          label: "",
          width: 120,
          align: "end",
          cell: ({ o }) =>
            o.deleted ? (
              <span className="text-muted">Deleted</span>
            ) : (
              o.kind === "file" && (
              <Button variant="quiet" className="-my-1.5" href={downloadUrl(o.digest, nameOf(o))} download aria-label={`Download ${nameOf(o)}`}>
                Download
              </Button>
              )
            ),
        },
      ]}
    />
  );
  if (!tools) {
    return (
      <Card title={title} flush>
        {table}
      </Card>
    );
  }
  return (
    <div className="grid gap-2">
      <div role="search" aria-label={`Filter ${title.toLowerCase()}`} className="flex flex-wrap items-center gap-2 text-sm">
        <h2 className="text-md font-semibold">{title}</h2>
        <span data-field="files" role="status" className="mr-auto text-muted">
          {filtered ? `${shown.length.toLocaleString("en-US")} of ${count}` : count}
        </span>
        <SearchBox key={cleared} label="Search files" placeholder="Search name or step" value={search} onChange={(s) => set({ search: s })} />
        {(groups.length > 1 || steps.length > 0) && (
          <FilterMenu
            label="Step"
            chosen={steps}
            onChange={(step) => set({ step })}
            choices={groups.map((g) => ({ value: g, label: g, count: found.filter(({ task }) => task.group === g).length }))}
          />
        )}
        {filtered && (
          <Button variant="quiet" onClick={() => {
              setCleared((c) => c + 1);
              set({ search: "", step: "" });
            }}>
            Clear all
          </Button>
        )}
      </div>
      <Card label={title} flush>
        {table}
      </Card>
    </div>
  );
}

/** The run's end results; nothing where it has none. */
export function Results({ v, tasks }: { v: RunView; /** In the order they run in. */ tasks: StepView[] }) {
  const end = endResults(v, tasks);
  if (end.length === 0) return null;
  return (
    <div data-field="results" className="min-w-0">
      {/* The last step's come first: what a pipeline is run for is made last. */}
      <Files v={v} files={end} title="End results" name="results" usual={{ by: "step", down: true }} searchable={false} />
    </div>
  );
}

/** Every file that the run's steps made, but for its end results. */
export function FilesBetween({ v, tasks }: { v: RunView; tasks: StepView[] }) {
  const end = new Set(endResults(v, tasks).map(({ o }) => o));
  const every = made(tasks);
  const all = every.filter(({ o }) => !end.has(o));
  const over = !isGoing(v.state);
  return (
    <>
      {v.state !== "succeeded" && (
        <p className="text-ink-2">
          {over ? "This run has no end results, because it did not succeed." : "The end results come once the run has succeeded."}
          {all.length > 0 && ` The files that finished steps made are below.`}
        </p>
      )}
      {all.some(({ o }) => o.deleted) && (
        <p data-field="cleaned-up" className="text-ink-2">
          This run was cleaned up, so the files between its steps are deleted. Each one's page still says what made it.
        </p>
      )}
      {all.length > 0 && (
        <div data-field="files-between" className="min-w-0">
          <Files v={v} files={all} title={v.state === "succeeded" ? "Files between steps" : "Files so far"} name="files" usual={{ by: "step", down: false }} searchable />
        </div>
      )}
      {v.state === "succeeded" && every.length === 0 && <p className="text-muted">This run's steps made no files.</p>}
    </>
  );
}

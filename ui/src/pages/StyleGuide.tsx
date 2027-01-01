// The living style guide (ui/STYLE.md): every token and
// every building block, in each of its states. Its browser tests check
// that each block is here, accessible in light and dark, and looks as it
// did (screenshots, in CI).
import { useState, type ReactNode } from "react";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { AskFirst } from "../components/ui/AskFirst";
import { Badge } from "../components/ui/Badge";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Chips } from "../components/ui/Chips";
import { cellInputClass, Field, inputClass } from "../components/ui/Field";
import { Facts } from "../components/ui/Facts";
import { Menu } from "../components/ui/Menu";
import { PageHeader } from "../components/ui/PageHeader";
import { Picker } from "../components/ui/Picker";
import { ProgressBar } from "../components/ui/ProgressBar";
import { FilterMenu } from "../components/ui/FilterMenu";
import { DataTable } from "../components/ui/DataTable";
import { SearchBox } from "../components/ui/SearchBox";
import { ScrollTable } from "../components/ui/ScrollTable";
import { Tabs } from "../components/ui/Tabs";
import { Split } from "../components/ui/Split";
import { StepRows } from "../components/ui/StepRows";

const COLOURS = [
  "canvas", "surface", "subtle", "ink", "ink-2", "muted", "line", "line-strong", "accent", "on-accent", "link", "selected",
  "selected-ink", "ok", "ok-ink", "ok-soft", "ok-line", "run", "run-ink", "run-soft", "run-line", "bad", "bad-ink",
  "bad-soft", "bad-line", "warn", "warn-ink", "warn-soft", "warn-line", "wait", "wait-line",
];

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="grid gap-3">
      <h2 className="text-md font-semibold">{title}</h2>
      {children}
    </section>
  );
}

const samples = Array.from({ length: 24 }, (_, i) => `SRX16034${String(i).padStart(2, "0")}_liver_rep${(i % 3) + 1}`);

export function StyleGuide() {
  const adding = useAdding();
  const [filter, setFilter] = useState<"all" | "failed" | "done">("all");
  const [statuses, setStatuses] = useState(["failed"]);
  const [ticked, setTicked] = useState(["RNASEQ-13"]);
  const [picked, setPicked] = useState("failed");
  const rows = samples
    .map((s, i) => ({ sample: s, state: i === 5 ? "failed" : "done" }))
    .filter((r) => filter === "all" || r.state === filter);
  return (
    <div className="grid max-w-5xl gap-8">
      <PageHeader
        crumbs={[{ label: "elrio", to: "/" }, { label: "Style guide" }]}
        title="Style guide"
        badge={<Badge tone="ok">Living</Badge>}
        actions={<Button variant="primary">Primary action</Button>}
        facts={["Every token and building block", "Light and dark follow the system"]}
      />

      <Section title="Colour tokens">
        <ul className="grid grid-cols-2 gap-2 sm:grid-cols-4">
          {COLOURS.map((c) => (
            <li key={c} className="flex items-center gap-2">
              <span aria-hidden="true" className="size-6 rounded-md border border-line" style={{ background: `var(--color-${c})` }} />
              <code className="font-mono text-xs">{c}</code>
            </li>
          ))}
        </ul>
      </Section>

      <Section title="Type">
        <div className="grid gap-1">
          <p className="text-xl font-semibold">Page title, text-xl</p>
          <p className="text-md font-semibold">Card title, text-md</p>
          <p className="text-sm">Body text, text-sm: 13 px, for everything a person reads.</p>
          <p className="text-xs text-muted">Labels and counts, text-xs in muted.</p>
          <p className="font-mono">SRX1603405_heart_rep2 · salmon · 01M75A9359ZY</p>
        </div>
      </Section>

      <Section title="Buttons">
        <div className="flex flex-wrap gap-2">
          <Button variant="primary">Start the run</Button>
          <Button>Graph of steps</Button>
          <Button variant="quiet">View log</Button>
          <Button variant="primary" disabled>
            Disabled
          </Button>
          <Button to="/style">A link as a button</Button>
        </div>
        <div className="flex flex-wrap items-center gap-3">
          <AddButton adding={adding}>Add a project</AddButton>
          {adding.open ? <Button onClick={adding.stop}>Cancel</Button> : <span className="text-muted">Opens the form for adding one.</span>}
          <Menu items={[{ label: "Edit details", onChoose: () => {} }]} />
        </div>
      </Section>

      <Section title="Badges">
        <div className="flex flex-wrap gap-2">
          <Badge tone="ok">Succeeded</Badge>
          <Badge tone="run">Running</Badge>
          <Badge tone="bad">Failed</Badge>
          <Badge tone="warn">Cancelled</Badge>
          <Badge tone="wait">Waiting</Badge>
        </div>
      </Section>

      <Section title="Banners">
        <Banner tone="bad" title="3 tasks failed in salmon, so merge_counts did not run">
          <p className="border-t border-bad-line px-4 py-2 font-mono">SRX1603405_heart_rep2 · ran out of memory (limit 4,096 MB)</p>
        </Banner>
        <Banner tone="warn" title="1 file has no partner: SRX1609999_liver_rep1_S97_L001_R1_001.fastq.gz" />
        <Banner tone="ok" title="Ready: every file found, nothing listed twice" />
        <Banner tone="run" title="Starting runs is switched off on this server" />
      </Section>

      <Section title="A question before something hard to undo">
        <AskFirst modal={false} title="Remove Ana Ruiz?" yes="Remove the account" act={() => Promise.resolve()} onClose={() => {}}>
          <p>Ana Ruiz can no longer log in, and the keys of their agents stop working.</p>
        </AskFirst>
      </Section>

      <Section title="Cards, chips and tables">
        <Card
          title="Tasks"
          flush
          actions={
            <Chips
              label="Show"
              value={filter}
              onChange={setFilter}
              options={[
                { value: "all", label: `All ${samples.length}` },
                { value: "failed", label: "Failed 1" },
                { value: "done", label: `Done ${samples.length - 1}` },
              ]}
            />
          }
        >
          <ScrollTable
            label="Tasks"
            rows={rows}
            rowKey={(r) => r.sample}
            columns={[
              { key: "task", label: "Task", narrow: "title", width: 3, cell: (r) => <span className="font-mono">{r.sample}</span> },
              { key: "state", label: "salmon", width: 1, cell: (r) => <Badge tone={r.state === "failed" ? "bad" : "ok"}>{r.state}</Badge> },
              { key: "mem", label: "Peak memory", width: 1, align: "end", cell: () => "2,840 MB" },
            ]}
          />
        </Card>
        <Split
          main={
            <Card title="A card with padding">
              <p>Cards hold one subject each. Their title is text-md, their corners rounded-lg.</p>
            </Card>
          }
          side={
            <Card title="Beside it" flush>
              <p className="border-b border-line p-4">
                Split puts a side panel beside the main column; they stack on a phone. A table with no room for columns shows each row as a block.
              </p>
              <ScrollTable
                label="Tasks in a narrow space"
                height="none"
                rows={rows.slice(0, 2)}
                rowKey={(r) => r.sample}
                columns={[
                  { key: "task", label: "Task", narrow: "title", cell: (r) => <span className="font-mono">{r.sample}</span> },
                  { key: "state", label: "salmon", cell: (r) => <Badge tone={r.state === "failed" ? "bad" : "ok"}>{r.state}</Badge> },
                  { key: "mem", label: "Peak memory", align: "end", cell: () => "2,840 MB" },
                ]}
              />
            </Card>
          }
        />
      </Section>

      <Section title="Filters above a long table">
        <div className="flex flex-wrap items-center gap-2">
          <Picker label="Status" none="Any status" value={picked} onChange={setPicked} options={[{ value: "failed", label: "Failed (3)" }]} />
          <Picker label="Version" value="1.4" onChange={() => {}} options={[{ value: "1.4", label: "1.4 (default)" }]} />
          <Picker label="Pipeline" none="Any pipeline" value="" onChange={() => {}} options={[{ value: "rnaseq", label: "rnaseq" }]} />
        </div>
        <Tabs
          label="Parts of a page"
          tabs={[
            { label: "Overview", to: "/style", here: true },
            { label: "Runs", to: "/style", here: false },
          ]}
        />
        <Card title="Details">
          <Facts
            facts={[
              { label: "Version", value: "1.4, the default" },
              { label: "Source", value: "The folder /srv/pipelines/rnaseq" },
            ]}
          />
        </Card>
        <div className="flex flex-wrap gap-2 text-sm">
          <SearchBox label="Search by name or title" placeholder="Search name or title" value="" onChange={() => {}} />
          <FilterMenu label="Pipeline" chosen={[]} onChange={() => {}} choices={[{ value: "rnaseq", label: "rnaseq", count: 12 }]} />
          <FilterMenu
            label="Status"
            chosen={statuses}
            onChange={setStatuses}
            choices={[
              { value: "failed", label: "Failed", count: 3 },
              { value: "interrupted", label: "Interrupted", count: 1 },
              { value: "lost", label: "Lost", count: 1 },
            ]}
          />
          <FilterMenu label="Started" any="Any date" chosen={["today"]} onChange={() => {}} choices={[{ value: "today", label: "Today" }]} />
        </div>
        <Card title="A long list to order, tick and page through" flush>
          <DataTable
            label="Runs in order"
            rows={[
              { run: "RNASEQ-14", started: "30 Dec 2026" },
              { run: "RNASEQ-13", started: "29 Dec 2026" },
            ]}
            rowKey={(r) => r.run}
            rowName={(r) => r.run}
            ticked={ticked}
            onTicked={setTicked}
            order={{ by: "started", down: true }}
            onOrder={() => {}}
            orders={[{ label: "Newest first", order: { by: "started", down: true } }]}
            pages={{ page: 1, size: 25, total: 27, onPage: () => {}, onSize: () => {} }}
            columns={[
              { key: "run", label: "Run", narrow: "title", width: 120, grows: true, sort: "up", cell: (r) => <span className="font-mono">{r.run}</span> },
              { key: "started", label: "Started", width: 140, sort: "down", cell: (r) => r.started },
              { key: "took", label: "Took", width: 100, align: "end", sort: "down", cell: () => "2h 14m" },
            ]}
          />
        </Card>
      </Section>

      <Section title="Step rows and progress">
        <Card title="Steps" flush>
          <StepRows
            label="Steps"
            rows={[
              { name: "trimgalore", note: "once per row", tone: "ok", total: 24, done: 24, count: "24 of 24 done", time: "2m 10s", to: "/style" },
              { name: "salmon", note: "once per row", tone: "bad", total: 24, done: 18, running: 5, failed: 1, count: "18 done · 5 running · 1 failed", time: "14m 02s", to: "/style" },
              { name: "merge_counts", note: "once", tone: "wait", total: 1, done: 0, count: "not run: salmon failed", time: "–", to: "/style" },
            ]}
          />
        </Card>
        <Card label="Progress bar">
          <ProgressBar total={49} done={42} running={5} failed={1} label="42 of 49 steps · 5 running · 1 failed" />
        </Card>
      </Section>

      <Section title="Fields">
        <div className="grid max-w-xl gap-4">
          <Field id="style-genome" option="genome" label="genome" hint="Leave empty to use the pipeline's own genome.fa.">
            <input id="style-genome" className={inputClass} placeholder="s3://refs/GRCh38/genome.fa.gz" />
          </Field>
          <Field id="style-gtf" option="gtf" label="gtf" problems={["s3://refs/GRCh38/annotation.gtf is empty"]}>
            <input id="style-gtf" className={inputClass} aria-invalid="true" defaultValue="s3://refs/GRCh38/annotation.gtf" />
          </Field>
          <Field id="style-cell" label="In a table's row" hint="cellInputClass: smaller, so 96 rows stay compact.">
            <input id="style-cell" className={cellInputClass} defaultValue="SRX1603405_heart_rep2" />
          </Field>
        </div>
      </Section>
    </div>
  );
}

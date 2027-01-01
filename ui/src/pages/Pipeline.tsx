// One pipeline, with a tab for each thing people come to its page for: what a
// run needs and its steps, its runs, its versions, and its images. The
// address has the version, and `?tab=` the tab.
import { useState } from "react";
import { Link, useNavigate, useParams, useSearchParams } from "react-router";
import {
  allowed,
  buildImages,
  getPermissions,
  getPipeline,
  listAccounts,
  listBuilds,
  listPipelines,
  listRuns,
  runAddress,
  runChoices,
  runName,
  versionImages,
  whyNotStart,
  type GraphNode,
  type ImagesBuilding,
  type PipelineListing,
  type PipelineVersionView,
} from "../api/client";
import type { RunVersion } from "../api/types";
import { useFetch, useInterval } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { RunList } from "../components/RunList";
import { StepsCard } from "../components/StepsCard";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Facts } from "../components/ui/Facts";
import { PageHeader } from "../components/ui/PageHeader";
import { Picker } from "../components/ui/Picker";
import { ScrollTable } from "../components/ui/ScrollTable";
import { Split } from "../components/ui/Split";
import { Tabs } from "../components/ui/Tabs";
import { BUILD_STATE, buildRunning, buildTook } from "../lib/builds";
import { day, who } from "../lib/format";
import { holds, pipelineAddress, settingWords, Source, steps, takes } from "../lib/pipeline";

const TABS = { overview: "Overview", runs: "Runs", versions: "Versions", images: "Images" };
type TabName = keyof typeof TABS;

const total = (versions: RunVersion[]) => versions.reduce((n, v) => n + v.runs, 0);

/** Its samplesheets with their columns, its other inputs, then its settings. */
function NeedsCard({ view, local }: { view: PipelineVersionView; /** Whether a run may read files of the server's own disk. */ local: boolean }) {
  const sheets = view.options.filter((o) => o.samplesheet != null);
  const inputs = view.options.filter((o) => o.samplesheet == null);
  const settings = view.settings ?? [];
  const own = <span className="text-muted">The pipeline has its own, which you can replace.</span>;
  return (
    <Card title="What a run needs">
      <div data-field="needs" className="grid gap-4">
        {view.options.length === 0 && settings.length === 0 && <p>Nothing from you.</p>}
        {sheets.map((o) => (
          <div key={o.option} data-need={o.option.replace(/^--/, "")} className="grid gap-2">
            <div>
              <h3 className="font-semibold">Samplesheet{sheets.length > 1 && ` ${o.samplesheet}`}</h3>
              {o.description && <p className="wrap-anywhere text-ink-2">{o.description}</p>}
              <p>{o.must_be_given ? <span className="text-muted">A table with these columns.</span> : own}</p>
            </div>
            <Facts facts={(o.columns ?? []).map((c) => ({ label: <span className="font-mono text-ink">{c.name}</span>, value: holds(c, local) }))} />
          </div>
        ))}
        {inputs.length > 0 && (
          <div className="grid gap-2">
            <h3 className="font-semibold">Inputs</h3>
            <Facts
              facts={inputs.map((o) => ({
                label: <span className="font-mono text-ink">{o.option.replace(/^--/, "")}</span>,
                value: (
                  <span data-need={o.option.replace(/^--/, "")}>
                    {o.description ?? (o.must_be_given && <span className="text-muted">No description</span>)}{" "}
                    {o.optional ? <span className="text-muted">A run may go without it.</span> : !o.must_be_given && own}
                  </span>
                ),
              }))}
            />
          </div>
        )}
        {settings.length > 0 && (
          <div className="grid gap-2">
            <h3 className="font-semibold">Settings</h3>
            <Facts
              facts={settings.map((s) => ({
                label: <span className="font-mono text-ink">{s.name}</span>,
                value: (
                  <span data-setting={s.name}>
                    {s.description}{" "}
                    <span className="text-muted">
                      {takes(s)}. {s.default != null ? `It is ${settingWords(s.default)} unless you change it.` : "You choose it for each run."}
                    </span>
                  </span>
                ),
              }))}
            />
          </div>
        )}
      </div>
    </Card>
  );
}

/** Whether a step's image is one that elrio builds from a pixi.lock. */
const builds = (n: GraphNode) => !!n.image?.endsWith("pixi.lock");

/** How long the page waits for a build that it asked for to be recorded. */
const RECORDED_WITHIN = 30_000;

/** Which of the version's images are built, asked again while one is being
 * built. */
function useImages(v: PipelineVersionView) {
  const any = steps(v.graph).some(builds);
  const images = useFetch(`images:${v.name}:${v.version}:${any}`, (signal) =>
    any ? versionImages(v.name, v.version, signal) : Promise.resolve({ built: [], missing: [] }),
  );
  const all = useFetch("builds", (signal) => listBuilds(signal));
  const missing = images.data?.missing ?? [];
  // The newest build of an image that is not there yet.
  const latest = (tag: string) => all.data?.find((b) => b.tag === tag);
  // The server answers before the builds it was asked for are recorded. Until
  // each has a newer build than it had then, it counts as being built.
  const [asked, setAsked] = useState<{ until: number; had: Map<string, string | undefined> }>();
  const starting = (tag: string) => !!asked?.had.has(tag) && latest(tag)?.build === asked.had.get(tag);
  const running = missing.some((m) => {
    const b = latest(m.tag);
    return starting(m.tag) || (b && buildRunning(b));
  });
  const reload = () => {
    images.reload();
    all.reload();
  };
  useInterval(
    () => {
      if (asked && Date.now() > asked.until) setAsked(undefined);
      images.poll();
      all.poll();
    },
    2_000,
    running,
  );
  /** Builds of these tags were asked for, and follow. */
  const follow = (tags: string[]) => {
    setAsked({ until: Date.now() + RECORDED_WITHIN, had: new Map(tags.map((t) => [t, latest(t)?.build])) });
    reload();
  };
  return { any, images, missing, latest, running, starting, reload, follow, past: all };
}

function DetailsCard({
  view,
  listing,
  ran,
  images,
  at,
}: {
  view: PipelineVersionView;
  listing: PipelineListing | undefined;
  ran: RunVersion[] | undefined;
  images: ReturnType<typeof useImages>;
  at: (tab: TabName) => string;
}) {
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const newest = useFetch(`newest-run:${view.name}`, (signal) => listRuns({ pipeline: [view.name], limit: 1 }, signal));
  const all = steps(view.graph);
  const perRow = all.filter((s) => s.for_each).length;
  const last = newest.data?.[0];
  const words = () => {
    if (!images.any) return all.some((s) => s.image) ? "All ready-made" : "None: its steps run as host processes";
    if (images.images.error) return "Not known";
    if (!images.images.data) return "…";
    if (images.running) return "Being built";
    const n = images.missing.length;
    return n === 0 ? "All built" : `${n} not built yet`;
  };
  return (
    <Card title="Details">
      <Facts
        facts={[
          {
            label: "Version",
            value: (
              <>
                {view.version}
                {view.default && ", the default"}
                {view.retired && ", retired: no new run can use it"}
                {listing && listing.versions.length > 1 && (
                  <>
                    {" "}
                    <Link to={at("versions")} className="text-link underline">
                      See all {listing.versions.length}
                    </Link>
                  </>
                )}
              </>
            ),
          },
          { label: "Added", field: "added", value: `${day(view.added_ms)}, by ${who(view.added_by, accounts.data) ?? "–"}` },
          { label: "Source", field: "source", value: <Source source={view.source} /> },
          { label: "Steps", field: "steps", value: `${all.length}${perRow ? `, of which ${perRow} ${perRow === 1 ? "runs" : "run"} once per row` : ""}` },
          {
            label: "Images",
            field: "images",
            value: (
              <Link to={at("images")} className="text-link hover:underline">
                {words()}
              </Link>
            ),
          },
          {
            label: "Runs",
            field: "runs",
            value: ran ? `${ran.find((r) => r.version === view.version)?.runs ?? 0} of this version, ${total(ran)} in all` : "…",
          },
          {
            label: "Last run",
            field: "last-run",
            value: last ? (
              <>
                <Link to={runAddress(last)} className="font-mono text-link underline">
                  {runName(last)}
                </Link>
                , {day(last.started_ms)}
              </>
            ) : newest.data ? (
              "None yet"
            ) : (
              "…"
            ),
          },
        ]}
      />
    </Card>
  );
}

function Versions({ listing, ran }: { listing: PipelineListing | undefined; ran: RunVersion[] | undefined }) {
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  if (!listing) return <Loading />;
  return (
    <Card label="Versions" flush>
      <ScrollTable
        label="Versions"
        height="none"
        // The newest first.
        rows={[...listing.versions].reverse()}
        rowKey={(v) => v.version}
        rowProps={(v) => ({ "data-version": v.version })}
        empty="No versions yet."
        columns={[
          {
            key: "version",
            label: "Version",
            narrow: "title",
            cell: (v) => (
              <span className="flex flex-wrap items-center gap-2">
                <Link to={pipelineAddress(listing.name, v.version)} className="font-mono font-semibold text-ink hover:underline">
                  {v.version}
                </Link>
                {v.default && <Badge tone="ok">default</Badge>}
                {v.retired && <Badge tone="wait">retired</Badge>}
                {v.error && <Badge tone="bad">cannot be launched</Badge>}
              </span>
            ),
          },
          {
            key: "added",
            label: "Added",
            width: 1.4,
            cell: (v) => (
              <span className="grid">
                {day(v.added_ms)}
                <span className="wrap-anywhere text-muted">{who(v.added_by, accounts.data) ?? "–"}</span>
              </span>
            ),
          },
          { key: "source", label: "Source", narrow: "whole", width: 2.4, cell: (v) => <Source source={v.source} /> },
          {
            key: "runs",
            label: "Runs",
            width: 0.5,
            align: "end",
            cell: (v) => (
              <span data-field="runs" className="tabular-nums">
                {ran ? (ran.find((r) => r.version === v.version)?.runs ?? 0) : "…"}
              </span>
            ),
          },
        ]}
      />
    </Card>
  );
}

/** Each step's image, whether it is built, and the builds so far
 * (ARCHITECTURE.md §6.7). */
function Images({ view, images, mayBuild }: { view: PipelineVersionView; images: ReturnType<typeof useImages>; mayBuild: boolean }) {
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState<ImagesBuilding>();
  const [error, setError] = useState<Error>();
  const ask = async () => {
    setBusy(true);
    setError(undefined);
    try {
      const answer = await buildImages(view.name, view.version);
      setDone(answer);
      images.follow(answer.building.map((w) => w.tag));
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };
  const state = (s: GraphNode) => {
    if (!s.image) return <span className="text-muted">None needed</span>;
    if (!builds(s)) return <span className="text-muted">Ready-made</span>;
    if (images.images.error) return <span className="text-muted">Not known</span>;
    if (!images.images.data) return <span className="text-muted">…</span>;
    const missing = images.missing.find((m) => m.steps.includes(s.name));
    if (!missing) return <Badge tone="ok">Built</Badge>;
    if (images.starting(missing.tag)) return <Badge tone={BUILD_STATE.waiting.tone}>{BUILD_STATE.waiting.words}</Badge>;
    const b = images.latest(missing.tag);
    // A build whose image has been removed since says nothing about now.
    if (!b || b.state === "succeeded") return <Badge tone="wait">Not built</Badge>;
    return (
      <Link to={`/builds/${b.build}`} className="hover:underline">
        <Badge tone={BUILD_STATE[b.state].tone}>{BUILD_STATE[b.state].words}</Badge>
      </Link>
    );
  };
  const past = (images.past.data ?? []).filter((b) => b.pipeline === view.name);
  return (
    <>
      {images.images.error && <Problem error={images.images.error} />}
      {error && <Problem error={error} />}
      {done && (
        <p data-field="build-images-result" role="status" className="text-ink-2">
          {done.building.length > 0 ? `Building the images of ${done.building.map((w) => w.steps.join(", ")).join("; ")}.` : "Its images are built."}
        </p>
      )}
      <Card
        title={`Images of ${view.version}`}
        flush
        actions={
          mayBuild && images.missing.length > 0 && !images.running ? (
            <Button disabled={busy} onClick={() => void ask()}>
              Build images
            </Button>
          ) : undefined
        }
      >
        {images.any && (
          <p className="border-b border-line px-4 py-3 text-ink-2">
            elrio builds some of these from a step's pixi.lock, the list of its software. A run waits until its images are built, so building them now
            lets it start at once.
          </p>
        )}
        <ScrollTable
          label="Images"
          height="none"
          rows={steps(view.graph)}
          rowKey={(s) => s.id}
          rowProps={(s) => ({ "data-image-of": s.name })}
          columns={[
            { key: "step", label: "Step", narrow: "title", cell: (s) => <span className="font-mono wrap-anywhere">{s.name}</span> },
            {
              key: "image",
              label: "Image",
              narrow: "whole",
              width: 3,
              cell: (s) => (s.image ? builds(s) ? `B${s.image.slice(1).replace("uilt from", "uilt by elrio from")}` : <Mono>{s.image}</Mono> : "Runs as a host process"),
            },
            { key: "state", label: "State", cell: state },
          ]}
        />
      </Card>
      {(past.length > 0 || images.any) && (
        <Card
          title="Past builds"
          flush
          actions={
            <Link to="/builds" className="text-link hover:underline">
              Builds of every pipeline
            </Link>
          }
        >
          <ScrollTable
            label="Past builds"
            height="none"
            rows={past}
            rowKey={(b) => b.build}
            rowProps={(b) => ({ "data-build": b.build })}
            empty="No builds yet."
            columns={[
              {
                key: "step",
                label: "Step",
                narrow: "title",
                cell: (b) => (
                  <Link to={`/builds/${b.build}`} className="font-mono wrap-anywhere text-ink hover:underline">
                    {b.steps.join(", ")}
                  </Link>
                ),
              },
              { key: "state", label: "State", cell: (b) => <Badge tone={BUILD_STATE[b.state].tone}>{BUILD_STATE[b.state].words}</Badge> },
              { key: "asked", label: "Asked for", width: 1.4, cell: (b) => day(b.requested_ms) },
              { key: "took", label: "Took", width: 0.6, align: "end", cell: (b) => buildTook(b) ?? "–" },
            ]}
          />
        </Card>
      )}
    </>
  );
}

function Shown({ v }: { v: PipelineVersionView }) {
  const [at] = useSearchParams();
  const navigate = useNavigate();
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const pipelines = useFetch("pipelines", (signal) => listPipelines(signal));
  const choices = useFetch(`run-choices:of:${v.name}`, (signal) => runChoices({ pipeline: [v.name] }, signal));
  const images = useImages(v);
  const asked = at.get("tab") ?? "";
  const tab: TabName = Object.hasOwn(TABS, asked) ? (asked as TabName) : "overview";
  const address = (t: TabName, version = v.version) => pipelineAddress(v.name, version) + (t === "overview" ? "" : `?tab=${t}`);
  const listing = pipelines.data?.find((p) => p.name === v.name);
  const ran = choices.data && (choices.data.pipelines.find((p) => p.name === v.name)?.versions ?? []);
  const start = !v.retired && !v.error && permissions.data && whyNotStart(permissions.data) !== "role";
  const mayBuild = !v.retired && !!permissions.data?.can_change && (!permissions.data.account || allowed(permissions.data, "start-run"));
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[{ label: "Pipelines", to: "/pipelines" }, { label: v.name }]}
        title={v.name}
        tab={`${v.name} ${v.version}`}
        badge={
          <Picker
            label="Version"
            value={v.version}
            onChange={(version) => void navigate(address(tab, version))}
            options={[...(listing?.versions ?? [v])]
              .reverse()
              .map((o) => ({ value: o.version, label: `${o.version}${o.default ? " (default)" : o.retired ? " (retired)" : ""}` }))}
          />
        }
        actions={
          start ? (
            <Button variant="primary" to={`${pipelineAddress(v.name, v.version)}/start`}>
              New run
            </Button>
          ) : undefined
        }
        facts={v.description ? [<span data-field="description" className="wrap-anywhere">{v.description}</span>] : []}
        tabs={
          <Tabs
            label="Parts of this pipeline"
            tabs={(Object.keys(TABS) as TabName[]).map((t) => ({ label: TABS[t], to: address(t), here: t === tab }))}
          />
        }
      />
      {v.error && <Problem error={new Error(`Cannot be launched: ${v.error}`)} />}
      {tab === "overview" && (
        <>
          <Split main={<NeedsCard view={v} local={permissions.data?.local_files ?? false} />} side={<DetailsCard view={v} listing={listing} ran={ran} images={images} at={address} />} />
          <StepsCard graph={v.graph} />
        </>
      )}
      {tab === "runs" && <RunList pipeline={v.name} />}
      {tab === "versions" && (pipelines.error ? <Problem error={pipelines.error} /> : <Versions listing={listing} ran={ran} />)}
      {tab === "images" && <Images key={v.version} view={v} images={images} mayBuild={mayBuild} />}
    </section>
  );
}

export function Pipeline() {
  const { name = "", version = "default" } = useParams();
  const view = useFetch(`pipeline:${name}:${version}`, (signal) => getPipeline(name, version, signal));
  if (view.error) return <ErrorPage error={view.error} what="pipeline" name={`${name} ${version}`} on={{ label: "See all pipelines", to: "/pipelines" }} />;
  if (!view.data) return <Loading />;
  return <Shown v={view.data} />;
}

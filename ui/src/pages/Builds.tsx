// Image builds (ARCHITECTURE.md §6.7):
// each turns a step's pixi package list into a container image, apart from
// any run. The list, newest first, and one build's page with its record and
// its log, followed while it runs.
import { Link, useParams } from "react-router";
import { getBuild, listBuilds, listAccounts, type BuildState, type BuildView } from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { Loading, Problem } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { NotUpdating } from "../components/NotUpdating";
import { Badge } from "../components/ui/Badge";
import { Card } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { bytes, day, duration, who, type Tone } from "../lib/format";

const STATE: Record<BuildState, { words: string; tone: Tone }> = {
  waiting: { words: "Waiting", tone: "wait" },
  building: { words: "Building", tone: "run" },
  succeeded: { words: "Built", tone: "ok" },
  failed: { words: "Failed", tone: "bad" },
  lost: { words: "Lost", tone: "warn" },
};

/** What a build made an image for, such as "toy: repeat". */
function what(b: BuildView): string {
  const steps = b.steps.join(", ");
  return b.pipeline ? `${b.pipeline}: ${steps}` : steps;
}

function took(b: BuildView): string | undefined {
  if (b.started_ms == null) return undefined;
  return duration((b.finished_ms ?? Date.now()) - b.started_ms);
}

function running(b: BuildView): boolean {
  return b.state === "waiting" || b.state === "building";
}

export function Builds() {
  const builds = useFetch("builds", (signal) => listBuilds(signal));
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const all = builds.data ?? [];
  useInterval(builds.poll, 2000, all.some(running));
  const names = accounts.data ?? [];
  return (
    <section className="grid gap-4">
      <PageHeader title="Builds" facts={builds.data ? [`${all.filter(running).length} running`] : []} />
      <p className="max-w-prose text-ink-2">
        Each build turns a step's package list, its pixi.toml and pixi.lock, into a container image. A run never builds: it uses images
        built here.
      </p>
      <NotUpdating late={builds.late} />
      {builds.error && <Problem error={builds.error} />}
      {!builds.data && !builds.error && <Loading />}
      {builds.data && (
        <Card title="Builds, newest first" flush>
          {all.length === 0 && <p className="p-4 text-muted">No builds yet.</p>}
          <ul className="divide-y divide-line">
            {all.map((b) => (
              <li key={b.build} data-build={b.build} className="grid gap-1 p-4">
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                  <Link to={`/builds/${b.build}`} className="font-semibold text-ink underline-offset-2 hover:underline">
                    {what(b)}
                  </Link>
                  <span data-field="build-state">
                    <Badge tone={STATE[b.state].tone}>{STATE[b.state].words}</Badge>
                  </span>
                  <span className="text-xs text-muted">{day(b.requested_ms)}</span>
                </div>
                <p className="text-sm text-ink-2">
                  {[who(b.asked_by, names) && `asked by ${who(b.asked_by, names)}`, b.host && `on ${b.host}`, took(b) && `took ${took(b)}`]
                    .filter(Boolean)
                    .join(" · ")}
                </p>
                {b.message && <p className="text-sm text-bad-ink">{b.message}</p>}
              </li>
            ))}
          </ul>
        </Card>
      )}
    </section>
  );
}

export function Build() {
  const { build = "" } = useParams();
  const got = useFetch(`build:${build}`, (signal) => getBuild(build, signal));
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const b = got.data?.build;
  useInterval(got.poll, 2000, b !== undefined && running(b));
  const names = accounts.data ?? [];
  const facts: [string, string | undefined, string][] = b
    ? [
        ["Asked by", who(b.asked_by, names), "build-asked-by"],
        ["Built on", b.host ?? undefined, "build-host"],
        ["Took", took(b), "build-took"],
        ["Processor", b.platform, "build-platform"],
        ["Image", b.image ?? undefined, "build-image"],
        ["Size in the store", b.size != null ? bytes(b.size) : undefined, "build-size"],
        ["Folder", b.folder, "build-folder"],
        ["pixi.lock", b.lock, "build-lock"],
      ]
    : [];
  if (got.error) return <ErrorPage error={got.error} what="build" name={build} on={{ label: "See all builds", to: "/builds" }} />;
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[{ to: "/builds", label: "Builds" }]}
        title={b ? `Image for ${what(b)}` : "Build"}
        badge={
          b && (
            <span data-field="build-state">
              <Badge tone={STATE[b.state].tone}>{STATE[b.state].words}</Badge>
            </span>
          )
        }
      />
      <NotUpdating late={got.late} />
      {!got.data && <Loading />}
      {b && got.data && (
        <>
          {b.message && (
            <p data-field="build-message" role="alert" className="rounded border border-bad-line px-3 py-2 text-bad-ink">
              {b.message}
            </p>
          )}
          <Card title="The build">
            <dl className="grid gap-2 text-sm">
              {facts
                .filter(([, v]) => v)
                .map(([k, v, field]) => (
                  <div key={k} className="grid gap-0.5 sm:grid-cols-4 sm:gap-4">
                    <dt className="text-muted">{k}</dt>
                    <dd data-field={field} className="min-w-0 break-all font-mono text-ink sm:col-span-3">
                      {v}
                    </dd>
                  </div>
                ))}
            </dl>
          </Card>
          <Card title="Log" flush>
            <pre data-field="build-log" className="max-h-96 overflow-auto p-4 font-mono text-xs whitespace-pre-wrap text-ink">
              {got.data.log || "Nothing written yet."}
            </pre>
          </Card>
        </>
      )}
    </section>
  );
}

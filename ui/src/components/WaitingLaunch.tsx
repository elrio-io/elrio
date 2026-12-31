// A launch whose images are still being built
// (ARCHITECTURE.md §6.7), or that waits for an upgrade of elrio
// (ARCHITECTURE.md §14.7), or that takes a while to start: its run's
// page shows this until the run starts, then the run.
import { useEffect, useState } from "react";
import { Link } from "react-router";
import { allowed, getLaunch, getPermissions, listAccounts, listBuilds, type BuildView } from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { who } from "../lib/format";
import { Loading } from "./common";
import { ErrorPage } from "./ErrorPage";
import { NotUpdating } from "./NotUpdating";
import { StopRun } from "./StopRun";
import { Badge } from "./ui/Badge";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";
import { PageHeader } from "./ui/PageHeader";

export function WaitingLaunch({ run, notFound, onStarted }: { run: string; notFound: Error; onStarted: () => void }) {
  const launch = useFetch(`launch:${run}`, (signal) => getLaunch(run, signal));
  const builds = useFetch(`builds-for:${run}`, (signal) => listBuilds(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const [stopping, setStopping] = useState(false);
  const l = launch.data;
  const starting = l?.state === "starting";
  const waiting = l?.state === "waiting";
  useInterval(launch.poll, 2000, waiting || starting);
  useInterval(builds.poll, 2000, waiting);
  const started = l?.state === "started";
  useEffect(() => {
    if (started) onStarted();
  }, [started, onStarted]);
  // No launch waited as this run: the run itself is not there.
  if (launch.error) return <ErrorPage error={notFound} what="run" name={run} on={{ label: "See all runs", to: "/" }} />;
  if (!l)
    return (
      <>
        <NotUpdating late={launch.late} />
        <Loading />
      </>
    );
  const canStop = (waiting || starting) && allowed(permissions.data, "stop-run");
  // The newest build of each image.
  const images = l.waiting_for.length > 0;
  const buildOf = (tag: string): BuildView | undefined => (builds.data ?? []).find((b) => b.tag === tag);
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[{ label: "Runs", to: "/" }]}
        actions={canStop && <Button onClick={() => setStopping(true)}>Stop this run</Button>}
        title={l.pipeline}
        badge={
          <span data-field="launch-state">
            {l.state === "failed" ? (
              <Badge tone="bad">Did not start</Badge>
            ) : l.state === "stopped" ? (
              <Badge tone="warn">Stopped</Badge>
            ) : (
              <Badge tone="run">{images ? "Waiting for images" : waiting ? "Waiting for an upgrade" : "Starting"}</Badge>
            )}
          </span>
        }
      />
      <NotUpdating late={launch.late} />
      {canStop && stopping && (
        <StopRun run={run} name={`this run of ${l.pipeline}`} started={false} onStopped={launch.reload} onClose={() => setStopping(false)} />
      )}
      {l.state === "stopped" ? (
        <p data-field="launch-stopped" className="max-w-prose text-ink-2">
          Stopped by {who(l.stopped_by, accounts.data) ?? "someone"} before it started. Nothing ran.
        </p>
      ) : l.state === "failed" ? (
        <p data-field="launch-message" role="alert" className="rounded border border-bad-line px-3 py-2 text-bad-ink">
          Nothing ran: {l.message}
        </p>
      ) : !images && !waiting ? (
        <p data-field="launch-starting" className="max-w-prose text-ink-2">
          {l.message ? `${l.message}.` : "This run is starting. That can take a few minutes, such as when its images are copied first. This page shows the run once it has started. Do not start it again."}
        </p>
      ) : !images ? (
        <p data-field="launch-upgrade" className="max-w-prose text-ink-2">
          elrio is being upgraded. This run starts by itself once that is done. Nothing runs before then.
        </p>
      ) : (
        <p className="max-w-prose text-ink-2">
          This run starts by itself once {l.waiting_for.length === 1 ? "its image is" : "its images are"} built. Nothing runs before then.
        </p>
      )}
      {images && <Card title="Images it needs" flush>
        <ul className="divide-y divide-line">
          {l.waiting_for.map((w) => {
            const b = buildOf(w.tag);
            return (
              <li key={w.tag} data-image={w.tag} className="flex flex-wrap items-center gap-x-3 gap-y-1 p-4">
                <span className="font-semibold text-ink">{w.steps.join(", ")}</span>
                {b ? (
                  <Link to={`/builds/${b.build}`} className="text-sm underline-offset-2 hover:underline">
                    {b.state === "building" ? "Building: follow its log" : b.state === "succeeded" ? "Built" : b.state === "failed" ? "Build failed: read its log" : "Build"}
                  </Link>
                ) : (
                  <span className="text-sm text-muted">Build starting</span>
                )}
              </li>
            );
          })}
        </ul>
      </Card>}
    </section>
  );
}

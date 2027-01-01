// A task's page: what happened when one step ran, for one row or once,
// then its latest attempt's log, followed while it runs, and its memory and
// CPU over time. Its address is readable: /runs/<run>/steps/salmon/WT_REP1.
import { useEffect, useRef } from "react";
import { Link, useParams } from "react-router";
import { getReadings, getRun, runAddress, runName, stepName, stepPath } from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { Loading, Mono } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { Badge } from "../components/ui/Badge";
import { Card } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { LogView } from "../components/LogView";
import { NotUpdating } from "../components/NotUpdating";
import { ranMs, StepDetail, waitingSince } from "../components/StepDetail";
import { UsageChart } from "../components/UsageChart";
import { duration, stateWord, toneOf, when } from "../lib/format";
import { isGoing } from "../lib/run";

export function Step() {
  const { run = "", step = "", key } = useParams();
  const name = stepName(step, key);
  const view = useFetch(`run:${run}`, (signal) => getRun(run, signal));
  const s = view.data?.steps[name];
  const attempt = s?.attempts[s.attempts.length - 1];
  const running = s?.state === "running";
  // Until the step is over, keep checking: it may not have started yet.
  const unfinished = view.data !== undefined && isGoing(view.data.state) && !["committed", "reused", "failed", "skipped", "cancelled"].includes(s?.state ?? "pending");
  const readings = useFetch(`readings:${run}:${name}:${attempt?.id ?? ""}`, (signal) =>
    attempt ? getReadings(run, name, attempt.id, signal) : Promise.resolve(undefined),
  );
  // While it runs, the chart grows and the step's state is checked.
  useInterval(readings.poll, 5000, running);
  useInterval(view.poll, 2000, unfinished);
  // Once it stops running, fetch its final figures.
  const was = useRef(running);
  useEffect(() => {
    if (was.current && !running) readings.reload();
    was.current = running;
  }, [running, readings]);

  // Its times leave out its wait for a machine.
  const now = Date.now();
  const since = s && waitingSince(s);
  const ran = s && ranMs(s, now);
  const facts: string[] = [];
  if (since !== undefined) facts.push(`Waiting since ${when(since)}`);
  else if (attempt?.ended_ms != null) facts.push(`Ended ${when(attempt.ended_ms)}`);
  else if (ran !== undefined) facts.push(`Started ${when(now - ran)}`);
  if (ran !== undefined && since === undefined) facts.push(`${attempt?.ended_ms != null ? "Ran for" : "Running for"} ${duration(ran)}`);

  if (view.error) return <ErrorPage error={view.error} what="run" name={run} on={{ label: "See all runs", to: "/" }} />;
  if (!view.data)
    return (
      <>
        <NotUpdating late={view.late} />
        <Loading />
      </>
    );
  const v = view.data;
  if (!s) return <ErrorPage what="step" name={name} on={{ label: "See the run", to: runAddress(v) }} />;
  const from = s.reused_from && { run_id: s.reused_from, number: v.numbers?.[s.reused_from] };
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[
          { label: "Runs", to: "/" },
          { label: <Mono>{runName(v)}</Mono>, to: runAddress(v) },
          { label: s.group },
        ]}
        title={<span className="font-mono">{name}</span>}
        tab={`${name} · ${runName(v)}`}
        badge={
          <span data-field="step-state">
            <Badge tone={toneOf(s.state)}>{stateWord(s.state)}</Badge>
          </span>
        }
        facts={facts}
      />
      <NotUpdating late={view.late} />
      <Card title="What happened">
        <div data-field="task">
          <StepDetail run={run} numbers={v.numbers} s={s} now={now} named={false} logLink={false} state={false} />
        </div>
      </Card>
      {s.state === "queued" ? (
        <Card>
          <p className="text-muted">
            It is waiting for a machine to run on, so it has no log yet. On AWS, a worker machine can take a few minutes to start.
          </p>
        </Card>
      ) : attempt ? (
        <>
          <Card title="Log" flush>
            <LogView run={run} step={name} attempt={attempt.id} follow={running} />
          </Card>
          <Card title="Memory and CPU">{readings.data ? <UsageChart data={readings.data} /> : <Loading />}</Card>
        </>
      ) : (
        <Card>
          <p className="text-muted">
            {s.state === "reused" && from ? (
              <>
                This step was reused from{" "}
                <Link to={`${runAddress(from)}/steps/${stepPath(name)}`} className="font-mono text-link">
                  {runName(from)}
                </Link>
                , so its log is in that run.
              </>
            ) : s.state === "reused" ? (
              "This step was reused from an earlier run, so it has no log in this run."
            ) : s.state === "skipped" ? (
              "This step was skipped, so it has no log."
            ) : (
              "This step has not started."
            )}
          </p>
        </Card>
      )}
    </section>
  );
}

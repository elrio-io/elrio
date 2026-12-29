// Stopping a run, on its page (ARCHITECTURE.md §15.2): a button, then a
// question, because the work of the steps it is running is lost.
import { useState } from "react";
import { stopRun } from "../api/client";
import { Problem } from "./common";
import { Banner } from "./ui/Banner";
import { Button } from "./ui/Button";

export function StopRun({ run, name, started, onStopped }: { run: string; name: string; started: boolean; onStopped: () => void }) {
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const stop = async () => {
    setBusy(true);
    setError(undefined);
    try {
      await stopRun(run);
      setAsking(false);
      onStopped();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  if (!asking)
    return (
      <div>
        <Button onClick={() => setAsking(true)}>Stop this run</Button>
      </div>
    );
  return (
    <Banner tone="warn" title={`Stop ${name}?`}>
      <div data-field="stop-run" className="grid gap-3 border-t border-warn-line px-4 py-3">
        <p className="max-w-prose">
          {started
            ? "The steps it is running are cut short, and no more start. What it has finished is kept, so it can be resumed later."
            : "It has not started, and then never does."}
        </p>
        <div className="flex flex-wrap gap-2">
          <Button variant="primary" disabled={busy} onClick={() => void stop()}>
            Stop the run
          </Button>
          <Button variant="quiet" disabled={busy} onClick={() => setAsking(false)}>
            Let it go on
          </Button>
        </div>
        {error && <Problem error={error} />}
      </div>
    </Banner>
  );
}

// Cleaning up a run, on its page (ARCHITECTURE.md §16.9): what it would
// delete first, by step, because nobody can undo it from here.
import { useState } from "react";
import { cleanUpRun, getCleanup } from "../api/client";
import { useFetch } from "../api/useFetch";
import { bytes, files } from "../lib/format";
import { Loading, Mono, Problem } from "./common";
import { Banner } from "./ui/Banner";
import { Button } from "./ui/Button";

export function CleanUpRun({
  run,
  name,
  onCleaned,
  onClose,
}: {
  run: string;
  name: string;
  onCleaned: () => void;
  /** The question is over, whatever the answer was. */
  onClose: () => void;
}) {
  const preview = useFetch(`cleanup:${run}`, (signal) => getCleanup(run, signal));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const cleanUp = async () => {
    setBusy(true);
    setError(undefined);
    try {
      await cleanUpRun(run);
      onClose();
      onCleaned();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  const p = preview.data;
  return (
    <Banner tone="warn" title={`Clean up ${name}?`}>
      <div data-field="clean-up-run" className="grid gap-3 border-t border-warn-line px-4 py-3">
        {preview.error && <Problem error={preview.error} />}
        {!p && !preview.error && <Loading />}
        {p && (
          <>
            <p className="max-w-prose">
              This deletes the files that the steps made for each other: {files(p.files)}, {bytes(p.bytes)}. The run's results, history and logs stay. A later run that
              reuses this one runs these steps again.
            </p>
            <ul className="grid max-h-box gap-0.5 overflow-y-auto">
              {p.parts.map((part) => (
                <li key={`${part.step}.${part.output}`} data-cleans={`${part.step}.${part.output}`}>
                  <Mono>{part.output}</Mono> of <Mono>{part.step}</Mono>{" "}
                  <span className="text-muted">
                    {files(part.files)}, {bytes(part.bytes)}
                    {part.folder && ", a whole folder"}
                  </span>
                </li>
              ))}
              {p.input_files > 0 && (
                <li>
                  Its copies of its inputs{" "}
                  <span className="text-muted">
                    {files(p.input_files)}, {bytes(p.input_bytes)}
                  </span>
                </li>
              )}
            </ul>
            {p.parts.some((part) => part.folder) && (
              <p className="max-w-prose">A folder goes as a whole, with any file in it that no step read. To keep one, its pipeline marks it as a result.</p>
            )}
            {p.frees_bytes < p.bytes && <p>That frees {bytes(p.frees_bytes)}: other runs or elrio's imported files share the rest.</p>}
            <p className="max-w-prose">
              {p.in_s3
                ? "On an install on AWS, whoever runs it can get a deleted file back for 7 days."
                : "The files are deleted from elrio's computer at once, and can't be got back."}
            </p>
          </>
        )}
        <div className="flex flex-wrap gap-2">
          <Button variant="primary" disabled={busy || !p} onClick={() => void cleanUp()}>
            Delete these files
          </Button>
          <Button variant="quiet" disabled={busy} onClick={onClose}>
            Keep them
          </Button>
        </div>
        {error && <Problem error={error} />}
      </div>
    </Banner>
  );
}

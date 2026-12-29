// Says that a page shows no answer yet, or an older one, because none arrives.
import { ApiError } from "../api/client";
import type { Late } from "../api/useFetch";
import { when } from "../lib/format";
import { Banner } from "./ui/Banner";

export function NotUpdating({ late }: { late: Late | undefined }) {
  if (!late) return null;
  if (late.since === undefined) {
    return (
      <div data-field="not-updating">
        <Banner tone="warn" title="The server has not answered yet">
          <p className="border-t border-warn-line px-4 py-2">The page keeps trying. This does not mean that a run has stopped.</p>
        </Banner>
      </div>
    );
  }
  const why = late.error instanceof ApiError ? `The server says: ${late.error.message}.` : late.error ? "The server cannot be reached." : "The server is slow to answer.";
  return (
    <div data-field="not-updating">
      <Banner tone="warn" title="This page is not updating">
        <p className="border-t border-warn-line px-4 py-2">
          It shows what was true on {when(late.since)}. {why} The page keeps trying. This does not mean that a run has stopped.
        </p>
      </Banner>
    </div>
  );
}

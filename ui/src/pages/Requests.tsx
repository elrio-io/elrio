// Agents' requests on a server with logins, waiting ones first, each with
// Approve and Decline for a person whose role may do what it asks
// (ARCHITECTURE.md §19). The link an agent gives,
// /requests?request=<id>, shows that request first. The page updates by
// itself, but no row moves while it is read, or a click on its way to one
// Approve would land on another: a request that arrives waits behind a
// button, and one that is answered keeps the space it had.
import { useEffect, useRef, useState } from "react";
import { useSearchParams } from "react-router";
import { answerRequest, getPermissions, isAnothers, listAccounts, listRequests, mayAnswer, type Account, type Permissions, type RequestView } from "../api/client";
import { useFetch, useInterval } from "../api/useFetch";
import { Loading, Problem } from "../components/common";
import { NotUpdating } from "../components/NotUpdating";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { day, who } from "../lib/format";

/** What a request asks, in words: its summary while it waits, otherwise
 * what the history keeps. */
function asks(r: RequestView): string {
  if (r.summary) return r.summary;
  if (r.about) return `asks to ${r.about}`;
  if (r.pipeline) return `asks to start ${r.pipeline}`;
  return "asks";
}

function stateWords(r: RequestView, accounts: Account[]): string {
  const by = who(r.answered_by, accounts);
  switch (r.state) {
    case "waiting":
      return "Waiting";
    case "approved":
      return by ? `Approved by ${by}` : "Approved";
    case "declined":
      return by ? `Declined by ${by}` : "Declined";
    case "allowed":
      return "Allowed by the rules";
    case "refused":
      return "Refused by the rules";
    case "lapsed":
      return "Lapsed: nobody answered within 7 days";
  }
}

function State({ r, names }: { r: RequestView; names: Account[] }) {
  return (
    <span data-field="request-state">
      <Badge tone={r.state === "waiting" ? "run" : r.state === "approved" || r.state === "allowed" ? "ok" : r.state === "lapsed" ? "wait" : "bad"}>
        {stateWords(r, names)}
      </Badge>
    </span>
  );
}

function Answer({ r, permissions, onAnswered }: { r: RequestView; permissions: Permissions | undefined; onAnswered: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  if (isAnothers(r, permissions)) {
    return <p className="text-sm text-muted">Only the person whose command line asked may approve this</p>;
  }
  if (!mayAnswer(r, permissions)) {
    return (
      <p className="text-sm text-muted">
        {r.needs === "admin" ? "Only an admin may answer this" : `Only someone with the role ${r.needs} or admin may answer this`}
      </p>
    );
  }
  const answer = async (approved: boolean) => {
    setBusy(true);
    setError(undefined);
    try {
      await answerRequest(r.request, approved);
      onAnswered();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="grid gap-1">
      <div className="flex gap-2">
        <Button variant="primary" disabled={busy} onClick={() => void answer(true)}>
          Approve
        </Button>
        <Button variant="quiet" disabled={busy} onClick={() => void answer(false)}>
          Decline
        </Button>
      </div>
      {error && <Problem error={error} />}
    </div>
  );
}

export function Requests() {
  const requests = useFetch("requests", (signal) => listRequests(signal));
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  useInterval(requests.poll, 5_000, true);
  const all = requests.data ?? [];
  const [params] = useSearchParams();
  const chosen = params.get("request");
  // The linked request first, then waiting ones, then newest first, as the
  // server sends them.
  const first = (r: RequestView) => (r.request === chosen ? 0 : r.state === "waiting" ? 1 : 2);
  // The requests on screen as they were then, in that order, kept until the
  // person asks for the new ones.
  const [shown, setShown] = useState<{ chosen: string | null; rows: RequestView[] }>();
  const show = () => setShown({ chosen, rows: [...all].sort((a, b) => first(a) - first(b)) });
  if (requests.data && (!shown || shown.chosen !== chosen || (shown.rows.length === 0 && all.length > 0))) show();
  const byId = new Map(all.map((r) => [r.request, r]));
  const rows = (shown?.rows ?? []).map((then) => ({ then, r: byId.get(then.request) ?? then }));
  const fresh = all.filter((r) => !shown?.rows.some((s) => s.request === r.request)).length;
  const chosenRow = useRef<HTMLLIElement>(null);
  const loaded = requests.data !== undefined;
  // Names and roles that came later would move the rows too.
  const ready = loaded && (accounts.data ?? accounts.error) !== undefined && (permissions.data ?? permissions.error) !== undefined;
  useEffect(() => {
    if (ready) chosenRow.current?.scrollIntoView({ block: "nearest" });
  }, [ready, chosen]);
  const waiting = all.filter((r) => r.state === "waiting").length;
  const names = accounts.data ?? [];
  return (
    <section className="grid gap-4">
      <PageHeader title="Requests" facts={requests.data ? [`${waiting} waiting for a person`] : []} />
      <p className="max-w-prose text-ink-2">
        What agents, and people's command lines, asked to do that needs a person's click. An agent can never answer, even with its person's key.
      </p>
      {!ready && <NotUpdating late={requests.late} />}
      {requests.error && <Problem error={requests.error} />}
      {!ready && !requests.error && <Loading />}
      {ready && (
        <Card
          title="Requests"
          flush
          actions={
            // Its space is there without it, so that it moves nothing.
            <Button onClick={show} className={fresh === 0 ? "invisible" : undefined}>
              Show {fresh} new {fresh === 1 ? "request" : "requests"}
            </Button>
          }
        >
          {rows.length === 0 && <p className="p-4 text-muted">No requests yet.</p>}
          <ul className="divide-y divide-line">
            {rows.map(({ then, r }) => (
              <li
                key={r.request}
                data-request={r.request}
                data-chosen={r.request === chosen ? "true" : undefined}
                ref={r.request === chosen ? chosenRow : undefined}
                className={`grid gap-2 p-4 ${r.request === chosen ? "bg-subtle" : ""}`}
              >
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                  <span className="font-semibold text-ink">{who(r.by, names)}</span>
                  {r.state === then.state ? (
                    <State r={r} names={names} />
                  ) : (
                    <span aria-hidden="true" className="invisible">
                      <Badge tone="run">{stateWords(then, names)}</Badge>
                    </span>
                  )}
                  <span className="text-xs text-muted">{day(r.asked_ms)}</span>
                </div>
                <p className="text-ink-2">{asks(then)}</p>
                {then.state === "waiting" && (
                  <div data-field="answer" className="flex min-h-10 items-center">
                    {r.state === "waiting" ? (
                      <Answer r={r} permissions={permissions.data} onAnswered={requests.reload} />
                    ) : (
                      <State r={r} names={names} />
                    )}
                  </div>
                )}
              </li>
            ))}
          </ul>
        </Card>
      )}
      {/* Below the list: above, it would move the rows as it came and went. */}
      {ready && <NotUpdating late={requests.late} />}
    </section>
  );
}

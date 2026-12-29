// Agents' requests on a server with logins, waiting ones first, each with
// Approve and Decline for a person whose role may do what it asks
// (ARCHITECTURE.md §19). The link an agent gives,
// /requests?request=<id>, shows that request first.
import { useEffect, useRef, useState } from "react";
import { useSearchParams } from "react-router";
import { allowed, answerRequest, getPermissions, listAccounts, listRequests, type Account, type Permissions, type RequestView } from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Problem } from "../components/common";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { who } from "../lib/format";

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

function Answer({ r, permissions, onAnswered }: { r: RequestView; permissions: Permissions | undefined; onAnswered: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  if (r.by.type === "account" && r.by.account !== permissions?.account?.number) {
    return <p className="text-sm text-muted">Only the person whose command line asked may approve this</p>;
  }
  if (!r.actions.every((a) => allowed(permissions, a))) {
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
  const all = requests.data ?? [];
  const [params] = useSearchParams();
  const chosen = params.get("request");
  // The linked request first, then waiting ones, then newest first, as the
  // server sends them.
  const first = (r: RequestView) => (r.request === chosen ? 0 : r.state === "waiting" ? 1 : 2);
  const sorted = [...all].sort((a, b) => first(a) - first(b));
  const chosenRow = useRef<HTMLLIElement>(null);
  const loaded = requests.data !== undefined;
  useEffect(() => {
    if (loaded) chosenRow.current?.scrollIntoView({ block: "nearest" });
  }, [loaded, chosen]);
  const waiting = all.filter((r) => r.state === "waiting").length;
  const names = accounts.data ?? [];
  return (
    <section className="grid gap-4">
      <PageHeader title="Requests" facts={requests.data ? [`${waiting} waiting for a person`] : []} />
      <p className="max-w-prose text-ink-2">
        What agents, and people's command lines, asked to do that needs a person's click. An agent can never answer, even with its person's key.
      </p>
      {requests.error && <Problem error={requests.error} />}
      {!requests.data && !requests.error && <Loading />}
      {requests.data && (
        <Card title="Requests" flush>
          {sorted.length === 0 && <p className="p-4 text-muted">No requests yet.</p>}
          <ul className="divide-y divide-line">
            {sorted.map((r) => (
              <li
                key={r.request}
                data-request={r.request}
                data-chosen={r.request === chosen ? "true" : undefined}
                ref={r.request === chosen ? chosenRow : undefined}
                className={`grid gap-2 p-4 ${r.request === chosen ? "bg-subtle" : ""}`}
              >
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                  <span className="font-semibold text-ink">{who(r.by, names)}</span>
                  <span data-field="request-state">
                    <Badge tone={r.state === "waiting" ? "run" : r.state === "approved" || r.state === "allowed" ? "ok" : r.state === "lapsed" ? "wait" : "bad"}>
                      {stateWords(r, names)}
                    </Badge>
                  </span>
                  <span className="text-xs text-muted">{new Date(r.asked_ms).toLocaleString("en-GB")}</span>
                </div>
                <p className="text-ink-2">{asks(r)}</p>
                {r.state === "waiting" && <Answer r={r} permissions={permissions.data} onAnswered={requests.reload} />}
              </li>
            ))}
          </ul>
        </Card>
      )}
    </section>
  );
}

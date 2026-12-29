// A person's agents on a server with logins: making a key for an agent,
// shown once with the line to paste into the agent's settings, and
// cancelling keys (ARCHITECTURE.md §19).
import { useState, type FormEvent } from "react";
import { cancelKey, getPermissions, listKeys, makeKey, type AgentKey, type MadeKey } from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { AskFirst } from "../components/ui/AskFirst";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ScrollTable } from "../components/ui/ScrollTable";
import { day } from "../lib/format";

function MakeKey({ onMade, onCancel }: { onMade: (key: MadeKey) => void; onCancel: () => void }) {
  const [agent, setAgent] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    try {
      onMade(await makeKey(agent.trim()));
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
      setBusy(false);
    }
  };
  return (
    <Card title="Connect an agent">
      <form onSubmit={(e) => void submit(e)} className="grid gap-3 p-4">
        <Field id="agent-name" label="Agent's name" hint="Such as claude-code. The history says it acts for you.">
          <input id="agent-name" autoFocus className={inputClass} value={agent} required maxLength={60} onChange={(e) => setAgent(e.target.value)} />
        </Field>
        <div className="flex flex-wrap items-center gap-3">
          <Button variant="primary" type="submit" disabled={busy || agent.trim() === ""}>
            Make a key
          </Button>
          <Button onClick={onCancel} disabled={busy}>
            Cancel
          </Button>
          {error && <Problem error={error} />}
        </div>
        <p className="text-xs text-muted">
          Or, on the computer the agent runs on: <Mono>elrio login {window.location.origin} --agent claude-code</Mono>. It asks you here to
          allow it, and keeps the key for elrio mcp, with nothing to copy.
        </p>
      </form>
    </Card>
  );
}

/** A key just made, shown this once. */
function NewKey({ made }: { made: MadeKey }) {
  const setup = `claude mcp add elrio --env ELRIO_KEY=${made.token} -- elrio mcp --api ${window.location.origin}`;
  return (
    <div data-field="new-key" className="grid gap-2 rounded-md border border-line bg-subtle p-3">
      <p className="text-ink-2">
        The key for <span className="font-semibold text-ink">{made.key.agent}</span>. It is shown only now: copy it into the agent's settings. For
        Claude Code, run:
      </p>
      <pre className="overflow-x-auto font-mono text-xs whitespace-pre-wrap break-all">{setup}</pre>
      <p className="text-xs text-muted">
        The key itself is <Mono>{made.token}</Mono>. Other agents take it as the environment variable ELRIO_KEY, with elrio mcp.
      </p>
    </div>
  );
}

function Cancel({ k, onCancelled }: { k: AgentKey; onCancelled: () => void }) {
  const [asking, setAsking] = useState(false);
  const what = k.as_person ? "Your command line" : `The agent ${k.agent}`;
  return (
    <>
      <Button variant="quiet" onClick={() => setAsking(true)}>
        {k.as_person ? "Sign the command line out" : `Cancel ${k.agent}'s key`}
      </Button>
      {asking && (
        <AskFirst
          title={k.as_person ? "Sign the command line out?" : `Cancel ${k.agent}'s key?`}
          yes={k.as_person ? "Sign it out" : "Cancel the key"}
          act={() => cancelKey(k.id).then(onCancelled)}
          onClose={() => setAsking(false)}
        >
          <p>{`The key stops working at once. ${what} needs a new one to reach this server again.`}</p>
        </AskFirst>
      )}
    </>
  );
}

export function Agents() {
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const loggedIn = !!permissions.data?.account;
  // Keys are for a server with logins; without them, there are none to ask for.
  const keys = useFetch(loggedIn ? "keys" : "no-keys", (signal) => (loggedIn ? listKeys(signal) : Promise.resolve([])));
  const adding = useAdding();
  const [made, setMade] = useState<MadeKey>();
  const all = keys.data ?? [];
  if (permissions.data && !loggedIn) {
    return (
      <section className="grid gap-4">
        <PageHeader title="Agents" facts={[]} />
        <p className="max-w-prose text-ink-2">
          This elrio serve has no logins, so agents need no key: they connect with elrio mcp, and a person approves what they ask with elrio approve.
        </p>
      </section>
    );
  }
  return (
    <section className="grid gap-4">
      <PageHeader
        title="Agents"
        facts={keys.data ? [`${all.length} ${all.length === 1 ? "agent acts" : "agents act"} for you`] : []}
        actions={loggedIn && <AddButton adding={adding}>Connect an agent</AddButton>}
      />
      <p className="max-w-prose text-ink-2">
        An agent, such as Claude Code, reaches this server with its own key, which acts for you. It never does more than your role allows, and
        what it asks a person to approve waits on Requests. A key lasts 30 days.
      </p>
      {adding.open && (
        <MakeKey
          onMade={(key) => {
            setMade(key);
            adding.stop();
            keys.reload();
          }}
          onCancel={adding.stop}
        />
      )}
      {made && <NewKey made={made} />}
      {keys.error && <Problem error={keys.error} />}
      {!keys.data && !keys.error && <Loading />}
      {keys.data && (
        <Card title="Your agents" flush>
          <ScrollTable
            label="Your agents"
            height="none"
            rows={all}
            rowKey={(k) => k.id}
            rowProps={(k) => ({ "data-key-agent": k.agent })}
            empty="No agents yet."
            columns={[
              {
                key: "agent",
                label: "Agent",
                narrow: "title",
                width: 1.6,
                cell: (k) =>
                  k.as_person ? (
                    <span className="font-semibold text-ink">Your command line, signed in as you</span>
                  ) : (
                    <span className="font-semibold text-ink">{k.agent}</span>
                  ),
              },
              { key: "made", label: "Key made", width: 1.4, cell: (k) => day(k.created_ms) },
              {
                key: "ends",
                label: "Ends",
                width: 1.2,
                cell: (k) => (
                  <span data-field="key-ends" className={k.expires_ms <= Date.now() ? "text-warn-ink" : undefined}>
                    {k.expires_ms <= Date.now() ? "Ended " : ""}
                    {new Date(k.expires_ms).toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric" })}
                  </span>
                ),
              },
              { key: "cancel", label: "", width: 1.4, cell: (k) => <Cancel k={k} onCancelled={keys.reload} /> },
            ]}
          />
        </Card>
      )}
    </section>
  );
}

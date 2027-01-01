// The page `elrio login <address> [--agent <name>]` opens: the person allows
// a key for an agent on their laptop, or for their own command line, and
// the browser takes a code back to the laptop, which collects the key
// (ARCHITECTURE.md §19).
import { useState } from "react";
import { useSearchParams } from "react-router";
import { getPermissions, handOffKey } from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Problem } from "../components/common";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";

/** The laptop's own address for the answer: always this computer, never
 * another site, whatever the link says. */
function laptopAt(port: string, answer: Record<string, string>): string | undefined {
  const n = Number(port);
  if (!Number.isInteger(n) || n < 1024 || n > 65535) return undefined;
  return `http://127.0.0.1:${n}/done?${new URLSearchParams(answer).toString()}`;
}

export function ConnectAgent() {
  const [params] = useSearchParams();
  // `as=person`: the person's own command line, which acts as them.
  const asPerson = params.get("as") === "person";
  const agent = asPerson ? "command-line" : (params.get("agent") ?? "");
  const state = params.get("state") ?? "";
  const challenge = params.get("challenge") ?? "";
  const port = params.get("port") ?? "";
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const cancelled = laptopAt(port, { error: "cancelled", state });
  const person = permissions.data?.account;

  const allow = async () => {
    setBusy(true);
    setError(undefined);
    try {
      const { code, front } = await handOffKey(agent, challenge, asPerson);
      // Where a load balancer checks sign-ins too, the laptop signs in there next.
      const to = laptopAt(port, { code, state, ...(front ?? {}) });
      if (to) window.location.assign(to);
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
      setBusy(false);
    }
  };

  let body;
  if (!agent || !state || !challenge || !cancelled) {
    body = <p className="text-ink-2">This link is incomplete. Run elrio login on your computer again.</p>;
  } else if (permissions.error) {
    body = <Problem error={permissions.error} />;
  } else if (!permissions.data) {
    body = <Loading />;
  } else if (!person) {
    body = <p className="text-ink-2">This elrio serve has no logins, so agents need no key: they connect with elrio mcp.</p>;
  } else {
    body = (
      <div data-field="connect-agent" className="grid gap-3">
        {asPerson ? (
          <p className="text-ink-2">
            elrio on your computer asks to sign its <span className="font-semibold text-ink">command line</span> in as you, {person.name}. For 30
            days, commands you type there can see what you see. A pipeline version they add waits for you to approve it here, and everything else is
            done on these pages.
          </p>
        ) : (
          <p className="text-ink-2">
            elrio on your computer asks for a key for the agent <span className="font-semibold text-ink">{agent}</span>. It acts for you,{" "}
            {person.name}: it never does more than your role allows, and what it asks to start waits for a person to approve.
          </p>
        )}
        <p className="text-ink-2">Allow it only if you just ran elrio login on this computer. You can cancel the key on the Agents page at any time.</p>
        <div className="flex flex-wrap items-center gap-3">
          <Button variant="primary" disabled={busy} onClick={() => void allow()}>
            Allow
          </Button>
          <Button variant="quiet" disabled={busy} onClick={() => window.location.assign(cancelled)}>
            Cancel
          </Button>
          {error && <Problem error={error} />}
        </div>
      </div>
    );
  }
  return (
    <section className="grid gap-4">
      <PageHeader title={asPerson ? "Sign in your command line" : "Connect an agent"} facts={[]} />
      <Card title="On this computer">
        <div className="p-4">{body}</div>
      </Card>
    </section>
  );
}

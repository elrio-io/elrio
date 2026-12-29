// Every account that may log in to a server with logins, with its role, and,
// for an admin, adding accounts, changing or removing them, and letting in
// the company's whole directory (ARCHITECTURE.md §19).
import { useState, type FormEvent } from "react";
import {
  addAccount,
  allowed,
  closeDirectory,
  getDirectory,
  getPermissions,
  listAccounts,
  openDirectory,
  removeAccount,
  sendInvite,
  setAccountRole,
  type Account,
  type Role,
} from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { AskFirst, type Question } from "../components/ui/AskFirst";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ScrollTable } from "../components/ui/ScrollTable";

const ROLES: { role: Role; label: string }[] = [
  { role: "member", label: "Member: looks only" },
  { role: "launch", label: "Launch: also starts runs and organises analyses" },
  { role: "admin", label: "Admin: everything" },
];

const ROLE_WORDS: Record<Role, string> = { member: "a member", launch: "someone who starts runs", admin: "an admin" };

function AddAccount({ onAdded, onCancel }: { onAdded: (account: Account) => void; onCancel: () => void }) {
  const [email, setEmail] = useState("");
  const [name, setName] = useState("");
  const [role, setRole] = useState<Role>("member");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    try {
      onAdded(await addAccount(email.trim(), name.trim(), role));
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
      setBusy(false);
    }
  };
  return (
    <Card title="Add an account">
      <form onSubmit={(e) => void submit(e)} className="grid gap-3 p-4 sm:grid-cols-3">
        <Field id="account-name" label="Name" hint="As the pages and the history show it.">
          <input id="account-name" autoFocus className={inputClass} value={name} required maxLength={100} onChange={(e) => setName(e.target.value)} />
        </Field>
        <Field id="account-email" label="Email" hint="The one they log in with.">
          <input id="account-email" type="email" className={inputClass} value={email} required onChange={(e) => setEmail(e.target.value)} />
        </Field>
        <Field id="account-role" label="Role" hint="Can be changed later.">
          <select id="account-role" className={inputClass} value={role} onChange={(e) => setRole(e.target.value as Role)}>
            {ROLES.map((r) => (
              <option key={r.role} value={r.role}>
                {r.label}
              </option>
            ))}
          </select>
        </Field>
        <div className="flex flex-wrap items-center gap-3 sm:col-span-3">
          <Button variant="primary" type="submit" disabled={busy || email.trim() === "" || name.trim() === ""}>
            Add the account
          </Button>
          <Button onClick={onCancel} disabled={busy}>
            Cancel
          </Button>
          {error && <Problem error={error} />}
        </div>
      </form>
    </Card>
  );
}

/** Whom the directory switch lets in, and, for an admin, the switch. */
function DirectorySwitch({ manage, onChanged }: { manage: boolean; onChanged: () => void }) {
  const directory = useFetch("directory", (signal) => getDirectory(signal));
  const [domain, setDomain] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const act = async (what: () => Promise<unknown>) => {
    setBusy(true);
    setError(undefined);
    try {
      await what();
      setDomain("");
      directory.reload();
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  const open = directory.data?.domain;
  return (
    <Card title="Your company's directory">
      <div data-field="directory" className="grid gap-3 p-4">
        {directory.error && <Problem error={directory.error} />}
        {directory.data && (
          <p className="text-ink-2">
            {open
              ? `Anyone the sign-in service vouches for at ${open} may log in, and joins as a member.`
              : "Only people added here may log in."}
          </p>
        )}
        {manage && directory.data && open && (
          <div>
            <Button variant="quiet" disabled={busy} onClick={() => void act(() => closeDirectory())}>
              Stop letting in new people
            </Button>
          </div>
        )}
        {manage && directory.data && !open && (
          <form
            className="flex flex-wrap items-end gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              void act(() => openDirectory(domain.trim()));
            }}
          >
            <Field id="directory-domain" label="Company domain" hint="Such as example.com. With Google, only accounts your company manages.">
              <input id="directory-domain" className={inputClass} value={domain} required onChange={(e) => setDomain(e.target.value)} />
            </Field>
            <Button variant="primary" type="submit" disabled={busy || domain.trim() === ""}>
              Let in anyone at this domain
            </Button>
          </form>
        )}
        {error && <Problem error={error} />}
      </div>
    </Card>
  );
}

/** An account's role, changeable by an admin, Remove, and, where the
 * server emails invites, sending the invite again. */
function Manage({ p, invites, onChanged }: { p: Account; invites: boolean; onChanged: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const [sent, setSent] = useState(false);
  const [asking, setAsking] = useState<Question>();
  const act = async (what: () => Promise<unknown>) => {
    setBusy(true);
    setError(undefined);
    setSent(false);
    try {
      await what();
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="grid gap-1">
      <div className="flex flex-wrap items-center gap-2">
        <label className="sr-only" htmlFor={`role-${p.number}`}>
          Role of {p.name}
        </label>
        <select
          id={`role-${p.number}`}
          className={inputClass}
          value={p.role}
          disabled={busy}
          onChange={(e) => {
            const role = e.target.value as Role;
            const does = ROLES.find((r) => r.role === role)?.label.split(": ")[1];
            setAsking({
              title: `Make ${p.name} ${ROLE_WORDS[role]}?`,
              children: <p>{`Their role is ${p.role} now. As ${role}, what they may do: ${does}.`}</p>,
              yes: "Change the role",
              act: () => setAccountRole(p.number, role).then(onChanged),
            });
          }}
        >
          {ROLES.map((r) => (
            <option key={r.role} value={r.role}>
              {r.role}
            </option>
          ))}
        </select>
        <Button
          variant="quiet"
          disabled={busy}
          onClick={() =>
            setAsking({
              title: `Remove ${p.name}?`,
              children: <p>{`${p.name} (${p.email}) can no longer log in, and their agents' keys stop working. What they did stays in the history.`}</p>,
              yes: "Remove the account",
              act: () => removeAccount(p.number).then(onChanged),
            })
          }
        >
          Remove {p.name}
        </Button>
        {invites && (
          <Button variant="quiet" disabled={busy} onClick={() => void act(() => sendInvite(p.number).then(() => setSent(true)))}>
            Send {p.name}'s invite again
          </Button>
        )}
      </div>
      {asking && <AskFirst {...asking} onClose={() => setAsking(undefined)} />}
      {sent && (
        <p data-field="invite-sent" className="text-sm text-ink-2">
          Sent, with a new first password that lasts 7 days.
        </p>
      )}
      {error && <Problem error={error} />}
    </div>
  );
}

export function Accounts() {
  const accounts = useFetch("accounts", (signal) => listAccounts(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const manage = allowed(permissions.data, "manage-accounts");
  const adding = useAdding();
  const [added, setAdded] = useState<string>();
  const all = accounts.data ?? [];
  const current = all.filter((p) => !p.removed);
  return (
    <section className="grid gap-4">
      <PageHeader
        title="Accounts"
        facts={accounts.data ? [`${current.length} ${current.length === 1 ? "account" : "accounts"} may log in`] : []}
        actions={manage && <AddButton adding={adding}>Add an account</AddButton>}
      />
      {manage && adding.open && (
        <AddAccount
          onAdded={(p) => {
            setAdded(`Added ${p.name}. They can now log in with ${p.email}.`);
            adding.stop();
            accounts.reload();
          }}
          onCancel={adding.stop}
        />
      )}
      {added && !adding.open && (
        <p data-field="account-added" role="status" className="text-ink-2">
          {added}
        </p>
      )}
      {accounts.error && <Problem error={accounts.error} />}
      {!accounts.data && !accounts.error && <Loading />}
      {accounts.data && (
        <Card title="Who may log in" flush>
          <ScrollTable
            label="Accounts"
            height="none"
            rows={all}
            rowKey={(p) => String(p.number)}
            rowProps={(p) => ({ "data-account": p.email })}
            empty="Nobody yet."
            columns={[
              { key: "name", label: "Name", narrow: "title", width: 1.6, cell: (p) => <span className="font-semibold text-ink">{p.name}</span> },
              { key: "email", label: "Email", narrow: "whole", width: 2, cell: (p) => <Mono>{p.email}</Mono> },
              {
                key: "role",
                label: "Role",
                narrow: "whole",
                width: manage ? 2.6 : 1,
                cell: (p) =>
                  p.removed ? (
                    <Badge tone="wait">Removed</Badge>
                  ) : manage ? (
                    <Manage p={p} invites={permissions.data?.invites ?? false} onChanged={accounts.reload} />
                  ) : (
                    <span data-field="role">{p.role}</span>
                  ),
              },
            ]}
          />
        </Card>
      )}
      {permissions.data && !manage && (
        <p className="text-sm text-muted">Only an admin adds accounts, changes their role or removes them.</p>
      )}
      {permissions.data?.account && <DirectorySwitch manage={manage} onChanged={accounts.reload} />}
    </section>
  );
}

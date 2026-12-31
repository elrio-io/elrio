// The sidebar and the page beside it. On a phone the sidebar becomes a
// menu button above the page. On a server with logins, the sidebar names
// who is logged in, with a Sign out button (ARCHITECTURE.md §19), and counts
// the requests that wait for this person's answer.
import { useEffect, useState, type ReactNode } from "react";
import { Link, NavLink, useLocation } from "react-router";
import { allowed, ANSWERED, getPermissions, listRequestsQuietly, mayAnswer, signOut, type Account, type Permissions } from "../../api/client";
import { useFetch, useInterval } from "../../api/useFetch";
import { cx } from "../../lib/cx";

interface MenuLink {
  to: string;
  label: string;
  /** Other pages that belong to it. */
  also?: string[];
  icon: ReactNode;
}

const RUNS: MenuLink = {
  to: "/",
  label: "Runs",
  also: ["/runs", "/files"],
  icon: <path d="M2 4h12M2 8h12M2 12h8" />,
};

/** An image is only ever built for a pipeline's steps. */
const PIPELINES: MenuLink = {
  to: "/pipelines",
  label: "Pipelines",
  also: ["/builds"],
  icon: (
    <>
      <circle cx="4" cy="4" r="2" />
      <circle cx="12" cy="8" r="2" />
      <circle cx="4" cy="12" r="2" />
      <path d="M6 4.5l4 2.5M6 11.5l4-2.5" />
    </>
  ),
};

const PROJECTS: MenuLink = {
  to: "/projects",
  label: "Projects",
  also: ["/analyses"],
  icon: <path d="M2 5h4l1.5 1.5H14V13H2z" />,
};

/** Agents' requests, which a person answers. */
const REQUESTS: MenuLink = {
  to: "/requests",
  label: "Requests",
  icon: <path d="M3 8l3 3 7-7M3 13h10" />,
};

const ACCOUNTS: MenuLink = {
  to: "/accounts",
  label: "Accounts",
  icon: (
    <>
      <circle cx="6" cy="5" r="2.5" />
      <path d="M1.5 13.5c0-2.5 2-4 4.5-4s4.5 1.5 4.5 4M11 3a2.5 2.5 0 010 5M12.5 9.5c1.5.5 2.5 1.8 2.5 4" />
    </>
  ),
};

/** The keys of a person's own agents. */
const AGENTS: MenuLink = {
  to: "/agents",
  label: "Agents",
  icon: (
    <>
      <rect x="3" y="5" width="10" height="8" rx="2" />
      <path d="M8 2v3M6 9h.01M10 9h.01" />
    </>
  ),
};

/** What is opened every day, then, on a server with logins, what waits for an
 * answer and what is set once. Only an admin can change accounts. */
function sections(permissions: Permissions | undefined): { title?: string; links: MenuLink[] }[] {
  const main = [{ links: [RUNS, PIPELINES, PROJECTS] }];
  if (!permissions?.account) return main;
  return [...main, { links: [REQUESTS] }, { title: "Settings", links: [...(allowed(permissions, "manage-accounts") ? [ACCOUNTS] : []), AGENTS] }];
}

/** How many requests wait for this person, beside a link or a button. */
function Waiting({ n }: { n: number }) {
  if (n === 0) return null;
  return (
    <span data-field="requests-waiting" className="ml-auto rounded-full bg-run-soft px-1.5 text-xs font-semibold text-run-ink tabular-nums">
      {n}
      <span className="sr-only"> waiting for you</span>
    </span>
  );
}

function Nav({ onPick, permissions, waiting }: { onPick?: () => void; permissions: Permissions | undefined; waiting: number }) {
  const { pathname } = useLocation();
  const under = (part: string) => pathname === part || (part !== "/" && pathname.startsWith(`${part}/`));
  return (
    <div className="grid gap-4">
      {sections(permissions).map((s) => (
        <div key={s.links[0]?.to} className="grid gap-0.5">
          {s.title && <p className="px-2 pb-1 text-xs text-muted">{s.title}</p>}
          <ul aria-label={s.title} className="grid gap-0.5">
            {s.links.map((l) => {
              // The pages of one run, one project and so on belong to its list.
              const here = [l.to, ...(l.also ?? [])].some(under);
              return (
                <li key={l.to}>
                  <Link
                    to={l.to}
                    onClick={onPick}
                    aria-current={pathname === l.to ? "page" : here ? "true" : undefined}
                    className={cx("flex items-center gap-2 rounded-md px-2 py-1.5", here ? "bg-selected font-semibold text-selected-ink" : "text-ink-2 hover:bg-subtle")}
                  >
                    <svg aria-hidden="true" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5">
                      {l.icon}
                    </svg>
                    {l.label}
                    {l === REQUESTS && <Waiting n={waiting} />}
                  </Link>
                </li>
              );
            })}
          </ul>
        </div>
      ))}
    </div>
  );
}

function Logo() {
  return (
    <NavLink to="/" className="flex items-center gap-2 px-2 text-ink">
      <span aria-hidden="true" className="flex size-5 items-center justify-center rounded-md bg-accent text-xs font-bold text-on-accent">
        e
      </span>
      <span className="text-md font-semibold">elrio</span>
    </NavLink>
  );
}

/** Who is logged in, and Sign out; nothing on a server without logins. */
function Who({ account }: { account: Account | null | undefined }) {
  if (!account) return <p className="px-2 text-xs text-muted">elrio serve</p>;
  return (
    <div data-field="signed-in" className="grid gap-1 px-2">
      <p className="text-sm">
        <span data-field="signed-in-name" className="font-semibold text-ink">
          {account.name}
        </span>
        <span className="block text-xs text-muted">{account.role === "admin" ? "Admin" : `Role: ${account.role}`}</span>
      </p>
      <button type="button" onClick={() => void signOut()} className="justify-self-start text-xs text-link hover:underline">
        Sign out
      </button>
    </div>
  );
}

export function AppShell({ children }: { children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const account = permissions.data?.account;
  const known = !!account;
  const requests = useFetch(known ? "menu-requests" : "", (signal) => (known ? listRequestsQuietly(signal) : Promise.resolve([])));
  useInterval(
    () => {
      if (!document.hidden) requests.poll();
    },
    10_000,
    known,
  );
  useEffect(() => {
    window.addEventListener(ANSWERED, requests.reload);
    return () => window.removeEventListener(ANSWERED, requests.reload);
  }, [requests.reload]);
  const waiting = (requests.data ?? []).filter((r) => mayAnswer(r, permissions.data)).length;
  return (
    <div data-component="AppShell" className="flex min-h-screen flex-col bg-canvas text-ink md:h-screen md:flex-row md:overflow-hidden">
      <header className="flex items-center justify-between border-b border-line bg-surface px-3 py-2 md:hidden">
        <Logo />
        <button
          type="button"
          aria-expanded={open}
          aria-controls="menu"
          onClick={() => setOpen((o) => !o)}
          className="flex items-center gap-1.5 rounded-md border border-line-strong px-2 py-1 text-ink-2"
        >
          Menu
          <Waiting n={waiting} />
        </button>
      </header>
      {open && (
        <nav id="menu" aria-label="Main" className="border-b border-line bg-surface p-2 md:hidden">
          <Nav onPick={() => setOpen(false)} permissions={permissions.data} waiting={waiting} />
          <div className="mt-2 border-t border-line pt-2">
            <Who account={account} />
          </div>
        </nav>
      )}
      <nav aria-label="Main" className="hidden w-sidebar shrink-0 flex-col gap-4 border-r border-line bg-surface px-3 py-4 md:flex">
        <Logo />
        <Nav permissions={permissions.data} waiting={waiting} />
        <div className="mt-auto">
          <Who account={account} />
        </div>
      </nav>
      <main className="min-w-0 flex-1 px-4 md:overflow-y-auto md:px-7">
        {/* Space at the end inside the scrolling area, so a pinned footer has nothing under it. */}
        <div className="pb-5">{children}</div>
      </main>
    </div>
  );
}

// Small pieces the pages share.
import type { ReactNode } from "react";
import { stateTone } from "../lib/format";

export function State({ state, children }: { state: string; children: ReactNode }) {
  return <span className={`font-medium ${stateTone(state)}`}>{children}</span>;
}

export function Problem({ error }: { error: Error }) {
  return (
    <p role="alert" className="rounded border border-bad-line px-3 py-2 text-bad-ink">
      {error.message}
    </p>
  );
}

export function Loading() {
  return <p className="text-muted">Loading…</p>;
}

export function Mono({ children }: { children: ReactNode }) {
  return <code className="font-mono text-sm break-all">{children}</code>;
}

// Plain words for what the API reports.
import type { Actor, FailureReason, Account, MachineFault, PipelineRef, RunFailure, SourceFailure, StepState, Verdict } from "../api/types";

/** Who started or agreed to a run, in words. Without logins, elrio knows only
 * that it was a person and not an agent: it can't say "you", because several
 * people may share its database. */
export function who(a: Actor | null | undefined, accounts: Account[] = []): string | undefined {
  if (!a) return undefined;
  switch (a.type) {
    case "account":
      return accounts.find((p) => p.number === a.account)?.name ?? `account ${a.account}`;
    case "operator":
      return "a person";
    case "agent":
      if (a.for_account == null) return `agent ${a.name}`;
      return `${a.name}, acting for ${accounts.find((p) => p.number === a.for_account)?.name ?? `account ${a.for_account}`}`;
    case "prompt":
      return `a prompt in ${a.app}`;
    case "web_page":
      return "someone in the web UI";
  }
}

/** Who agreed to what an agent asked for, such as "approved by Sam Okafor". */
export function agreedBy(a: Actor | null | undefined, accounts: Account[] = []): string | undefined {
  // A prompt is a place, in an agent's app: elrio can't know who answered it.
  return a ? `${a.type === "prompt" ? "agreed in" : "approved by"} ${who(a, accounts)}` : undefined;
}

/** A run's pipeline, such as "rnaseq 1.0", or "rnaseq draft" for files
 * that are not a catalogue version (ARCHITECTURE.md §18). */
export function pipelineName(pv: PipelineRef | null | undefined, pipeline?: string | null): string {
  if (pv?.name) return pv.version ? `${pv.name} ${pv.version}` : `${pv.name} draft`;
  if (pipeline) return `${pipeline} draft`;
  if (pv?.source.type === "git") return "A pipeline from git";
  if (pv?.source.type === "local") return "A pipeline from a folder";
  return "Not from the catalogue";
}

export function duration(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 120) return `${s}s`;
  if (s < 7200) return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(s / 3600)}h ${String(Math.floor((s % 3600) / 60)).padStart(2, "0")}m`;
}

export function bytes(n: number): string {
  if (n >= 1 << 30) return `${(n / (1 << 30)).toFixed(1)} GiB`;
  if (n >= 1 << 20) return `${(n / (1 << 20)).toFixed(1)} MiB`;
  if (n >= 1 << 10) return `${(n / (1 << 10)).toFixed(1)} KiB`;
  return `${n} B`;
}

export function megabytes(mb: number): string {
  return `${mb.toLocaleString("en-GB")} MB`;
}

const DOING: Record<MachineFault["doing"], string> = {
  fetching_inputs: "fetching its inputs",
  running: "running it",
  saving_results: "saving its results",
};

/** What a machine could not do for a task, in the words of the engine's
 * `MachineFault`. */
function machineFault(f: MachineFault): string {
  return `${DOING[f.doing]}: ${f.message}`;
}

/** A machine that went away or failed while running a task, in the words of the
 * engine's `TaskHandedBack` (ARCHITECTURE.md §14.3). */
export function handBack(h: {
  notice?: { cloud: string; action: string; time: string } | null;
  usage?: { wall_ms: number } | null;
  fault?: MachineFault | null;
}): string {
  if (h.fault) return `Its machine failed while ${machineFault(h.fault)}. The task went back on the queue, for another machine.`;
  const what = h.notice ? "Its machine was reclaimed" : "Its machine shut down";
  const after = h.usage ? ` after ${duration(h.usage.wall_ms)}` : "";
  const notice = h.notice ? ` (notice from ${h.notice.cloud === "aws" ? "AWS" : h.notice.cloud} for ${h.notice.time})` : "";
  return `${what}${after}${notice}, so the task went back on the queue.`;
}

export function when(ms: number | null | undefined): string {
  if (ms == null) return "–";
  return new Date(ms).toLocaleString("en-GB", {
    day: "numeric",
    month: "short",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

/** As `when`, without the seconds, for lists. */
export function day(ms: number | null | undefined): string {
  if (ms == null) return "–";
  return new Date(ms).toLocaleString("en-GB", { day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" });
}

/** A day from an address, such as 2026-12-31, as "31 Dec 2026". */
export function dayOnly(iso: string): string {
  if (!iso) return "";
  return new Date(`${iso}T12:00:00`).toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" });
}

const STATE_WORDS: Record<StepState, string> = {
  pending: "waiting",
  ready: "ready",
  queued: "waiting for a machine",
  running: "running",
  succeeded: "succeeded",
  committed: "succeeded",
  reused: "reused",
  failed: "failed",
  skipped: "skipped",
  cancelled: "cancelled",
};

export function stateWord(s: StepState): string {
  return STATE_WORDS[s];
}

/** A state's tone, as the style guide's status tokens name it. */
export type Tone = "ok" | "run" | "bad" | "warn" | "wait";

/** The classes of words that say how something went. */
export const TONE_TEXT: Record<Tone, string> = {
  ok: "text-ok-ink",
  bad: "font-semibold text-bad-ink",
  run: "text-run-ink",
  warn: "text-warn-ink",
  wait: "text-muted",
};

/** The tone of a step's or a run's state. */
export function toneOf(s: string): Tone {
  switch (s) {
    case "committed":
    case "succeeded":
    case "reused":
      return "ok";
    case "failed":
    case "lost":
      return "bad";
    case "running":
    case "ready":
      return "run";
    case "cancelled":
    case "interrupted":
      return "warn";
    default:
      return "wait";
  }
}

/** A verdict in one word, for a badge; nothing for one taken back. */
export const VERDICT: Record<Verdict["type"], string> = { accepted: "Accepted", rejected: "Rejected", superseded: "Superseded", cleared: "" };

export function toneOfVerdict(v: Verdict): Tone {
  return v.type === "accepted" ? "ok" : v.type === "rejected" ? "bad" : "warn";
}

/** The colour class for a step's or a run's state. */
export function stateTone(s: string): string {
  switch (s) {
    case "committed":
    case "succeeded":
    case "reused":
      return "text-ok-ink";
    case "failed":
    case "lost":
      return "text-bad-ink";
    case "running":
    case "ready":
      return "text-run-ink";
    case "cancelled":
    case "skipped":
    case "interrupted":
      return "text-warn-ink";
    default:
      return "text-muted";
  }
}

export function failure(r: FailureReason): string {
  switch (r.type) {
    case "exited":
      return r.last_error ? `exited with code ${r.code}: ${r.last_error}` : `exited with code ${r.code}`;
    case "signalled":
      return `was stopped by signal ${r.signal}`;
    case "timed_out":
      return "ran out of time";
    case "out_of_memory":
      return `ran out of memory (limit ${megabytes(r.limit_mb)})`;
    case "out_of_disk": {
      const used = r.scratch_peak_mb != null ? `${megabytes(r.scratch_peak_mb)} used` : undefined;
      const free = r.free_mb != null ? `${megabytes(r.free_mb)} free` : undefined;
      const figures = [used, free].filter(Boolean).join(", ");
      return figures ? `ran out of disk (${figures})` : "ran out of disk";
    }
    case "missing_output":
      return `did not write its output ${r.output}`;
    case "worker_lost":
      return `lost its machine ${r.claims} ${r.claims === 1 ? "time" : "times"}`;
    case "machine_reclaimed":
      return `its machine was reclaimed ${r.times} ${r.times === 1 ? "time" : "times"}`;
    case "machine_fault":
      return r.times === 1
        ? `its machine failed while ${machineFault(r.fault)}`
        : `its machine failed ${r.times} times, the last while ${machineFault(r.fault)}`;
    case "wrong_output_kind":
      return `wrote the wrong kind of output for ${r.output}`;
    case "bad_table":
      return `made a table that can't be used, ${r.output}: ${r.message}`;
    case "engine":
      return `elrio failed: ${r.message}`;
  }
}

const SOURCE_WORDS: Record<SourceFailure["type"], string> = {
  changed: "it changed since the plan was made",
  gone: "it no longer exists",
  denied: "reading it was not allowed",
  network: "the network failed",
  lost: "the machine copying it was lost",
  local: "it could not be stored here",
  copy_mismatch: "the run's copy of it did not match",
};

export function sourceFailure(c: SourceFailure): string {
  return `${SOURCE_WORDS[c.type]}: ${c.message}`;
}

export function runFailure(r: RunFailure): string {
  switch (r.type) {
    case "steps":
      return `${r.failed.length === 1 ? "a step" : `${r.failed.length} steps`} failed: ${r.failed.join(", ")}`;
    case "source":
      return `input ${r.source} could not be copied: ${sourceFailure(r.cause)}`;
    case "inputs": {
      const inputs = `${r.failed.length === 1 ? "an input" : `${r.failed.length} inputs`} could not be copied: ${r.failed.join(", ")}`;
      return r.steps.length ? `${inputs}; ${runFailure({ type: "steps", failed: r.steps })}` : inputs;
    }
    case "engine":
      return `elrio failed: ${r.message}`;
  }
}

/** A verdict in words: "Accepted", "Rejected: wrong annotation" (or
 * only "Rejected", without a reason), or
 * "Superseded by RNASEQ-17", naming the other run as `names` does. */
export function verdictWords(v: Verdict, names: (run: string) => string = (r) => r.slice(0, 12)): string {
  switch (v.type) {
    case "accepted":
      return "Accepted";
    case "rejected":
      return v.reason ? `Rejected: ${v.reason}` : "Rejected";
    case "superseded":
      return `Superseded by ${names(v.by_run)}`;
    case "cleared":
      return "No verdict";
  }
}

/** "1 file", "1,200 files". */
export function files(n: number): string {
  return `${n.toLocaleString("en-US")} ${n === 1 ? "file" : "files"}`;
}

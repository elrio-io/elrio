// Plain words for image builds.
import type { BuildState, BuildView } from "../api/client";
import { duration, type Tone } from "./format";

export const BUILD_STATE: Record<BuildState, { words: string; tone: Tone }> = {
  waiting: { words: "Waiting", tone: "wait" },
  building: { words: "Building", tone: "run" },
  succeeded: { words: "Built", tone: "ok" },
  failed: { words: "Failed", tone: "bad" },
  lost: { words: "Lost", tone: "warn" },
};

export function buildTook(b: BuildView): string | undefined {
  if (b.started_ms == null) return undefined;
  return duration((b.finished_ms ?? Date.now()) - b.started_ms);
}

export function buildRunning(b: BuildView): boolean {
  return b.state === "waiting" || b.state === "building";
}

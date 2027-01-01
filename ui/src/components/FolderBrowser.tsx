// Choosing a file, or a folder, by looking through S3 or, where the server
// allows it, the computer elrio runs on (ARCHITECTURE.md §15).
import { useEffect, useState } from "react";
import { getBuckets, listFolder } from "../api/client";
import type { Folder } from "../api/types";
import { useFetch } from "../api/useFetch";
import { bytes } from "../lib/format";
import { Loading, Problem } from "./common";
import { Button } from "./ui/Button";

/** Whether `value` is an address or a path that a launch takes: in S3 or,
 * with `local`, a whole path on the computer elrio runs on. */
export function isPlace(value: string, local: boolean): boolean {
  return value.startsWith("s3://") || (local && /^(\/|~\/)/.test(value));
}

/** Where browsing starts with the places that an admin connected, and not in
 * a folder. */
const PLACES = "";

/** The places in the team's own buckets that the person's projects may use. */
export function usePlaces(): string[] {
  const buckets = useFetch("buckets", (signal) => getBuckets(signal));
  return [...new Set((buckets.data?.connected ?? []).map((c) => c.place))].sort();
}

/** The folder last looked in on this browser, where an empty field starts
 * when no bucket is connected: elrio does not ask S3 which there are. */
const LAST_FOLDER = "elrio:last-folder";

function lastFolder(): string | undefined {
  try {
    return localStorage.getItem(LAST_FOLDER) ?? undefined;
  } catch {
    return undefined;
  }
}

function rememberFolder(location: string) {
  try {
    localStorage.setItem(LAST_FOLDER, location);
  } catch {
    // Not kept: an empty field asks for an address next time.
  }
}

/** The folder part of a location: up to its last `/`. */
function folderOf(location: string): string {
  return location.slice(0, location.lastIndexOf("/") + 1);
}

/** Where to start looking, given what a field holds, or what to type first.
 * A bucket needs no slash after it, and neither does the folder in a field
 * for folders. */
export function browseFrom(
  value: string,
  { folders = false, local = false, places = [] }: { folders?: boolean; local?: boolean; places?: string[] } = {},
): { start: string } | { problem: string } {
  const at = value.trim();
  if (at === "") {
    if (places.length > 0) return { start: PLACES };
    const last = lastFolder();
    if (last && isPlace(last, local)) return { start: last };
    return local ? { start: "~/" } : { problem: "Type a bucket's address first, such as s3://lab-data/, then Browse" };
  }
  const inside = /^s3:\/\/[^/]+(\/?)/.exec(at);
  if (!inside && local) {
    if (at === "~") return { start: "~/" };
    if (!isPlace(at, local)) return { problem: "Browse needs a whole path, such as ~/data/, or an address in S3, such as s3://lab-data/" };
    return { start: at.endsWith("/") ? at : folders ? `${at}/` : folderOf(at) };
  }
  if (!inside) return { problem: "Browse looks in S3, so the address starts with s3://, such as s3://lab-data/" };
  if (at.endsWith("/")) return { start: at };
  return { start: inside[1] === "" || folders ? `${at}/` : folderOf(at) };
}

export function FolderBrowser({
  start,
  places = [],
  onFile,
  onFolder,
}: {
  start: string;
  /** What the person's projects may use, to start from and come back to. */
  places?: string[];
  /** Chooses a file. */
  onFile?: (location: string) => void;
  /** Chooses the folder that is open. */
  onFolder?: (location: string) => void;
}) {
  const [asked, setAt] = useState(start);
  if (asked === PLACES) return <Places places={places} onOpen={setAt} />;
  return <OpenFolder asked={asked} setAt={setAt} places={places} onFile={onFile} onFolder={onFolder} />;
}

/** The first list: what an admin connected. */
function Places({ places, onOpen }: { places: string[]; onOpen: (place: string) => void }) {
  return (
    <div className="rounded-md border border-line bg-surface p-2">
      <p className="mb-1 text-xs text-muted">Your S3 buckets. For a public one, type its address.</p>
      <ul aria-label="Buckets" className="grid max-h-box gap-0.5 overflow-y-auto">
        {places.map((place) => (
          <li key={place}>
            <button type="button" className="text-left wrap-anywhere text-link" onClick={() => onOpen(place)}>
              {place}
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
}

function OpenFolder({
  asked,
  setAt,
  places,
  onFile,
  onFolder,
}: {
  asked: string;
  setAt: (location: string) => void;
  places: string[];
  onFile?: (location: string) => void;
  onFolder?: (location: string) => void;
}) {
  const folder = useFetch(`folder:${asked}`, (signal) => listFolder(asked, signal));
  const f: Folder | undefined = folder.data;
  // The server's own name for it: `~/` is given as the home folder's path.
  const at = f?.location ?? asked;
  // Above a connected place may be what nobody connected, so there is no up.
  const top = places.includes(at) || (at.startsWith("s3://") ? /^s3:\/\/[^/]+\/?$/.test(at) : at === "/");
  useEffect(() => {
    if (f) rememberFolder(at);
  }, [f, at]);
  return (
    <div className="rounded-md border border-line bg-surface p-2">
      <div className="mb-1 flex flex-wrap items-center justify-between gap-2">
        <p className="text-xs wrap-anywhere text-muted">{at}</p>
        {places.length > 0 && (
          <Button variant="quiet" onClick={() => setAt(PLACES)}>
            All your buckets
          </Button>
        )}
        {onFolder && f && <Button onClick={() => onFolder(at)}>Use this folder</Button>}
      </div>
      {folder.error && <Problem error={folder.error} />}
      {!f && !folder.error && <Loading />}
      {f && (
        <ul aria-label="Files" className="grid max-h-box gap-0.5 overflow-y-auto">
          {!top && (
            <li>
              <button type="button" className="text-link" onClick={() => setAt(folderOf(at.slice(0, -1)))}>
                ↑ up
              </button>
            </li>
          )}
          {f.folders.map((sub) => (
            <li key={sub}>
              <button type="button" className="text-link" onClick={() => setAt(sub)}>
                {sub.slice(at.length)}
              </button>
            </li>
          ))}
          {f.files.map((file) => (
            <li key={file.location}>
              {onFile ? (
                <button type="button" className="text-left hover:text-link" onClick={() => onFile(file.location)}>
                  {file.name} <span className="text-muted">({bytes(file.size)})</span>
                </button>
              ) : (
                <span className="text-muted">
                  {file.name} ({bytes(file.size)})
                </span>
              )}
            </li>
          ))}
          {f.folders.length + f.files.length === 0 && <li className="text-muted">This folder is empty.</li>}
        </ul>
      )}
      {!!f?.not_listed && (
        <p className="mt-1 text-muted">{f.not_listed.toLocaleString("en-GB")} more not shown. Type the address instead.</p>
      )}
    </div>
  );
}

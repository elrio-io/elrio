// Choosing a file, or a folder, by looking through S3 or, where the server
// allows it, the computer elrio runs on (ARCHITECTURE.md §15).
import { useEffect, useState } from "react";
import { listFolder } from "../api/client";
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

/** The folder last looked in on this browser, where an empty field starts:
 * elrio does not ask S3 which buckets there are. */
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
  { folders = false, local = false }: { folders?: boolean; local?: boolean } = {},
): { start: string } | { problem: string } {
  const at = value.trim();
  if (at === "") {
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
  onFile,
  onFolder,
}: {
  start: string;
  /** Chooses a file. */
  onFile?: (location: string) => void;
  /** Chooses the folder that is open. */
  onFolder?: (location: string) => void;
}) {
  const [asked, setAt] = useState(start);
  const folder = useFetch(`folder:${asked}`, (signal) => listFolder(asked, signal));
  const f: Folder | undefined = folder.data;
  // The server's own name for it: `~/` is given as the home folder's path.
  const at = f?.location ?? asked;
  const top = at.startsWith("s3://") ? /^s3:\/\/[^/]+\/?$/.test(at) : at === "/";
  useEffect(() => {
    if (f) rememberFolder(at);
  }, [f, at]);
  return (
    <div className="rounded-md border border-line bg-surface p-2">
      <div className="mb-1 flex flex-wrap items-center justify-between gap-2">
        <p className="text-xs wrap-anywhere text-muted">{at}</p>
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

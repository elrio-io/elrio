// What is in a stored file: a folder's files, a picture, a table, an HTML
// report, or text. A report is a program that a pipeline wrote, so it runs
// sealed off (ARCHITECTURE.md §15.3): the server and the frame both see to
// that, and neither relies on the other.
import { useMemo, useState } from "react";
import { Link } from "react-router";
import { getFile, viewUrl } from "../api/client";
import { useFetch } from "../api/useFetch";
import { cx } from "../lib/cx";
import { bytes } from "../lib/format";
import { rowsOf, separatorOf } from "../lib/table";
import { Loading, Problem } from "./common";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";
import { Chips } from "./ui/Chips";

/** How much of a file is read to show it as text or a table. */
const SHOWN = 1 << 20;
/** How many of a table's rows are shown: more make the page slow. */
const ROWS = 1_000;

const isNumber = (s: string | undefined) => s !== undefined && s.trim() !== "" && !Number.isNaN(Number(s));

function Table({ name, rows, more }: { name: string; rows: string[][]; more: boolean }) {
  const [head = [], ...body] = rows;
  // R leaves the name of the first column out.
  const columns = Math.max(...rows.map((r) => r.length));
  const heads = head.length === columns - 1 ? ["", ...head] : head;
  const cells = Array.from({ length: columns }, (_, i) => i);
  const numeric = cells.map((i) => body.length > 0 && body.slice(0, 50).every((r) => isNumber(r[i]) || r[i] === "NA" || r[i] === ""));
  return (
    <>
      <div className="max-h-log overflow-auto" tabIndex={0} role="region" aria-label={`${name}, scrolls`}>
        <table data-field="table" className="min-w-full text-xs">
          <thead>
            <tr>
              {cells.map((i) => (
                <th key={i} scope="col" className={cx("sticky top-0 border-b border-line bg-subtle px-4 py-1.5 font-semibold whitespace-nowrap", numeric[i] ? "text-right" : "text-left")}>
                  {heads[i]}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {body.map((r, n) => (
              <tr key={n} className="border-b border-line last:border-b-0 hover:bg-subtle">
                {cells.map((i) => (
                  <td key={i} className={cx("px-4 py-1 font-mono whitespace-nowrap", numeric[i] && "text-right")}>
                    {r[i]}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {more && (
        <p data-field="table-more" className="border-t border-line px-4 py-2 text-xs text-muted">
          Only the first {body.length.toLocaleString("en-GB")} rows are shown. Download the file for the rest.
        </p>
      )}
    </>
  );
}

function Report({ digest, name }: { digest: string; name: string }) {
  // The frame stays the same one, so a report keeps its place.
  const [full, setFull] = useState(false);
  return (
    <div className={cx("flex flex-col", full && "fixed inset-0 z-50 bg-surface")}>
      <div className="flex flex-wrap items-center gap-3 border-b border-line px-4 py-1.5">
        <p className="text-xs text-muted">
          Sealed off from elrio and the internet, because a report can contain code. Anything that it loads from a website stays blank; download it to see that.
        </p>
        <Button variant="quiet" className="ml-auto" aria-pressed={full} onClick={() => setFull(!full)}>
          {full ? "Back to the page" : "Fill the window"}
        </Button>
      </div>
      <iframe data-field="report" title={name} src={viewUrl(digest)} sandbox="allow-scripts" referrerPolicy="no-referrer" className={cx("w-full bg-white", full ? "min-h-0 grow" : "h-log")} />
    </div>
  );
}

/** Reads as much of a file as its page shows. */
export const useFile = (digest: string) => useFetch(`file:${digest}`, (signal) => getFile(digest, SHOWN, signal));

export function FileContents({
  file,
  digest,
  name,
  addressOf,
}: {
  file: ReturnType<typeof useFile>;
  digest: string;
  name: string;
  /** The page of a file in this folder. */
  addressOf: (digest: string) => string;
}) {
  const [asText, setAsText] = useState(false);
  const got = file.data;
  const table = useMemo(() => {
    if (!got || "folder" in got || got.shownAs || got.text.includes("\u0000")) return undefined;
    const separator = separatorOf(name, got.text);
    if (!separator) return undefined;
    // The last line of a file that goes on may be half a line.
    const text = got.truncated ? got.text.slice(0, got.text.lastIndexOf("\n") + 1) : got.text;
    const rows = rowsOf(text, separator, ROWS + 2);
    const more = got.truncated || rows.length > ROWS + 1;
    return rows.length > 1 ? { rows: rows.slice(0, ROWS + 1), more } : undefined;
  }, [got, name]);
  if (file.error) return <Problem error={file.error} />;
  if (!got) return <Loading />;
  if ("folder" in got) {
    return (
      <Card title="Files in this folder">
        <ul data-field="folder" className="grid max-h-text gap-0.5 overflow-y-auto">
          {got.folder.entries.map((e) => (
            <li key={e.name}>
              <Link to={addressOf(e.digest)} className="font-mono text-link">
                {e.name}
                {e.kind === "dir" ? "/" : ""}
              </Link>{" "}
              <span className="text-muted">{e.kind === "dir" ? "folder" : bytes(e.size)}</span>
            </li>
          ))}
        </ul>
      </Card>
    );
  }
  const { text, truncated, size, shownAs } = got;
  const kind = shownAs?.startsWith("text/html") ? "Report" : shownAs ? "Picture" : table ? "Table" : undefined;
  // A picture's bytes are no text to read, except an SVG's.
  const readable = !text.includes("\u0000") && (kind !== "Picture" || shownAs === "image/svg+xml");
  const chosen = kind && !(asText && readable) ? kind : "Text";
  const flush = chosen === "Table" || chosen === "Report";
  return (
    <Card
      flush={flush}
      title={<>The file{size != null && <span className="ml-2 text-xs font-normal text-muted">{bytes(size)}</span>}</>}
      actions={
        kind &&
        readable && (
          <Chips
            label="Show the file as"
            options={[
              { value: "shown", label: kind },
              { value: "text", label: "Text" },
            ]}
            value={asText ? "text" : "shown"}
            onChange={(v) => setAsText(v === "text")}
          />
        )
      }
    >
      {chosen === "Report" && <Report digest={digest} name={name} />}
      {chosen === "Picture" && (
        // Plots are drawn for white paper, also in the dark.
        <img data-field="picture" src={viewUrl(digest)} alt={name} className="mx-auto max-w-full rounded-md bg-white" />
      )}
      {chosen === "Table" && table && <Table name={name} rows={table.rows} more={table.more} />}
      {chosen === "Text" &&
        (readable ? (
          <>
            <pre data-field="text" tabIndex={0} aria-label={`${name}, scrolls`} className="max-h-text overflow-auto rounded-md bg-subtle p-3 font-mono text-xs">
              {text}
            </pre>
            {truncated && <p className="mt-2 text-xs text-muted">Only the first {bytes(SHOWN)} is shown.</p>}
          </>
        ) : (
          <p className="text-muted">This kind of file can't be shown here. Download it to open it.</p>
        ))}
    </Card>
  );
}

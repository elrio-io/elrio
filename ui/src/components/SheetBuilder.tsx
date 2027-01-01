// Builds a table from a folder of FASTQ files, for a table whose
// pipeline allows it (ARCHITECTURE.md §15): elrio pairs the files into
// rows, and the person edits keys, removes rows and fills in the other
// columns the pipeline reads, one row at a time or for every row at once.
import { useEffect, useRef, useState } from "react";
import { tableFromFolder, type BuiltTable } from "../api/client";
import { Problem } from "./common";
import { browseFrom, FolderBrowser, isPlace, usePlaces } from "./FolderBrowser";
import { Banner } from "./ui/Banner";
import { Button } from "./ui/Button";
import { cellInputClass, inputClass } from "./ui/Field";
import { ScrollTable, type Column } from "./ui/ScrollTable";

export interface BuiltRow {
  /** Stable across edits: the row's files. */
  id: string;
  /** The row's key, as the pairing suggested or the person changed it. */
  key: string;
  files: string[];
  values: Record<string, string>;
}

export interface Sheet {
  built: BuiltTable;
  rows: BuiltRow[];
}

function cell(v: string): string {
  return /[",\n\r]/.test(v) ? `"${v.replace(/"/g, '""')}"` : v;
}

/** The samplesheet as CSV: its key, its file columns, then the others. */
export function toCsv(sheet: Sheet): string {
  const cols = sheet.built.columns;
  const lines = [cols.map((c) => cell(c.name)).join(",")];
  for (const r of sheet.rows) {
    let f = 0;
    lines.push(
      cols
        .map((c) => cell(c.kind === "key" ? r.key : c.kind === "file" ? (r.files[f++] ?? "") : (r.values[c.name] ?? "")))
        .join(","),
    );
  }
  return `${lines.join("\n")}\n`;
}

/** The first value column some row leaves empty, and how many rows do. */
export function missing(sheet: Sheet): { column: string; rows: number } | undefined {
  for (const c of sheet.built.columns.filter((c) => c.kind === "value")) {
    const rows = sheet.rows.filter((r) => !(r.values[c.name] ?? "").trim()).length;
    if (rows > 0) return { column: c.name, rows };
  }
  return undefined;
}

/** "2 rows need a mode". */
export function missingWords(m: { column: string; rows: number }): string {
  return `${m.rows} ${m.rows === 1 ? "row needs" : "rows need"} a ${m.column}`;
}

const fileName = (l: string) => l.slice(l.lastIndexOf("/") + 1);
const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** Sets one column for every row, from a choice or a typed value. */
function SetAll({ column, choices, onSet }: { column: string; choices: string[]; onSet: (v: string) => void }) {
  const [typed, setTyped] = useState("");
  const id = `all-${column}`;
  return (
    <div className="flex flex-wrap items-center gap-2">
      <label htmlFor={id} className="text-ink-2">
        Set {column} for every row
      </label>
      {choices.length > 0 ? (
        <select id={id} className={inputClass} value="" onChange={(e) => e.target.value && onSet(e.target.value)}>
          <option value="">choose…</option>
          {choices.map((v) => (
            <option key={v} value={v}>
              {v}
            </option>
          ))}
        </select>
      ) : (
        <>
          <input id={id} className={inputClass} value={typed} onChange={(e) => setTyped(e.target.value)} />
          <Button onClick={() => typed.trim() && onSet(typed.trim())}>Apply</Button>
        </>
      )}
    </div>
  );
}

export function SheetBuilder({
  pipeline,
  option,
  local,
  sheet,
  onChange,
}: {
  pipeline: string;
  option: string;
  /** Whether the folder may be on the computer elrio runs on. */
  local: boolean;
  sheet: Sheet | undefined;
  onChange: (s: Sheet | undefined) => void;
}) {
  const [folder, setFolder] = useState(sheet?.built.location ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const [browsing, setBrowsing] = useState<string>();
  const places = usePlaces();
  const id = `folder-${option}`;
  // Rows that arrive once the person has chosen a file instead, or gone to
  // another step, are not used: they would take that file's place.
  const gone = useRef(false);
  const latest = useRef(sheet);
  useEffect(() => {
    latest.current = sheet;
  }, [sheet]);
  useEffect(() => {
    gone.current = false;
    return () => {
      gone.current = true;
    };
  }, []);

  const browse = () => {
    const from = browseFrom(folder, { folders: true, local, places });
    setError("problem" in from ? new Error(from.problem) : undefined);
    setBrowsing("start" in from ? from.start : undefined);
  };

  const find = async () => {
    setError(undefined);
    const location = folder.trim().endsWith("/") ? folder.trim() : `${folder.trim()}/`;
    if (!isPlace(location, local)) {
      const s3 = "s3://lab-data/2026-11-10/";
      setError(new Error(local ? `Give a folder's whole path, such as ~/data/, or its address in S3, such as ${s3}` : `Give an s3:// folder, such as ${s3}`));
      return;
    }
    setBusy(true);
    try {
      const built = await tableFromFolder(pipeline, option, location);
      if (gone.current) return;
      // What the pipeline says a column starts with; any other starts empty.
      const values = Object.fromEntries(built.columns.flatMap((c) => (c.prefill ? [[c.name, c.prefill]] : [])));
      // Rows whose files were there before keep what the person wrote.
      const before = new Map(latest.current?.rows.map((r) => [r.id, r]));
      const rows = built.rows.map((r) => {
        const id = r.files.join("|");
        const old = before.get(id);
        return { id, key: old?.key ?? r.key, files: r.files, values: { ...values, ...old?.values } };
      });
      onChange({ built, rows });
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const edit = (id: string, change: Partial<BuiltRow>) => {
    if (!sheet) return;
    onChange({ ...sheet, rows: sheet.rows.map((r) => (r.id === id ? { ...r, ...change } : r)) });
  };
  const setAll = (column: string, value: string) => {
    if (!sheet) return;
    onChange({ ...sheet, rows: sheet.rows.map((r) => ({ ...r, values: { ...r.values, [column]: value } })) });
  };

  const values = sheet?.built.columns.filter((c) => c.kind === "value") ?? [];
  const gap = sheet ? missing(sheet) : undefined;
  const keys = sheet ? sheet.rows.map((r) => r.key) : [];
  const keyName = sheet?.built.columns.find((c) => c.kind === "key")?.name ?? "key";
  const lanes = [...new Set(keys)].filter((k) => keys.filter((n) => n === k).length > 1).length;
  const files = sheet ? sheet.built.rows.reduce((t, r) => t + r.files.length, 0) + sheet.built.unpaired.length : 0;

  const columns: Column<BuiltRow>[] = [
    {
      key: "key",
      label: <span className="font-mono">{keyName}</span>,
      width: 2.2,
      cell: (r) => (
        <input aria-label={keyName} className={`${cellInputClass} w-full`} value={r.key} onChange={(e) => edit(r.id, { key: e.target.value })} />
      ),
    },
    {
      key: "files",
      label: "Read files",
      width: 2.4,
      cell: (r) => (
        <span className="block truncate font-mono text-xs text-muted" title={r.files.map(fileName).join(", ")}>
          {r.files.map(fileName).join(", ")}
        </span>
      ),
    },
    ...values.map((c) => ({
      key: c.name,
      label: <span className="font-mono">{c.name}</span>,
      width: 1.4,
      cell: (r: BuiltRow) => {
        const v = r.values[c.name] ?? "";
        const set = (value: string) => edit(r.id, { values: { ...r.values, [c.name]: value } });
        return c.choices && c.choices.length > 0 ? (
          <select aria-label={c.name} aria-invalid={!v} className={`${cellInputClass} w-full`} value={v} onChange={(e) => set(e.target.value)}>
            <option value="">choose…</option>
            {c.choices.map((x) => (
              <option key={x} value={x}>
                {x}
              </option>
            ))}
          </select>
        ) : (
          <input aria-label={c.name} aria-invalid={!v} className={`${cellInputClass} w-full`} value={v} onChange={(e) => set(e.target.value)} />
        );
      },
    })),
    {
      key: "remove",
      label: "",
      width: 0.8,
      align: "end",
      cell: (r) => (
        <button
          type="button"
          onClick={() => sheet && onChange({ ...sheet, rows: sheet.rows.filter((x) => x.id !== r.id) })}
          className="text-xs text-bad-ink hover:underline"
        >
          Remove
        </button>
      ),
    },
  ];

  return (
    <div className="grid gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <label htmlFor={id} className="text-ink-2">
          Folder
        </label>
        <input
          id={id}
          type="text"
          value={folder}
          onChange={(e) => setFolder(e.target.value)}
          placeholder={local ? "~/data/2026-11-10/ or s3://lab-data/2026-11-10/" : "s3://lab-data/2026-11-10/"}
          className={`${inputClass} flex-1`}
        />
        <Button onClick={browse}>Browse</Button>
        <Button disabled={busy} onClick={() => void find()}>
          Build rows
        </Button>
      </div>
      {error && <Problem error={error} />}
      {browsing !== undefined && (
        <FolderBrowser
          key={browsing}
          start={browsing}
          places={places}
          onFolder={(l) => {
            setFolder(l);
            setBrowsing(undefined);
          }}
        />
      )}
      {sheet && (
        <>
          <p className="text-ink-2">
            <span data-field="found" className="font-semibold text-ink">
              {plural(sheet.rows.length, "row")} from {plural(files, "FASTQ file")}
              {lanes > 0 && `; ${lanes} ${keyName} values have two lanes`}
            </span>{" "}
            <span className="wrap-anywhere text-muted">in {sheet.built.location}</span>
          </p>
          {sheet.built.unpaired.length > 0 && (
            <Banner
              tone="warn"
              title={`Not used, because ${sheet.built.unpaired.length === 1 ? "it has" : "they have"} no partner or read number: ${sheet.built.unpaired.map(fileName).join(", ")}`}
            />
          )}
          {values.length > 0 && (
            <div className="flex flex-wrap items-center gap-x-6 gap-y-2 rounded-md bg-subtle px-3 py-2">
              {values.map((c) => (
                <SetAll key={c.name} column={c.name} choices={c.choices ?? []} onSet={(v) => setAll(c.name, v)} />
              ))}
              <span data-field="missing" className={gap ? "font-semibold text-warn-ink" : "font-semibold text-ok-ink"}>
                {gap ? missingWords(gap) : values.length === 1 ? `Every row has a ${values[0]?.name}` : "Every row has every value"}
              </span>
            </div>
          )}
          <div className="overflow-hidden rounded-md border border-line">
            <ScrollTable
              label="Rows"
              height="none"
              rows={sheet.rows}
              rowKey={(r) => r.id}
              rowProps={(_, i) => ({ "data-row": i })}
              columns={columns}
              empty="Every row was removed. Build the rows again to start over."
            />
          </div>
        </>
      )}
    </div>
  );
}

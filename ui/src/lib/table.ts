// Reading a CSV or TSV result into rows, for a file's page. A table with a
// value in the wrong column is worse than none, so a file that doesn't fit
// one exactly is not a table, and its page shows it as text.

type Separator = "," | ";" | "\t";

/** The rows of a table, at most `most` of them, or nothing when a quote is
 * out of place. A cell in quotes may hold the separator, a new line, and a
 * quote written twice. */
function rowsOf(text: string, separator: Separator, most: number): string[][] | undefined {
  const rows: string[][] = [];
  let row: string[] = [];
  let cell = "";
  let quoted: "no" | "open" | "closed" = "no";
  const endCell = () => {
    row.push(cell);
    cell = "";
    quoted = "no";
  };
  const endRow = () => {
    endCell();
    // An empty line is no row.
    if (row.length > 1 || row[0] !== "") rows.push(row);
    row = [];
  };
  for (let i = text.startsWith("\uFEFF") ? 1 : 0; i < text.length && rows.length < most; i++) {
    const c = text.charAt(i);
    if (quoted === "open") {
      if (c !== '"') cell += c;
      else if (text.charAt(i + 1) === '"') {
        cell += '"';
        i++;
      } else quoted = "closed";
    } else if (c === separator) endCell();
    else if (c === "\n") endRow();
    else if (c === "\r") continue;
    else if (quoted === "closed") return undefined;
    else if (c === '"' && cell === "") quoted = "open";
    else cell += c;
  }
  // Never closed: it took in whatever followed.
  if (quoted === "open") return undefined;
  if (rows.length < most && (cell !== "" || row.length > 0)) endRow();
  return rows;
}

/** Those rows, if each has as many cells as the headings. In a file split by
 * tabs, R leaves out the heading of the first column. With commas, one cell
 * more is a comma at the end of each row, or a decimal one. */
function fitted(rows: string[][] | undefined, separator: Separator): string[][] | undefined {
  const [head, first, ...rest] = rows ?? [];
  if (!head || !first || head.length < 2) return undefined;
  const width = first.length;
  if (rest.some((r) => r.length !== width)) return undefined;
  if (head.length === width) return [head, first, ...rest];
  return separator === "\t" && head.length === width - 1 ? [["", ...head], first, ...rest] : undefined;
}

/** What may part the columns, by the file's name: Excel and R save a `.csv`
 * with semicolons where the decimal sign is a comma. */
function separators(name: string): Separator[] {
  return /\.csv$/i.test(name) ? [",", ";", "\t"] : ["\t"];
}

/** A file as a table: its headings and up to `most` rows, and whether there
 * are more; nothing when it is not one. `cut` says that `text` is only the
 * file's start. */
export function tableOf(name: string, text: string, cut: boolean, most: number): { rows: string[][]; more: boolean } | undefined {
  // The last line of a file that goes on may be half a line.
  const whole = cut ? text.slice(0, text.lastIndexOf("\n") + 1) : text;
  const fits = separators(name).map((s) => fitted(rowsOf(whole, s, most + 2), s)).filter((r) => r !== undefined);
  const [rows] = fits;
  // Two ways to read it: nobody can say which is right.
  if (!rows || fits.length > 1) return undefined;
  return { rows: rows.slice(0, most + 1), more: cut || rows.length > most + 1 };
}

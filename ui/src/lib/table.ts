// Reading a CSV or TSV result into rows, for a file's page.

/** What parts a file's columns, or nothing when it is not a table. The name
 * says so for `.csv` and `.tsv`. Any other text is a table if its first
 * lines all have as many tabs, and at least one. */
export function separatorOf(name: string, text: string): "," | "\t" | undefined {
  const lines = text.split("\n", 6).filter((l) => l.trim() !== "");
  const tabs = lines.map((l) => l.split("\t").length - 1);
  const tabbed = lines.length > 1 && (tabs[0] ?? 0) > 0 && tabs.slice(0, 5).every((n) => n === tabs[0]);
  if (/\.csv$/i.test(name)) return tabbed && !lines[0]?.includes(",") ? "\t" : ",";
  if (/\.(tsv|tab)$/i.test(name)) return "\t";
  return tabbed ? "\t" : undefined;
}

/** The rows of a table, at most `most` of them. A cell in quotes may hold
 * the separator, a new line, and a quote written twice. */
export function rowsOf(text: string, separator: "," | "\t", most: number): string[][] {
  const rows: string[][] = [];
  let row: string[] = [];
  let cell = "";
  let quoted = false;
  const endRow = () => {
    row.push(cell);
    cell = "";
    // An empty line is no row.
    if (row.length > 1 || row[0] !== "") rows.push(row);
    row = [];
  };
  for (let i = text.startsWith("\uFEFF") ? 1 : 0; i < text.length && rows.length < most; i++) {
    const c = text.charAt(i);
    if (quoted) {
      if (c !== '"') cell += c;
      else if (text.charAt(i + 1) === '"') {
        cell += '"';
        i++;
      } else quoted = false;
    } else if (c === '"' && cell === "") quoted = true;
    else if (c === separator) {
      row.push(cell);
      cell = "";
    } else if (c === "\n") endRow();
    else if (c !== "\r") cell += c;
  }
  if (rows.length < most && (cell !== "" || row.length > 0)) endRow();
  return rows;
}

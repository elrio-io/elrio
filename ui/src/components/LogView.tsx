// A step's log: only the visible lines are drawn (TanStack Virtual), so a
// 64 MiB log scrolls. Lines arrive in batches, and the view stays at the
// newest line unless the person has scrolled up. Searching looks at each
// line once, as it arrives, so it keeps up with a long log that is growing.
import { useVirtualizer } from "@tanstack/react-virtual";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { readLog, type LogLine } from "../api/client";
import { cx } from "../lib/cx";
import { Button } from "./ui/Button";
import { inputClass } from "./ui/Field";

interface Line {
  stream: "stdout" | "stderr";
  text: string;
  /** Still waiting for the rest of this line. */
  open: boolean;
}

const ROW = 18;

/** How a tool says that something went wrong, but not "0 errors", "no
 * errors", or the "allowed errors" and "error rate" of every trimming log. */
const ERROR = /(?<!\b(?:0|no|allowed) )\b(?:errors?(?! rate)|exception|fatal|panicked|traceback|command not found)\b/i;

/** What people typed, found as it is written and in any case. */
const looking = (words: string, flags: string) => new RegExp(words.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), flags);

/** A line, with each place that has the words marked. */
function Marked({ text, words }: { text: string; words: string }) {
  if (!words) return text || " ";
  const out: ReactNode[] = [];
  let at = 0;
  for (const m of text.matchAll(looking(words, "gi"))) {
    out.push(text.slice(at, m.index), <mark key={m.index} className="bg-warn-line text-ink">{m[0]}</mark>);
    at = m.index + m[0].length;
  }
  return [...out, text.slice(at) || " "];
}

export function LogView({ run, step, attempt, follow }: { run: string; step: string; attempt?: string; follow: boolean }) {
  const lines = useRef<Line[]>([]);
  const [count, setCount] = useState(0);
  // Counts the batches: one may only finish a line, and add none.
  const [, setBatch] = useState(0);
  const [end, setEnd] = useState<LogLine | null>(null);
  const [error, setError] = useState<string>();
  const box = useRef<HTMLDivElement>(null);
  const atBottom = useRef(true);
  const lastTop = useRef(0);
  const [typed, setTyped] = useState("");
  const [words, setWords] = useState("");
  const [wrap, setWrap] = useState(false);
  const [copied, setCopied] = useState<string>();
  /** The line the person jumped to. */
  const [at, setAt] = useState<number>();
  const found = useRef<{ words: string; upTo: number; lines: number[] }>({ words: "", upTo: 0, lines: [] });
  const firstError = useRef<{ upTo: number; line?: number }>({ upTo: 0 });

  useEffect(() => {
    lines.current = [];
    found.current = { words: "", upTo: 0, lines: [] };
    firstError.current = { upTo: 0 };
    setAt(undefined);
    atBottom.current = true;
    lastTop.current = 0;
    setCount(0);
    setEnd(null);
    setError(undefined);
    const ac = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const flush = () => {
      timer = undefined;
      setCount(lines.current.length);
      setBatch((n) => n + 1);
    };
    const add = (l: LogLine) => {
      if (l.type !== "output") {
        setEnd(l);
        return;
      }
      const parts = l.text.split("\n");
      parts.forEach((part, i) => {
        const last = lines.current[lines.current.length - 1];
        const closes = i < parts.length - 1;
        if (i === 0 && last && last.open && last.stream === l.stream) {
          last.text += part;
          last.open = !closes;
        } else if (part !== "" || closes) {
          lines.current.push({ stream: l.stream, text: part, open: !closes });
        }
      });
      timer ??= setTimeout(flush, 100);
    };
    readLog(run, step, { attempt, follow }, add, ac.signal)
      .then(() => flush())
      .catch((e: unknown) => {
        if (!ac.signal.aborted) setError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      ac.abort();
      if (timer) clearTimeout(timer);
    };
  }, [run, step, attempt, follow]);

  // A pause in typing starts the search: a long log takes a moment.
  useEffect(() => {
    const t = setTimeout(() => setWords(typed), 200);
    return () => clearTimeout(t);
  }, [typed]);

  // The newest line may still be growing, so it is looked at again.
  const f = found.current;
  if (f.words !== words) Object.assign(f, { words, upTo: 0, lines: [] });
  if (words) {
    const re = looking(words, "i");
    const from = Math.max(0, f.upTo - 1);
    while (f.lines.length && f.lines[f.lines.length - 1]! >= from) f.lines.pop();
    for (let i = from; i < count; i++) if (re.test(lines.current[i]!.text)) f.lines.push(i);
    f.upTo = count;
  }
  const e = firstError.current;
  if (e.line === undefined) {
    for (let i = Math.max(0, e.upTo - 1); i < count && e.line === undefined; i++) if (ERROR.test(lines.current[i]!.text)) e.line = i;
    e.upTo = count;
  }
  const hits = f.lines;
  const nth = at === undefined ? -1 : hits.indexOf(at);

  const v = useVirtualizer({
    count,
    getScrollElement: () => box.current,
    estimateSize: () => ROW,
    overscan: 30,
  });

  useEffect(() => {
    if (atBottom.current && count > 0) v.scrollToIndex(count - 1, { align: "end" });
  }, [count, v]);

  const goTo = (line: number) => {
    // Reading an older line stops following.
    atBottom.current = false;
    setAt(line);
    v.scrollToIndex(line, { align: "center" });
  };
  /** The next line with the words, or the one before, going round. */
  const move = (by: 1 | -1) => {
    if (hits.length === 0) return;
    const from = nth >= 0 ? nth + by : by === 1 ? 0 : hits.length - 1;
    goTo(hits[(from + hits.length) % hits.length]!);
  };
  // The first line with the words comes into view by itself.
  useEffect(() => {
    if (words && found.current.lines[0] !== undefined) goTo(found.current.lines[0]);
    else setAt(undefined);
    // Only when the words change: not each time the log grows.
  }, [words]);

  const all = () => lines.current.map((l) => l.text).join("\n") + "\n";
  const copy = () =>
    navigator.clipboard.writeText(all()).then(
      () => setCopied("Copied"),
      () => setCopied("Your browser refused to copy it"),
    );
  const save = () => {
    const url = URL.createObjectURL(new Blob([all()], { type: "text/plain" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `${`${run}-${step}`.replace(/[^\w.-]+/g, "-").replace(/-$/, "")}.log`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 60_000);
  };
  const empty = count === 0;

  return (
    <div>
      <p className={cx("border-b border-line px-4 py-2 text-xs text-muted", empty && end?.type !== "none" && "hidden")}>
        <span data-field="line-count">{count.toLocaleString("en-GB")} {count === 1 ? "line" : "lines"}</span>
        {end?.type === "end" && end.left_out_bytes > 0 && (
          <span className="ml-2 text-warn-ink">
            {end.left_out_bytes.toLocaleString("en-GB")} bytes were left out of the middle of this log
          </span>
        )}
        {end?.type === "end" && !end.complete && end.left_out_bytes === 0 && follow && (
          <span className="ml-2">(as it ran)</span>
        )}
        {end?.type === "none" && <span className="ml-2">{end.why}</span>}
        {!end && follow && <span className="ml-2 text-run-ink">following</span>}
        <span className="ml-3">
          <span className="text-ink">output</span> · <span className="text-bad-ink">error output</span>
        </span>
      </p>
      {error && <p role="alert" className="px-4 py-2 text-bad-ink">{error}</p>}
      {empty && !error && end?.type !== "none" && (
        <p data-field="log-empty" className="px-4 py-2 text-muted">
          {end ? "This step printed nothing." : follow ? "Nothing printed yet." : "Loading…"}
        </p>
      )}
      {!empty && (
        <div data-field="log-tools" className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-line px-4 py-2">
          <input
            type="search"
            aria-label="Search the log"
            placeholder="Search the log"
            value={typed}
            onChange={(ev) => setTyped(ev.target.value)}
            onKeyDown={(ev) => {
              if (ev.key !== "Enter") return;
              ev.preventDefault();
              move(ev.shiftKey ? -1 : 1);
            }}
            className={cx(inputClass, "w-52")}
          />
          {words && (
            <>
              <span data-field="found" role="status" className="text-ink-2">
                {hits.length === 0
                  ? "Not found"
                  : nth >= 0
                    ? `${(nth + 1).toLocaleString("en-GB")} of ${hits.length.toLocaleString("en-GB")}`
                    : `${hits.length.toLocaleString("en-GB")} ${hits.length === 1 ? "line" : "lines"}`}
              </span>
              <Button aria-label="Previous match" disabled={hits.length === 0} onClick={() => move(-1)}>
                ↑
              </Button>
              <Button aria-label="Next match" disabled={hits.length === 0} onClick={() => move(1)}>
                ↓
              </Button>
            </>
          )}
          {e.line !== undefined && <Button onClick={() => goTo(e.line!)}>First error</Button>}
          <label className="flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={wrap}
              onChange={(ev) => {
                setWrap(ev.target.checked);
                v.measure();
              }}
            />
            Wrap long lines
          </label>
          <span className="ml-auto flex flex-wrap items-center gap-2">
            {copied && (
              <span role="status" className="text-xs text-muted">
                {copied}
              </span>
            )}
            {/* Only on https and on this computer do browsers let a page copy. */}
            {"clipboard" in navigator && <Button onClick={() => void copy()}>Copy</Button>}
            <Button onClick={save}>Download</Button>
          </span>
        </div>
      )}
      <div
        ref={box}
        data-field="log"
        role="log"
        aria-label="The step's log"
        tabIndex={0}
        onScroll={(e) => {
          // Only scrolling up stops following: a log that grows faster than
          // the view moves would otherwise look like the person scrolled.
          const el = e.currentTarget;
          if (el.scrollTop + el.clientHeight >= el.scrollHeight - ROW * 2) atBottom.current = true;
          else if (el.scrollTop < lastTop.current - 1) atBottom.current = false;
          lastTop.current = el.scrollTop;
        }}
        className={cx("max-h-log overflow-auto bg-subtle font-mono text-xs", empty && "hidden")}
      >
        <div style={{ height: v.getTotalSize(), position: "relative", minWidth: "100%" }}>
          {v.getVirtualItems().map((item) => {
            const line = lines.current[item.index];
            if (!line) return null;
            return (
              <div
                key={item.index}
                ref={wrap ? v.measureElement : undefined}
                data-index={item.index}
                data-line={item.index}
                aria-current={item.index === at || undefined}
                className={cx(
                  "absolute left-0 min-w-full px-2",
                  wrap ? "w-full wrap-anywhere whitespace-pre-wrap" : "whitespace-pre",
                  line.stream === "stderr" && "text-bad-ink",
                  item.index === at && "bg-selected",
                )}
                style={{ top: item.start, height: wrap ? undefined : ROW, lineHeight: `${ROW}px` }}
              >
                <Marked text={line.text} words={words} />
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}

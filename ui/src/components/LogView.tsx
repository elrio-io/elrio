// A step's log: only the visible lines are drawn (TanStack Virtual), so a
// 64 MiB log scrolls. Lines arrive in batches, and the view stays at the
// newest line unless the person has scrolled up.
import { useVirtualizer } from "@tanstack/react-virtual";
import { useEffect, useRef, useState } from "react";
import { readLog, type LogLine } from "../api/client";

interface Line {
  stream: "stdout" | "stderr";
  text: string;
  /** Still waiting for the rest of this line. */
  open: boolean;
}

const ROW = 18;

export function LogView({ run, step, attempt, follow }: { run: string; step: string; attempt?: string; follow: boolean }) {
  const lines = useRef<Line[]>([]);
  const [count, setCount] = useState(0);
  const [end, setEnd] = useState<LogLine | null>(null);
  const [error, setError] = useState<string>();
  const box = useRef<HTMLDivElement>(null);
  const atBottom = useRef(true);
  const lastTop = useRef(0);

  useEffect(() => {
    lines.current = [];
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

  const v = useVirtualizer({
    count,
    getScrollElement: () => box.current,
    estimateSize: () => ROW,
    overscan: 30,
  });

  useEffect(() => {
    if (atBottom.current && count > 0) v.scrollToIndex(count - 1, { align: "end" });
  }, [count, v]);

  return (
    <div>
      <p className="border-b border-line px-4 py-2 text-xs text-muted">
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
        className="h-log overflow-auto bg-subtle font-mono text-xs"
      >
        {end?.type === "end" && count === 0 && <p className="px-2 py-2 font-sans text-sm text-muted">This step printed nothing.</p>}
        <div style={{ height: v.getTotalSize(), position: "relative", minWidth: "100%" }}>
          {v.getVirtualItems().map((item) => {
            const line = lines.current[item.index];
            if (!line) return null;
            return (
              <div
                key={item.index}
                data-line={item.index}
                className={`absolute left-0 px-2 whitespace-pre ${line.stream === "stderr" ? "text-bad-ink" : ""}`}
                style={{ top: item.start, height: ROW, lineHeight: `${ROW}px` }}
              >
                {line.text || " "}
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}

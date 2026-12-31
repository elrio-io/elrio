// A button that opens a list to tick things in, such as the statuses that a
// table is narrowed to, or its columns. The button says what is chosen, and
// each choice may say how many rows it would give.
import { useId, useState, type ReactNode } from "react";
import { cx } from "../../lib/cx";
import { useOpen } from "../../lib/useOpen";
import { Button } from "./Button";

/** A list that opens under its button, and along the bottom of a phone, where
 * it would run off the side. It still needs a side to line up with. */
export const OPEN_LIST =
  "fixed inset-x-2 bottom-2 z-30 max-h-box-tall overflow-y-auto rounded-lg border border-line-strong bg-surface p-1.5 text-sm shadow-lg sm:absolute sm:top-full sm:bottom-auto sm:mt-1 sm:w-64";

export interface Choice {
  value: string;
  label: string;
  /** What the button says when it is chosen, if not its label. */
  said?: string;
  /** How many rows it would give. */
  count?: number;
}

/** From this many choices on, the list has a box to find one in. */
const MANY = 8;

export function FilterMenu({
  label,
  choices,
  chosen,
  onChange,
  any,
  plain = false,
  children,
}: {
  /** What it narrows by, such as "Status". */
  label: string;
  choices: Choice[];
  chosen: string[];
  onChange: (chosen: string[]) => void;
  /** Only one can be chosen; this is the entry that chooses nothing, such as
   * "Any date". */
  any?: string;
  /** The button never says what is chosen: for a list where something always
   * is, such as the columns. */
  plain?: boolean;
  /** Under the choices, such as two dates to fill in. */
  children?: ReactNode;
}) {
  const { open, setOpen, box, button } = useOpen();
  const [find, setFind] = useState("");
  /** Whether the list lines up with the button's right side, for want of room
   * on that side. */
  const [end, setEnd] = useState(false);
  const id = useId();
  // What an address asks for is shown, though nothing here offers it.
  const unknown = chosen.filter((v) => !choices.some((c) => c.value === v)).map((value): Choice => ({ value, label: value }));
  const all = [...choices, ...unknown];
  const words = all.filter((c) => chosen.includes(c.value)).map((c) => c.said ?? c.label);
  const used = !plain && chosen.length > 0;
  const shown = all.filter((c) => c.label.toLowerCase().includes(find.trim().toLowerCase()));
  const toggle = () => {
    const at = button.current?.getBoundingClientRect();
    // The list is 16rem wide.
    setEnd(!!at && at.left + 272 > window.innerWidth);
    setFind("");
    setOpen(!open);
  };
  const row = "flex items-center gap-2 rounded-md px-2 py-1.5 hover:bg-subtle";
  return (
    <div ref={box} data-component="FilterMenu" className="relative min-w-0">
      <button
        ref={button}
        type="button"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={toggle}
        className={cx(
          "inline-flex max-w-60 items-center gap-1.5 rounded-md border px-3 py-1.5 font-medium",
          used ? "border-accent bg-selected text-selected-ink" : "border-line-strong bg-surface text-ink hover:bg-subtle",
        )}
      >
        <span className="truncate">{used ? `${label}: ${words.length > 2 ? `${words.length} chosen` : words.join(", ")}` : label}</span>
        <span aria-hidden="true">▾</span>
      </button>
      {open && (
        <div
          id={id}
          role="group"
          aria-label={label}
          className={cx(
            OPEN_LIST,
            end ? "sm:right-0 sm:left-auto" : "sm:right-auto sm:left-0",
          )}
        >
          {all.length >= MANY && !plain && (
            <input
              type="search"
              aria-label={`Find in ${label}`}
              placeholder="Find"
              value={find}
              onChange={(e) => setFind(e.target.value)}
              className="mb-1 w-full rounded-md border border-line-strong bg-surface px-2 py-1.5"
            />
          )}
          {any && (
            <label className={row}>
              <input type="radio" name={id} checked={chosen.length === 0} onChange={() => onChange([])} />
              {any}
            </label>
          )}
          {shown.map((c) => {
            const on = chosen.includes(c.value);
            return (
              <label key={c.value} className={row}>
                <input
                  type={any ? "radio" : "checkbox"}
                  name={any ? id : undefined}
                  checked={on}
                  onChange={() => onChange(any ? [c.value] : on ? chosen.filter((v) => v !== c.value) : [...chosen, c.value])}
                />
                <span className="min-w-0 wrap-anywhere">{c.label}</span>
                {c.count !== undefined && (
                  <span className="ml-auto text-muted tabular-nums">
                    {c.count.toLocaleString("en-US")}
                    <span className="sr-only"> {c.count === 1 ? "row" : "rows"}</span>
                  </span>
                )}
              </label>
            );
          })}
          {shown.length === 0 && <p className="px-2 py-1.5 text-muted">{all.length === 0 ? "Nothing to choose from yet." : "Nothing is called that."}</p>}
          {children}
          {used && !any && (
            <Button variant="quiet" onClick={() => onChange([])}>
              Clear
            </Button>
          )}
        </div>
      )}
    </div>
  );
}

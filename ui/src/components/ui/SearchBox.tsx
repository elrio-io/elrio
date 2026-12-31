// A box to search a list with. It asks for what is typed once the typing
// pauses, because each change asks the server or changes the address.
import { useEffect, useRef, useState } from "react";

export function SearchBox({
  label,
  placeholder,
  value,
  onChange,
}: {
  /** What it searches, for screen readers, such as "Search by name or title". */
  label: string;
  placeholder: string;
  value: string;
  onChange: (v: string) => void;
}) {
  const [text, setText] = useState(value);
  // What this box asked for last: another value came from elsewhere, such as
  // "Clear all".
  const sent = useRef(value);
  const change = useRef(onChange);
  change.current = onChange;
  useEffect(() => {
    if (value === sent.current) return;
    sent.current = value;
    setText(value);
  }, [value]);
  useEffect(() => {
    if (text.trim() === sent.current) return;
    const wait = setTimeout(() => {
      sent.current = text.trim();
      change.current(sent.current);
    }, 300);
    return () => clearTimeout(wait);
  }, [text]);
  return (
    <input
      data-component="SearchBox"
      type="search"
      aria-label={label}
      placeholder={placeholder}
      value={text}
      onChange={(e) => setText(e.target.value)}
      className="min-w-0 flex-1 basis-32 rounded-md border border-line-strong bg-surface px-2 py-1.5 text-sm text-ink"
    />
  );
}

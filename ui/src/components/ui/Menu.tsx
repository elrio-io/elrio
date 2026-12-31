// The less-used things that can be done on a page, behind one "⋯" button.
import { useEffect, useRef, useState } from "react";

export interface MenuItem {
  label: string;
  onChoose: () => void;
}

export function Menu({ label = "More", items }: { label?: string; items: MenuItem[] }) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open) return;
    const elsewhere = (e: Event) => {
      if (!box.current?.contains(e.target as Node)) setOpen(false);
    };
    const escape = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      setOpen(false);
      button.current?.focus();
    };
    // Leaving with Tab closes it too, as a press outside it does.
    document.addEventListener("pointerdown", elsewhere);
    document.addEventListener("focusin", elsewhere);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", elsewhere);
      document.removeEventListener("focusin", elsewhere);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);
  if (items.length === 0) return null;
  return (
    <div ref={box} data-component="Menu" className="relative">
      <button
        ref={button}
        type="button"
        aria-label={label}
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        className="inline-flex items-center rounded-md border border-line-strong bg-surface px-2.5 py-1.5 font-medium text-ink hover:bg-subtle"
      >
        <span aria-hidden="true">⋯</span>
      </button>
      {open && (
        <ul aria-label={label} className="absolute right-0 z-20 mt-1 w-56 rounded-lg border border-line-strong bg-surface py-1">
          {items.map((i) => (
            <li key={i.label}>
              <button
                type="button"
                onClick={() => {
                  setOpen(false);
                  i.onChoose();
                }}
                className="w-full px-3 py-1.5 text-left hover:bg-subtle"
              >
                {i.label}
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

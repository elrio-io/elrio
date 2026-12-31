// A list that opens under its button: a press elsewhere, Escape, or leaving
// it with Tab closes it.
import { useEffect, useRef, useState } from "react";

export function useOpen() {
  const [open, setOpen] = useState(false);
  /** Whether the list lines up with the button's right side, because on that
   * side of it there is no room. */
  const [end, setEnd] = useState(false);
  /** Around the button and the list. */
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
  /** Opens it, or closes it. */
  const toggle = () => {
    const at = button.current?.getBoundingClientRect();
    // The list is 16rem wide.
    setEnd(!!at && at.left + 272 > window.innerWidth);
    setOpen(!open);
  };
  return { open, setOpen, toggle, end, box, button };
}

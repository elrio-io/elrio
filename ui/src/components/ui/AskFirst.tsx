// A question over the page before something that is hard to undo, such as
// removing a person: what will happen, the button that does it, and one that
// changes nothing. Escape changes nothing either.
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { cx } from "../../lib/cx";
import { Problem } from "../common";
import { Button } from "./Button";

export interface Question {
  /** Such as "Remove Ana Ruiz?". */
  title: string;
  /** What happens then. */
  children: ReactNode;
  /** The button that does it, such as "Remove the account". */
  yes: string;
  /** The button that changes nothing. */
  no?: string;
  /** Does it. When it fails, the question stays open and says why. */
  act: () => Promise<unknown>;
}

export function AskFirst({ title, children, yes, no = "Keep it as it is", act, onClose, modal = true }: Question & {
  onClose: () => void;
  /** Off on the style guide, where it lies in the page. */
  modal?: boolean;
}) {
  const box = useRef<HTMLDialogElement>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const id = useId();
  useEffect(() => {
    if (!modal) return;
    const dialog = box.current;
    dialog?.showModal();
    return () => dialog?.close();
  }, [modal]);
  const go = async () => {
    setBusy(true);
    setError(undefined);
    try {
      await act();
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
      setBusy(false);
    }
  };
  return (
    <dialog
      ref={box}
      open={modal ? undefined : true}
      data-component="AskFirst"
      aria-labelledby={id}
      onCancel={(e) => {
        // Escape, but not while it is being done.
        e.preventDefault();
        if (!busy) onClose();
      }}
      onClose={() => {
        // A second Escape closes it whatever `onCancel` says. While it is
        // being done it opens again, to say so if that fails.
        const dialog = box.current;
        if (!modal || !dialog || dialog.open) return;
        if (busy) dialog.showModal();
        else onClose();
      }}
      className={cx("w-full max-w-md rounded-lg border border-line-strong bg-surface p-5 text-sm text-ink backdrop:bg-canvas/80", modal ? "m-auto" : "static")}
    >
      <div className="grid gap-3">
        <h2 id={id} className="text-md font-semibold wrap-anywhere">
          {title}
        </h2>
        <div className="grid gap-2 wrap-anywhere text-ink-2">{children}</div>
        {error && <Problem error={error} />}
        <div className="flex flex-wrap justify-end gap-2">
          <Button variant="quiet" autoFocus={modal} disabled={busy} onClick={onClose}>
            {no}
          </Button>
          <Button disabled={busy} onClick={() => void go()}>
            {yes}
          </Button>
        </div>
      </div>
    </dialog>
  );
}

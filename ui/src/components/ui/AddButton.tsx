// The button that opens a form for adding something, so
// that the page opens on what is there already.
import { useState, type ReactNode } from "react";
import { Button } from "./Button";

export interface Adding {
  open: boolean;
  /** Whether the form was open before: the button then takes the keyboard back. */
  closed: boolean;
  start: () => void;
  stop: () => void;
}

/** Whether a page's form for adding something is open. */
export function useAdding(): Adding {
  const [state, setState] = useState({ open: false, closed: false });
  return { ...state, start: () => setState({ open: true, closed: false }), stop: () => setState({ open: false, closed: true }) };
}

export function AddButton({ adding, secondary, children }: { adding: Adding; /** Not what a person came to the page to do. */ secondary?: boolean; children: ReactNode }) {
  // Drawn afresh when the form closes: `autoFocus` counts only then.
  return (
    <span data-component="AddButton">
      <Button key={String(adding.closed)} variant={secondary ? "secondary" : "primary"} autoFocus={adding.closed} disabled={adding.open} onClick={adding.start}>
        {children}
      </Button>
    </span>
  );
}

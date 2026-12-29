// A main column and a side panel beside it, which stack when there is no
// room, such as a list and the details of what is chosen in it.
import type { ReactNode } from "react";

export function Split({ main, side }: { main: ReactNode; side: ReactNode }) {
  return (
    <div data-component="Split" className="flex flex-wrap items-start gap-4">
      <div className="min-w-0" style={{ flex: "999 1 32rem" }}>
        {main}
      </div>
      <div className="min-w-0" style={{ flex: "1 1 20rem" }}>
        {side}
      </div>
    </div>
  );
}

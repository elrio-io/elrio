// What a list shows, kept in the page's address, so that it can be bookmarked
// or sent to someone, and is the same after going back to it.
import { useSearchParams } from "react-router";
import type { Order } from "../components/ui/DataTable";

export const PAGE_SIZES = [25, 50, 100];

/** The address's parameters, and a way to change some of them. */
export function useAddress() {
  const [at, setAt] = useSearchParams();
  const change = (some: Record<string, string | string[] | undefined>) =>
    setAt(
      (old) => {
        const next = new URLSearchParams(old);
        for (const [k, v] of Object.entries(some)) {
          const all = (Array.isArray(v) ? v : [v ?? ""]).filter(Boolean);
          // One value keeps its place in the address.
          if (all.length === 1) next.set(k, all[0] ?? "");
          else {
            next.delete(k);
            for (const one of all) next.append(k, one);
          }
        }
        return next;
      },
      // Going back leaves the list, and doesn't undo its filters one by one.
      { replace: true },
    );
  return [at, change] as const;
}

/** An order as a word, such as `-took` for the largest first. */
export const orderWord = (o: Order) => `${o.down ? "-" : ""}${o.by}`;

/** The order that a word asks for, by one of `columns`. */
export function orderOf(word: string | null, columns: string[], usual: Order): Order {
  const down = word?.startsWith("-") ?? false;
  const by = (down ? word?.slice(1) : word) ?? "";
  return columns.includes(by) ? { by, down } : usual;
}

/** The page asked for, from 1. */
export const pageOf = (word: string | null) => Math.max(1, Math.floor(Number(word)) || 1);
export const sizeOf = (word: string | null, usual: number) => PAGE_SIZES.find((n) => String(n) === word) ?? usual;

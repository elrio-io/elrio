// A page that has nothing to show: what is not there or went wrong, with a
// way on.
import { ApiError } from "../api/client";
import { Problem } from "./common";
import { Button } from "./ui/Button";
import { PageHeader } from "./ui/PageHeader";

export function ErrorPage({
  error,
  what,
  name,
  on,
}: {
  /** What the server answered; nothing when no such page exists. */
  error?: Error;
  /** What the address names, such as "run". */
  what: string;
  /** What the address calls it, such as "rnaseq-99". */
  name: string;
  /** Where to go from here. */
  on: { label: string; to: string };
}) {
  const missing = !error || (error instanceof ApiError && (error.status === 404 || error.status === 400));
  return (
    <section className="grid gap-4">
      <PageHeader title={missing ? `${what.charAt(0).toUpperCase()}${what.slice(1)} not found` : "This page could not be loaded"} />
      {missing ? (
        <p data-field="not-found" className="max-w-prose wrap-anywhere text-ink-2">
          There is no {what} here called <span className="font-mono text-ink">{name}</span>. If somebody sent you this address, ask them to check it.
        </p>
      ) : (
        <Problem error={error} />
      )}
      <div>
        <Button to={on.to}>{on.label}</Button>
      </div>
    </section>
  );
}

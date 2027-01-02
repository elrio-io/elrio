// What one project may use of the team's own S3 buckets, on the project's page
// (ARCHITECTURE.md §18). An admin connects and disconnects.
import { useState, type FormEvent } from "react";
import { allowed, connectBucket, disconnectBucket, getBuckets, type Permissions } from "../api/client";
import type { BucketConnection, Buckets } from "../api/types";
import { useFetch } from "../api/useFetch";
import { Mono, Problem } from "./common";
import { AddButton, useAdding } from "./ui/AddButton";
import { AskFirst, type Question } from "./ui/AskFirst";
import { Button } from "./ui/Button";
import { Card } from "./ui/Card";
import { Field, inputClass } from "./ui/Field";
import { ScrollTable } from "./ui/ScrollTable";

const idOf = (c: BucketConnection) => `${c.place} ${c.to.type}`;

export function BucketsCard({ projectKey, permissions }: { projectKey: string; permissions: Permissions | undefined }) {
  const buckets = useFetch("buckets", (signal) => getBuckets(signal));
  const manage = allowed(permissions, "connect-data");
  const adding = useAdding();
  const [asking, setAsking] = useState<Question>();
  const rows = (buckets.data?.connected ?? []).filter((c) => c.to.type === "everyone" || c.to.key === projectKey);
  const names = buckets.data?.buckets ?? [];
  const remove = (c: BucketConnection) =>
    setAsking({
      title: `Disconnect ${c.place}?`,
      children: (
        <p>
          {c.to.type === "everyone" ? "New runs, in this project and every other, can then no longer read it" : "New runs in this project can then no longer read it"}
          , unless it is also connected in another way. Runs that have started go on, and the files stay where they are.
        </p>
      ),
      yes: "Disconnect it",
      act: () => disconnectBucket(c).then(buckets.reload),
    });
  return (
    <Card
      title="Your S3 buckets"
      flush
      actions={manage && names.length > 0 && <AddButton adding={adding} secondary>Connect a bucket</AddButton>}
    >
      <div data-field="project-buckets">
        <p className="px-4 py-3 text-ink-2">
          What this project's runs can read of your team's own buckets.
          {manage && names.length === 0 && buckets.data && (
            <>
              {" "}
              This server has none yet.{" "}
              <a className="text-link hover:underline" href="https://elrio.io/your-buckets.html">
                How to add one
              </a>
            </>
          )}
        </p>
        {manage && adding.open && buckets.data && (
          <Connect
            projectKey={projectKey}
            buckets={buckets.data}
            onDone={() => {
              adding.stop();
              buckets.reload();
            }}
          />
        )}
        {buckets.error && <Problem error={buckets.error} />}
        {buckets.data && (
          <ScrollTable
            label="Your S3 buckets"
            height="none"
            rows={rows}
            rowKey={idOf}
            rowProps={(c) => ({ "data-place": c.place })}
            empty="No bucket is connected to this project."
            columns={[
              { key: "place", label: "Place", narrow: "title", width: 3, cell: (c) => <Mono>{c.place}</Mono> },
              { key: "to", label: "Who can use it", width: 1.2, cell: (c) => (c.to.type === "everyone" ? "Everyone" : "This project") },
              ...(manage
                ? [
                    {
                      key: "remove",
                      label: "",
                      align: "end" as const,
                      width: 0.8,
                      cell: (c: BucketConnection) => (
                        <Button variant="quiet" aria-label={`Disconnect ${c.place}`} onClick={() => remove(c)}>
                          Disconnect
                        </Button>
                      ),
                    },
                  ]
                : []),
            ]}
          />
        )}
        {asking && <AskFirst {...asking} onClose={() => setAsking(undefined)} />}
      </div>
    </Card>
  );
}

function Connect({ projectKey, buckets, onDone }: { projectKey: string; buckets: Buckets; onDone: () => void }) {
  const [bucket, setBucket] = useState(buckets.buckets[0] ?? "");
  const [folder, setFolder] = useState("");
  const [everyone, setEveryone] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const connect = async () => {
    setBusy(true);
    setError(undefined);
    const inside = folder.trim().replace(/^\/+|\/+$/g, "");
    try {
      await connectBucket({
        place: `s3://${bucket}/${inside && `${inside}/`}`,
        to: everyone ? { type: "everyone" } : { type: "project", key: projectKey },
      });
      onDone();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
      setBusy(false);
    }
  };
  return (
    <form
      className="grid justify-items-start gap-3 border-t border-line p-4"
      onSubmit={(e: FormEvent) => {
        e.preventDefault();
        void connect();
      }}
    >
      <div className="flex flex-wrap items-start gap-3">
        <Field id="connect-bucket" label="Bucket">
          <select id="connect-bucket" className={inputClass} value={bucket} onChange={(e) => setBucket(e.target.value)}>
            {buckets.buckets.map((b) => (
              <option key={b} value={b}>
                {b}
              </option>
            ))}
          </select>
        </Field>
        <Field id="connect-folder" label="Folder in it" hint="Such as client-a/. Leave empty for the whole bucket.">
          <input id="connect-folder" className={inputClass} value={folder} onChange={(e) => setFolder(e.target.value)} />
        </Field>
      </div>
      <label className="flex items-center gap-1.5">
        <input type="checkbox" checked={everyone} onChange={(e) => setEveryone(e.target.checked)} />
        Let everyone use it, in any project or none
      </label>
      {error && <Problem error={error} />}
      <Button type="submit" disabled={busy || bucket === ""}>
        Connect it
      </Button>
    </form>
  );
}

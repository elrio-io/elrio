// A stored file: where it came from, the file itself, and a download. Its
// address is /files/<fingerprint>. Each input links to its own file page,
// so a result can be followed back to its source.
import { Link, useParams } from "react-router";
import { downloadUrl, getFile, getProvenance, runAddress, runName, type Provenance } from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { bytes, verdictWords, when } from "../lib/format";

const SHOWN = 1 << 20;

type Producer = Provenance["producers"][number];
const nameOf = (p: Producer) => runName({ run_id: p.run_id, number: p.run_number });
const addressOf = (p: Producer) => runAddress({ run_id: p.run_id, number: p.run_number });

function Contents({ digest }: { digest: string }) {
  const file = useFetch(`file:${digest}`, (signal) => getFile(digest, SHOWN, signal));
  if (file.error) return <Problem error={file.error} />;
  if (!file.data) return <Loading />;
  if ("folder" in file.data) {
    return (
      <Card title="A folder">
        <ul data-field="folder" className="grid max-h-text gap-0.5 overflow-y-auto">
          {file.data.folder.entries.map((e) => (
            <li key={e.name}>
              <Link to={`/files/${e.digest}`} className="font-mono text-link">
                {e.name}
                {e.kind === "dir" ? "/" : ""}
              </Link>{" "}
              <span className="text-muted">{e.kind === "dir" ? "folder" : bytes(e.size)}</span>
            </li>
          ))}
        </ul>
      </Card>
    );
  }
  const { text, truncated, size } = file.data;
  const binary = text.includes("\u0000");
  return (
    <Card title={<>The file{size != null && <span className="ml-2 text-xs font-normal text-muted">{bytes(size)}</span>}</>}>
      {binary ? (
        <p className="text-muted">Not text, so it is not shown here. Download it to open it.</p>
      ) : (
        <>
          <pre data-field="text" className="max-h-text overflow-auto rounded-md bg-subtle p-3 font-mono text-xs">
            {text}
          </pre>
          {truncated && <p className="mt-2 text-xs text-muted">Only the first {bytes(SHOWN)} is shown.</p>}
        </>
      )}
    </Card>
  );
}

export function File() {
  const { digest = "" } = useParams();
  const prov = useFetch(`prov:${digest}`, (signal) => getProvenance(digest, false, signal));
  if (prov.error) return <ErrorPage error={prov.error} what="file" name={digest} on={{ label: "See all runs", to: "/" }} />;
  // Every run that made it was rejected or superseded: say so before anyone
  // downloads it.
  const producers = prov.data?.producers ?? [];
  const unwanted = producers.every((p) => p.run_verdict && p.run_verdict.type !== "accepted") ? producers[0] : undefined;
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[{ label: "Runs", to: "/" }, { label: "File" }]}
        title="File"
        actions={
          <span data-field="download">
            <Button href={downloadUrl(digest)} download>
              Download
            </Button>
          </span>
        }
        facts={[<span className="break-all"><Mono>{digest}</Mono></span>]}
      />
      {unwanted?.run_verdict && (
        <Banner
          tone={unwanted.run_verdict.type === "rejected" ? "bad" : "warn"}
          title={`The run that made this file, ${nameOf(unwanted)}, was ${unwanted.run_verdict.type}${unwanted.run_verdict.type === "rejected" ? `: ${unwanted.run_verdict.reason}` : " by another run"}`}
        />
      )}
      <Card title="Where it came from">
        {!prov.data && <Loading />}
        {prov.data && prov.data.producers.length === 0 && (
          <p data-field="source">A source file: an input of a run, not made by any step.</p>
        )}
        {prov.data?.producers.map((p) => (
          <div key={`${p.run_id}:${p.step}`} data-field="producer" className="mb-3 rounded-md border border-line bg-subtle p-3 last:mb-0">
            <p>
              Made by step{" "}
              <Link to={`${addressOf(p)}/steps/${p.step.replace(/\[(.*)\]$/, "/$1")}`} className="font-mono text-link" data-field="producer-step">
                {p.step}
              </Link>{" "}
              in run{" "}
              <Link to={addressOf(p)} data-made-by={p.run_id} className="font-mono text-link">
                {nameOf(p)}
              </Link>
              , {when(p.committed_at_ms)}
              {p.as_outputs.length > 0 && <>, as its output {p.as_outputs.join(", ")}</>}.
            </p>
            {p.run_verdict && (
              <p className="mt-1">
                Verdict on that run:{" "}
                <span data-field="producer-verdict" className="font-semibold text-ink">
                  {verdictWords(p.run_verdict, () => "another run")}
                </span>
              </p>
            )}
            {Object.keys(p.params).length > 0 && (
              <p className="mt-1">
                Settings:{" "}
                {Object.entries(p.params).map(([k, v]) => (
                  <span key={k} className="mr-3 font-mono">
                    {k}={JSON.stringify(v)}
                  </span>
                ))}
              </p>
            )}
            <h3 className="mt-2 font-semibold">Inputs</h3>
            <ul className="grid gap-0.5">
              {Object.entries(p.inputs).flatMap(([name, input]) =>
                input.items.map((item) => (
                  <li key={`${name}:${item.digest}`} data-field="input">
                    <span className="font-mono">{name}</span> ({item.stage_as}):{" "}
                    {item.digest === digest ? (
                      // A step whose output is its input byte for byte: the
                      // same file, so following it would go round in circles.
                      <span className="text-muted">the same bytes as this file</span>
                    ) : (
                      <Link to={`/files/${item.digest}`} className="font-mono text-link break-all">
                        {item.digest}
                      </Link>
                    )}
                  </li>
                )),
              )}
            </ul>
          </div>
        ))}
      </Card>
      <Contents digest={digest} />
    </section>
  );
}

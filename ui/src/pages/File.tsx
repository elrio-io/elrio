// A stored file: its name, the file itself, where it came from, and a
// download. Its address is /files/<fingerprint>, and `?run=`, `step` and `in`
// (the folders on the way) say where a person came from, because the same
// bytes may have been made many times. Each input links to its own file
// page, so a result can be followed back to its source.
import { Link, useParams, useSearchParams } from "react-router";
import {
  downloadUrl,
  fileAddress,
  getFile,
  getProvenance,
  getRun,
  runAddress,
  runKey,
  runName,
  stepPath,
  type Program,
  type Provenance,
  type RunView,
} from "../api/client";
import { useFetch } from "../api/useFetch";
import { Loading, Mono } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { FileContents, useFile } from "../components/FileContents";
import { Software } from "../components/Software";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { verdictWords, when } from "../lib/format";

type Producer = Provenance["producers"][number];
const nameOf = (p: Producer) => runName({ run_id: p.run_id, number: p.run_number });
const addressOf = (p: Producer) => runAddress({ run_id: p.run_id, number: p.run_number });
/** The end of a path or an `s3://` address. */
const lastPart = (path: string) => path.replace(/\/+$/, "").split("/").at(-1) ?? path;

function programOf(p: Producer): Program {
  return "container" in p.executor ? { type: "container", image: p.image, ...p.executor.container } : { type: "process" };
}

/** The file in the run a person came from: what the run calls it there. */
function inRun(v: RunView, digest: string, step: string | null) {
  const made = Object.values(v.steps).flatMap((s) => s.outputs.filter((o) => o.digest === digest).map((o) => ({ s, o })));
  const one = made.find(({ s }) => s.name === step) ?? made[0];
  if (one) return { step: one.s.name, name: one.o.file_name || one.o.name, deleted: one.o.deleted === true };
  const source = v.sources?.find((s) => s.digest === digest);
  if (source) return { name: lastPart(source.location), source };
  // A samplesheet built in the launch form is kept under its fingerprint.
  const sheet = Object.entries(v.samplesheets ?? {}).find(([, location]) => location.endsWith(`/${digest}.csv`));
  return sheet && { name: `${sheet[0]}.csv`, source: { name: sheet[0], location: sheet[1] } };
}

function Made({ p, digest }: { p: Producer; digest: string }) {
  const inputs = Object.entries(p.inputs).flatMap(([name, input]) => input.items.map((item) => ({ name, item })));
  return (
    <div data-field="producer" className="mb-3 rounded-md border border-line bg-subtle p-3 last:mb-0">
      <p>
        Made by step{" "}
        <Link to={`${addressOf(p)}/steps/${stepPath(p.step)}`} className="font-mono text-link" data-field="producer-step">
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
      <p className="mt-1">
        Software: <Software program={programOf(p)} whole />
      </p>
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
      {p.tables?.map((t) => (
        <p key={`${t.step}:${t.output}`} data-field="planned-from" className="mt-1">
          Runs over the table{" "}
          <Link to={fileAddress(t.digest, { run: runKey({ run_id: p.run_id, number: p.run_number }), step: t.step })} title={t.digest} className="font-mono text-link">
            {t.output}
          </Link>
          , which step <Mono>{t.step}</Mono> made.
        </p>
      ))}
      <h3 className="mt-2 font-semibold">Inputs</h3>
      <ul className="grid max-h-box gap-0.5 overflow-y-auto">
        {inputs.map(({ name, item }) => (
          <li key={`${name}:${item.stage_as}`} data-field="input">
            <span className="font-mono">{name}</span>:{" "}
            {item.digest === digest ? (
              // A step whose output is its input byte for byte: the same
              // file, so following it would go round in circles.
              <>
                {lastPart(item.stage_as)} <span className="text-muted">(the same bytes as this file)</span>
              </>
            ) : (
              <Link to={fileAddress(item.digest, { run: runKey({ run_id: p.run_id, number: p.run_number }) })} title={item.digest} className="font-mono text-link wrap-anywhere">
                {lastPart(item.stage_as)}
              </Link>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}

export function File() {
  const { digest = "" } = useParams();
  const [from] = useSearchParams();
  const [run, step] = [from.get("run"), from.get("step")];
  const folders = from.get("in")?.split(".") ?? [];
  const file = useFile(digest);
  const prov = useFetch(`prov:${digest}`, (signal) => getProvenance(digest, false, signal));
  // Without the run or a folder the page still says everything it can.
  const cameFrom = useFetch(`file-run:${run ?? ""}`, async (signal) => ({ run: run ? await getRun(run, signal).catch(() => undefined) : undefined }));
  const listings = useFetch(`file-folders:${folders.join(".")}`, (signal) => Promise.all(folders.map((f) => getFile(f, 1, signal).catch(() => undefined))));
  if (prov.error) return <ErrorPage error={prov.error} what="file" name={digest} on={{ label: "See all runs", to: "/" }} />;
  // A name that comes a moment later would make the page jump.
  if (!prov.data || !cameFrom.data || !listings.data) return <Loading />;
  // An address is only what somebody says: the run, and each folder on the
  // way, must hold what it leads to, or the page would tell a history that
  // never happened.
  const path = [...folders, digest];
  const outer = cameFrom.data.run && inRun(cameFrom.data.run, path[0] ?? digest, step);
  const names = listings.data.map((l, i) => (l && "folder" in l ? l.folder.entries.find((e) => e.digest === path[i + 1])?.name : undefined));
  const here = outer && names.every((n) => n !== undefined) ? outer : undefined;
  const v = here && cameFrom.data.run;
  const madeHere = here?.step;
  const deleted = here !== undefined && "deleted" in here && here.deleted === true;
  // The one a person came from first: it made the file in that run, or in
  // the one that run reused it from.
  const mine = (p: Producer) => v !== undefined && (p.run_id === v.run_id || p.reused_by.includes(v.run_id));
  const producers = [...prov.data.producers.filter(mine), ...prov.data.producers.filter((p) => !mine(p))];
  const first = producers[0];
  const name = (here && (names.at(-1) ?? here.name)) || first?.file_name || undefined;
  const madeBy = v ? madeHere : first?.step;
  const at = v ?? (first && { run_id: first.run_id, number: first.run_number });
  // The run a person came from decides whether to use the file, when that
  // run made it and somebody judged it. Otherwise a file is fine if any
  // run that made it is.
  const judged = madeHere && v?.verdict && v.verdict.verdict.type !== "cleared" ? v.verdict.verdict : undefined;
  const unwanted = judged
    ? judged.type !== "accepted" && v && { name: runName(v), verdict: judged }
    : first?.run_verdict && producers.every((p) => p.run_verdict && p.run_verdict.type !== "accepted" && p.run_verdict.type !== "cleared") && { name: nameOf(first), verdict: first.run_verdict };
  const isFolder = file.data && "folder" in file.data;
  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[
          { label: "Runs", to: "/" },
          ...(at ? [{ label: <Mono>{runName(at)}</Mono>, to: runAddress(at) }] : []),
          ...(at && madeBy ? [{ label: <Mono>{madeBy}</Mono>, to: `${runAddress(at)}/steps/${stepPath(madeBy)}` }] : []),
          ...(here && v
            ? folders.map((f, i) => ({
                label: <Mono>{i === 0 ? here.name : names[i - 1]}</Mono>,
                to: fileAddress(f, { run: runKey(v), step: madeHere, folders: folders.slice(0, i) }),
              }))
            : []),
          { label: isFolder ? "Folder" : "File" },
        ]}
        title={name ? <span className="font-mono wrap-anywhere">{name}</span> : "File"}
        tab={[name ?? "File", at && runName(at)].filter(Boolean).join(" · ")}
        actions={
          !isFolder && !file.error && (
            <span data-field="download">
              <Button href={downloadUrl(digest, name)} download>
                Download
              </Button>
            </span>
          )
        }
        facts={[
          <span className="wrap-anywhere">
            Fingerprint <Mono>{digest}</Mono>
          </span>,
        ]}
      />
      {unwanted && unwanted.verdict.type !== "accepted" && unwanted.verdict.type !== "cleared" && (
        <Banner
          tone={unwanted.verdict.type === "rejected" ? "bad" : "warn"}
          title={`The run that made this file, ${unwanted.name}, was ${unwanted.verdict.type}${unwanted.verdict.type === "superseded" ? " by another run" : unwanted.verdict.reason ? `: ${unwanted.verdict.reason}` : ""}`}
        />
      )}
      {isFolder && deleted && v && <Banner tone="warn" title={`The files in this folder were deleted when ${runName(v)} was cleaned up`} />}
      <FileContents
        deleted={deleted}
        key={digest}
        file={file}
        digest={digest}
        name={name ?? "File"}
        addressOf={(d) => (v ? fileAddress(d, { run: runKey(v), step: madeHere, folders: path }) : fileAddress(d))}
      />
      <Card title="Where it came from">
        {producers.length === 0 && (
          <p data-field="source">
            {v && madeHere ? (
              <>
                From the folder <Mono>{here.name}</Mono>, which step{" "}
                <Link to={`${runAddress(v)}/steps/${stepPath(madeHere)}`} className="font-mono text-link">
                  {madeHere}
                </Link>{" "}
                made in run{" "}
                <Link to={runAddress(v)} className="font-mono text-link">
                  {runName(v)}
                </Link>
                .
              </>
            ) : here?.source ? (
              <>
                {folders.length > 0 ? "From a folder that is an input" : "An input"} of <Mono>{v && runName(v)}</Mono>, called {here.source.name} there and read from <Mono>{here.source.location}</Mono>. No step made it.
              </>
            ) : (
              "No step made this as a file of its own. It is an input of a run, or a file in a folder that a step made."
            )}
          </p>
        )}
        {producers.slice(0, 1).map((p) => (
          <Made key={`${p.run_id}:${p.step}`} p={p} digest={digest} />
        ))}
        {producers.length > 1 && (
          <details data-field="others" className="mt-3">
            <summary className="text-link">
              {producers.length === 2 ? "Another step made" : `${producers.length - 1} other steps made`} exactly the same file
            </summary>
            <div className="mt-2">
              {producers.slice(1).map((p) => (
                <Made key={`${p.run_id}:${p.step}`} p={p} digest={digest} />
              ))}
            </div>
          </details>
        )}
      </Card>
    </section>
  );
}

// Every pipeline in the catalogue: its versions, which is the default,
// where each came from, and what a launch of it needs.
import { useState, type FormEvent } from "react";
import { addVersion, allowed, getPermissions, listPipelines, whyNotStart, type PipelineListing } from "../api/client";
import type { LaunchOption, PipelineSource } from "../api/types";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";

export function source(s: PipelineSource): string {
  if (s.type === "local") return `the folder ${s.path}`;
  const folder = s.folder ? `//${s.folder}` : "";
  return `${s.repository}${folder}, ${s.asked_for} (commit ${s.commit.slice(0, 12)})`;
}

/** What a run of a pipeline needs, and what the pipeline brings itself. */
function Needs({ options }: { options: LaunchOption[] }) {
  const sheets = options.filter((o) => o.samplesheet != null).length;
  const list = (some: LaunchOption[], a: string) =>
    some.map((o, i) => (
      <span key={o.option}>
        {i > 0 && (i === some.length - 1 ? " and " : ", ")}
        {o.samplesheet == null ? (
          <Mono>{o.option.replace(/^--/, "")}</Mono>
        ) : (
          <>
            {a}samplesheet{" "}
            {sheets > 1 && (
              <>
                <Mono>{o.samplesheet}</Mono>{" "}
              </>
            )}
            (columns <Mono>{(o.columns ?? []).map((c) => c.name).join(", ")}</Mono>)
          </>
        )}
      </span>
    ));
  const needed = options.filter((o) => o.must_be_given);
  const own = options.filter((o) => !o.must_be_given);
  return (
    <p data-field="needs" className="text-ink-2">
      {needed.length > 0 ? <>A run needs {list(needed, "a ")}.</> : "A run needs nothing from you."}
      {own.length > 0 && <> The pipeline has its own {list(own, "")}, which you can replace.</>}
    </p>
  );
}

/** What a pipeline says it does: its default version's words, else its
 * newest's. */
function described(p: PipelineListing): string | null | undefined {
  return (p.versions.find((v) => v.default) ?? p.versions[p.versions.length - 1])?.description;
}

function Versions({ p, start }: { p: PipelineListing; start: boolean }) {
  return (
    <ul>
      {p.versions.map((v) => {
        const at = `/pipelines/${encodeURIComponent(p.name)}/${encodeURIComponent(v.version)}`;
        return (
          <li key={v.version} data-version={v.version} className="grid gap-1 border-b border-line px-4 py-3 last:border-b-0">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
              <span className="font-mono font-semibold">{v.version}</span>
              {v.default && <Badge tone="ok">default</Badge>}
              {v.retired && <Badge tone="wait">retired</Badge>}
              <div className="ml-auto flex flex-wrap gap-2">
                <Button variant="quiet" to={at}>
                  Graph of steps
                </Button>
                {start && !v.retired && !v.error && <Button to={`${at}/start`}>Start a run</Button>}
              </div>
            </div>
            <p className="text-xs wrap-anywhere text-muted">From {source(v.source)}</p>
            {v.error ? (
              <p className="wrap-anywhere text-bad-ink">Cannot be launched: {v.error}</p>
            ) : (
              <Needs options={v.options} />
            )}
          </li>
        );
      })}
    </ul>
  );
}

/** Fetches a version from git and adds it, for those who may publish
 * versions; its images start building at once. */
function AddVersion({ onAdded, onCancel }: { onAdded: (what: string) => void; onCancel: () => void }) {
  const [name, setName] = useState("");
  const [version, setVersion] = useState("");
  const [from, setFrom] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    try {
      const added = await addVersion(name.trim(), version.trim(), from.trim());
      if ("summary" in added) {
        onAdded(`Waiting for a person to approve it on Requests: ${added.summary}`);
      } else {
        const building = added.building?.length ?? 0;
        onAdded(
          `Added ${added.name} ${added.version}${added.default ? ", the default" : ""}.` +
            (building > 0 ? ` Building ${building === 1 ? "its image" : `its ${building} images`}: see Builds.` : ""),
        );
      }
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
      setBusy(false);
    }
  };
  return (
    <Card title="Add a version">
      <form data-field="add-version" onSubmit={(e) => void submit(e)} className="grid gap-3 p-4">
        <p className="text-ink-2">
          elrio fetches the version from git, checks that it loads, and keeps a copy, so that every run of it runs the same files. Then it builds the
          images its scripts need.
        </p>
        <div className="grid gap-3 sm:grid-cols-2">
          <Field id="add-name" label="Pipeline" hint="A new name adds a new pipeline.">
            <input id="add-name" autoFocus className={inputClass} value={name} required onChange={(e) => setName(e.target.value)} />
          </Field>
          <Field id="add-version-number" label="Version" hint="Such as 1.0.">
            <input id="add-version-number" className={inputClass} value={version} required onChange={(e) => setVersion(e.target.value)} />
          </Field>
        </div>
        <Field id="add-source" label="From git" hint="The repository, its folder and a tag: git@github.com:example/pipelines.git//rnaseq@rnaseq-v1.0">
          <input id="add-source" className={`${inputClass} font-mono`} value={from} required onChange={(e) => setFrom(e.target.value)} />
        </Field>
        <div className="flex flex-wrap items-center gap-3">
          <Button variant="primary" type="submit" disabled={busy || !name.trim() || !version.trim() || !from.trim()}>
            {busy ? "Fetching…" : "Add"}
          </Button>
          <Button onClick={onCancel} disabled={busy}>
            Cancel
          </Button>
        </div>
        {error && <Problem error={error} />}
      </form>
    </Card>
  );
}

export function Pipelines() {
  const pipelines = useFetch("pipelines", (signal) => listPipelines(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const mayAdd = !!permissions.data?.adds_versions && allowed(permissions.data, "publish-version");
  const start = !!permissions.data && whyNotStart(permissions.data) !== "role";
  const adding = useAdding();
  const [added, setAdded] = useState<string>();
  const n = pipelines.data?.length ?? 0;
  return (
    <section className="grid gap-4">
      <PageHeader
        title="Pipelines"
        facts={pipelines.data ? [`${n} ${n === 1 ? "pipeline" : "pipelines"} in the catalogue`] : []}
        actions={mayAdd && <AddButton adding={adding}>Add a version</AddButton>}
      />
      {mayAdd && adding.open && (
        <AddVersion
          onAdded={(what) => {
            setAdded(what);
            adding.stop();
            pipelines.reload();
          }}
          onCancel={adding.stop}
        />
      )}
      {added && !adding.open && (
        <p data-field="version-added" role="status" className="text-ink-2">
          {added}
        </p>
      )}
      {pipelines.error && <Problem error={pipelines.error} />}
      {!pipelines.data && !pipelines.error && <Loading />}
      {pipelines.data?.length === 0 && (
        <Card>
          <p className="text-muted">
            No pipelines yet. Add one with <Mono>elrio pipelines add</Mono>.
          </p>
        </Card>
      )}
      {pipelines.data?.map((p) => (
        <div key={p.name} data-pipeline={p.name}>
          <Card title={<span className="font-mono">{p.name}</span>} flush>
            {described(p) && (
              <p data-field="description" className="border-b border-line px-4 py-3 wrap-anywhere">
                {described(p)}
              </p>
            )}
            <Versions p={p} start={start} />
          </Card>
        </div>
      ))}
    </section>
  );
}

// Every pipeline in the catalogue, a row to each. Its versions and the rest
// are on its own page.
import { useState, type FormEvent } from "react";
import { Link } from "react-router";
import { addVersion, allowed, getPermissions, listPipelines, runChoices, whyNotStart, type PipelineListing } from "../api/client";
import type { RunPipeline } from "../api/types";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { AddButton, useAdding } from "../components/ui/AddButton";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { ScrollTable } from "../components/ui/ScrollTable";
import { cx } from "../lib/cx";
import { day } from "../lib/format";
import { pipelineAddress } from "../lib/pipeline";

/** The version its page opens at: the default, else the newest. */
const opens = (p: PipelineListing) => p.versions.find((v) => v.default) ?? p.versions[p.versions.length - 1];

function Rows({ pipelines, ran, start }: { pipelines: PipelineListing[]; ran: RunPipeline[] | undefined; start: boolean }) {
  const runs = (p: PipelineListing) => ran && (ran.find((r) => r.name === p.name)?.versions ?? []);
  return (
    <Card label="Pipelines" flush>
      <ScrollTable
        label="Pipelines"
        height="none"
        rows={pipelines}
        rowKey={(p) => p.name}
        rowProps={(p) => ({ "data-pipeline": p.name })}
        columns={[
          {
            key: "name",
            label: "Name",
            narrow: "title",
            width: 3,
            cell: (p) => {
              const v = opens(p);
              const what = v?.description;
              return (
                <span className="grid gap-0.5">
                  {v ? (
                    <Link to={pipelineAddress(p.name, v.version)} className="font-mono font-semibold wrap-anywhere text-ink hover:underline">
                      {p.name}
                    </Link>
                  ) : (
                    <span className="font-mono font-semibold wrap-anywhere">{p.name}</span>
                  )}
                  <span data-field="description" className={cx("wrap-anywhere", what ? "text-ink-2" : "text-muted")}>
                    {what || "No description"}
                  </span>
                </span>
              );
            },
          },
          {
            key: "default",
            label: "Default version",
            cell: (p) => {
              const v = p.versions.find((x) => x.default);
              return (
                <span data-field="default-version" className="wrap-anywhere">
                  {v ? v.version : <span className="text-muted">None</span>}
                  {v?.error && (
                    <span className="block text-bad-ink" title={v.error}>
                      Cannot be launched
                    </span>
                  )}
                </span>
              );
            },
          },
          {
            key: "last",
            label: "Last run",
            width: 1.3,
            cell: (p) => {
              const ran = runs(p);
              const last = Math.max(0, ...(ran ?? []).map((r) => r.last_ms));
              return (
                <span data-field="last-run" className={last ? "text-ink-2" : "text-muted"}>
                  {last ? day(last) : ran ? "Never" : "…"}
                </span>
              );
            },
          },
          {
            key: "runs",
            label: "Runs",
            width: 0.5,
            align: "end",
            cell: (p) => (
              <span data-field="runs" className="tabular-nums">
                {runs(p)?.reduce((n, r) => n + r.runs, 0) ?? "…"}
              </span>
            ),
          },
          {
            key: "actions",
            label: "",
            width: start ? 1.8 : 1,
            align: "end",
            narrow: "whole",
            cell: (p) => {
              const v = start && p.versions.find((x) => x.default && !x.retired && !x.error);
              return (
                <span className="flex flex-wrap gap-2 @xl:justify-end">
                  <Button to={`/?${new URLSearchParams({ pipeline: p.name }).toString()}`} aria-label={`View runs of ${p.name}`}>
                    View runs
                  </Button>
                  {v && <Button to={`${pipelineAddress(p.name, v.version)}/start`}>New run</Button>}
                </span>
              );
            },
          },
        ]}
      />
    </Card>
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
  const choices = useFetch("run-choices:{}", (signal) => runChoices({}, signal));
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
        actions={
          <>
            <Button to="/builds">Image builds</Button>
            {mayAdd && <AddButton adding={adding}>Add a version</AddButton>}
          </>
        }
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
      {choices.error && <Problem error={choices.error} />}
      {!!pipelines.data?.length && <Rows pipelines={pipelines.data} ran={choices.data?.pipelines} start={start} />}
    </section>
  );
}

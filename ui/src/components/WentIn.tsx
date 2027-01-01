// What went into a run: the files it read, what was chosen for it, and each step's settings and
// software, so that two runs of one pipeline can be told apart.
import { Link } from "react-router";
import { fileAddress, runKey, type Program, type RunView, type StepView } from "../api/client";
import { bytes } from "../lib/format";
import { settingWords } from "../lib/pipeline";
import { inPipeline } from "../lib/run";
import { Software } from "./Software";
import { Card } from "./ui/Card";
import { Facts } from "./ui/Facts";

function Files({ v, files }: { v: RunView; files: RunView["sources"] }) {
  return (
    <ul className="grid max-h-box gap-1 overflow-y-auto">
      {files?.map((f) => (
        <li key={f.name} data-source={f.name} className="grid gap-x-4 sm:grid-cols-4">
          <span className="font-semibold wrap-anywhere">{f.name}</span>
          <span className="min-w-0 sm:col-span-3">
            {f.digest ? (
              <Link to={fileAddress(f.digest, { run: runKey(v) })} title={f.location} className="font-mono text-link wrap-anywhere">
                {inPipeline(f.location) ?? f.location}
              </Link>
            ) : (
              <span className="font-mono wrap-anywhere text-ink-2">{f.location}</span>
            )}
            <span className="ml-2 text-muted">
              {[inPipeline(f.location) && "part of the pipeline", f.size != null && bytes(f.size)].filter(Boolean).join(", ")}
            </span>
          </span>
        </li>
      ))}
    </ul>
  );
}

export function WentIn({ v, order, groups }: { v: RunView; order: string[]; groups: Map<string, StepView[]> }) {
  const sources = v.sources ?? [];
  // A samplesheet's files are called `<samplesheet>/<row>/<column>/<number>`.
  const own = sources.filter((s) => !s.name.includes("/"));
  const listed = sources.filter((s) => s.name.includes("/"));
  const steps = order.filter((g) => v.settings?.[g]);
  const chosen = Object.entries(v.chosen ?? {});
  if (sources.length === 0 && steps.length === 0 && chosen.length === 0) return null;
  const programs = (g: string): Program[] => {
    const all = (groups.get(g) ?? []).flatMap((s) => (s.program ? [s.program] : []));
    return [...new Map(all.map((p) => [JSON.stringify(p), p])).values()];
  };
  return (
    <div data-field="went-in" className="min-w-0">
      <Card title="What went into it">
        <div className="grid gap-4">
          {own.length > 0 && (
            <div className="grid gap-1">
              <h3 className="text-xs text-muted">Inputs</h3>
              <Files v={v} files={own} />
            </div>
          )}
          {listed.length > 0 && (
            <details>
              <summary className="text-link">
                {listed.length === 1 ? "1 file" : `${listed.length.toLocaleString("en-GB")} files`} named in the samplesheet
              </summary>
              <div className="mt-2">
                <Files v={v} files={listed} />
              </div>
            </details>
          )}
          {chosen.length > 0 && (
            <div data-field="chosen" className="grid gap-1">
              <h3 className="text-xs text-muted">Settings</h3>
              <Facts
                facts={chosen.map(([name, s]) => ({
                  label: <span className="font-mono text-ink">{name}</span>,
                  value: (
                    <span data-setting={name}>
                      <span className={s.value === s.default ? "font-mono" : "font-mono font-semibold"}>{settingWords(s.value)}</span>
                      {s.value !== s.default && (
                        <span className="text-muted"> {s.default != null ? `changed from ${settingWords(s.default)}` : "chosen for this run"}</span>
                      )}
                    </span>
                  ),
                }))}
              />
            </div>
          )}
          {steps.length > 0 && (
            <dl className="grid gap-3">
              {steps.map((g) => {
                const settings = Object.entries(v.settings?.[g] ?? {});
                return (
                  <div key={g} data-went-in={g} className="grid gap-0.5">
                    <dt className="font-mono font-semibold">{g}</dt>
                    {settings.length > 0 && (
                      <dd className="flex flex-wrap gap-x-4 font-mono text-ink-2">
                        {settings.map(([k, value]) => (
                          <span key={k} className="wrap-anywhere">
                            {k} = {value === null ? <span className="font-sans text-muted">differs from row to row</span> : String(value)}
                          </span>
                        ))}
                      </dd>
                    )}
                    {programs(g).map((p) => (
                      <dd key={JSON.stringify(p)} className="text-ink-2">
                        <Software program={p} />
                      </dd>
                    ))}
                  </div>
                );
              })}
            </dl>
          )}
        </div>
      </Card>
    </div>
  );
}

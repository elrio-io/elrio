// The launch wizard (ARCHITECTURE.md §15): its steps come from the pipeline, a step per table named
// after its input, Inputs for its other files, then Review and Start. Each
// file is an s3:// location typed or browsed or, for a table whose
// pipeline allows it, built from a folder. Next waits until a step is complete; Review checks
// everything and links each problem back to its step. Start asks which
// analysis the run joins, if any (`?analysis=N` chooses it in advance), and
// otherwise which project, remembering the last one, and for a title.
import { useState } from "react";
import { useNavigate, useParams, useSearchParams } from "react-router";
import {
  getPipeline,
  allowed,
  getPermissions,
  listAnalyses,
  listFolder,
  listProjects,
  previewLaunch,
  startLaunch,
  type LaunchPreview,
  type LaunchProblem,
} from "../api/client";
import type { LaunchOption, S3Folder } from "../api/types";
import { useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { missing, missingWords, SheetBuilder, toCsv, type Sheet } from "../components/SheetBuilder";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { bytes } from "../lib/format";
import { cx } from "../lib/cx";

const S3_EXAMPLE = "s3://lab-data/2026-11-10/samples.csv";

/** The project last chosen on this browser, a convenience only; "" is no
 * project. */
const LAST_PROJECT = "elrio:last-project";

function lastProject(): string {
  try {
    return localStorage.getItem(LAST_PROJECT) ?? "";
  } catch {
    return "";
  }
}

function rememberProject(key: string) {
  try {
    localStorage.setItem(LAST_PROJECT, key);
  } catch {
    // Not kept: the form starts with no project next time.
  }
}

/** The option a problem belongs to, by its input or samplesheet. */
function optionOf(options: LaunchOption[], p: LaunchProblem): string | undefined {
  const o = options.find(
    (o) => (p.input != null && o.input === p.input) || (p.samplesheet != null && o.samplesheet === p.samplesheet),
  );
  return o?.option.replace(/^--/, "");
}

/** The folder part of a location: up to its last `/`. */
function folderOf(location: string): string {
  return location.slice(0, location.lastIndexOf("/") + 1);
}

function Browser({ start, onChoose }: { start: string; onChoose: (location: string) => void }) {
  const [at, setAt] = useState(start);
  const folder = useFetch(`folder:${at}`, (signal) => listFolder(at, signal));
  const f: S3Folder | undefined = folder.data;
  return (
    <div className="rounded-md border border-line bg-surface p-2">
      <p className="mb-1 text-xs wrap-anywhere text-muted">{at}</p>
      {folder.error && <Problem error={folder.error} />}
      {!f && !folder.error && <Loading />}
      {f && (
        <ul aria-label="Files" className="grid max-h-box gap-0.5 overflow-y-auto">
          {at.replace(/^s3:\/\/[^/]+\//, "") !== "" && (
            <li>
              <button type="button" className="text-link" onClick={() => setAt(folderOf(at.slice(0, -1)))}>
                ↑ up
              </button>
            </li>
          )}
          {f.folders.map((sub) => (
            <li key={sub}>
              <button type="button" className="text-link" onClick={() => setAt(sub)}>
                {sub.slice(at.length)}
              </button>
            </li>
          ))}
          {f.files.map((file) => (
            <li key={file.location}>
              <button type="button" className="text-left hover:text-link" onClick={() => onChoose(file.location)}>
                {file.name} <span className="text-muted">({bytes(file.size)})</span>
              </button>
            </li>
          ))}
          {f.folders.length + f.files.length === 0 && <li className="text-muted">This folder is empty.</li>}
        </ul>
      )}
      {!!f?.not_listed && (
        <p className="mt-1 text-muted">{f.not_listed.toLocaleString("en-GB")} more not shown. Type the address instead.</p>
      )}
    </div>
  );
}

function OptionField({
  option,
  value,
  problems,
  onChange,
  pipeline,
  sheet,
  onSheet,
}: {
  option: LaunchOption;
  value: string;
  problems: string[];
  onChange: (v: string) => void;
  pipeline: string;
  /** null: give a file; undefined or a sheet: build one. */
  sheet: Sheet | undefined | null;
  onSheet: (s: Sheet | undefined | null) => void;
}) {
  const name = option.option.replace(/^--/, "");
  const building = option.samplesheet != null && option.from_folder != null && sheet !== null;
  const id = `option-${name}`;
  const [browsing, setBrowsing] = useState<string>();
  const browse = () => {
    const from = value.startsWith("s3://") ? folderOf(value) : "";
    setBrowsing(from.length > "s3://".length ? from : undefined);
  };
  const hint = `${option.samplesheet ? "A table, one row per task, as a CSV file. " : ""}${
    option.default != null ? `Leave empty to use the pipeline's own ${option.default}.` : "Required."
  }`;
  return (
    <Field id={id} option={name} label={name} hint={hint} problems={problems}>
      {option.samplesheet != null && option.from_folder != null && (
        <div role="radiogroup" aria-label={`How to give ${name}`} className="flex flex-wrap gap-x-4 gap-y-1">
          <label className="flex items-center gap-1.5">
            <input type="radio" name={`mode-${name}`} checked={!building} onChange={() => onSheet(null)} />
            Use a CSV file
          </label>
          <label className="flex items-center gap-1.5">
            <input type="radio" name={`mode-${name}`} checked={building} onChange={() => onSheet(undefined)} />
            Build it from a folder of FASTQ files
          </label>
        </div>
      )}
      {building && <SheetBuilder pipeline={pipeline} option={name} sheet={sheet ?? undefined} onChange={onSheet} />}
      <div className={cx("flex gap-2", building && "hidden")}>
        <input
          id={id}
          type="text"
          value={value}
          onChange={(e) => onChange(e.target.value)}
          placeholder={option.samplesheet ? S3_EXAMPLE : "s3://…"}
          aria-invalid={problems.length > 0}
          aria-describedby={`${id}-hint`}
          className={cx(inputClass, "flex-1")}
        />
        <Button onClick={browse}>Browse</Button>
      </div>
      {!building && browsing !== undefined && (
        <Browser
          key={browsing}
          start={browsing}
          onChoose={(l) => {
            onChange(l);
            setBrowsing(undefined);
          }}
        />
      )}
    </Field>
  );
}

function Preview({ p, options }: { p: LaunchPreview; options: LaunchOption[] }) {
  // A table by the name of its input, as the wizard's step calls it.
  const nameOf = (table: string) => options.find((o) => o.samplesheet === table)?.option.replace(/^--/, "") ?? table;
  return (
    <div data-field="preview" className="grid gap-2">
      {Object.entries(p.keys).map(([table, keys]) => (
        <p key={table}>
          <span className="font-semibold">
            <Mono>{nameOf(table)}</Mono>: {keys.length} {keys.length === 1 ? "row" : "rows"}
          </span>
          : {keys.length > 6 ? `${keys.slice(0, 6).join(", ")} and ${keys.length - 6} more` : keys.join(", ")}
        </p>
      ))}
      <ul className="grid gap-0.5 text-ink-2">
        {p.steps.map((s) => (
          <li key={s.step} data-step={s.step}>
            <Mono>{s.step}</Mono> runs {s.count === 1 ? "once" : `${s.count} times`}
          </li>
        ))}
      </ul>
      <details>
        <summary className="cursor-pointer text-ink-2">
          {p.files.length} file{p.files.length === 1 ? "" : "s"} to read, {bytes(p.files.reduce((t, f) => t + f.size, 0))}
        </summary>
        <ul className="mt-1 grid max-h-box gap-0.5 overflow-y-auto">
          {p.files.map((f) => (
            <li key={f.input} className="text-xs wrap-anywhere">
              <Mono>{f.location}</Mono> <span className="text-muted">({bytes(f.size)})</span>
            </li>
          ))}
        </ul>
      </details>
    </div>
  );
}

interface WizardStep {
  key: string;
  label: string;
  /** The options this step gives. */
  options: LaunchOption[];
}

const nameOf = (o: LaunchOption) => o.option.replace(/^--/, "");

/** The wizard's steps for a pipeline's options: one per table, named after
 * its input, one for every other input, then Review and Start. */
function stepsFor(options: LaunchOption[]): WizardStep[] {
  const sheets = options.filter((o) => o.samplesheet != null);
  const inputs = options.filter((o) => o.samplesheet == null);
  return [
    ...sheets.map((o) => ({ key: `sheet:${nameOf(o)}`, label: nameOf(o), options: [o] })),
    ...(inputs.length ? [{ key: "inputs", label: "Inputs", options: inputs }] : []),
    { key: "review", label: "Review", options: [] },
    { key: "start", label: "Start", options: [] },
  ];
}

export function Launch() {
  const { name = "", version = "default" } = useParams();
  const navigate = useNavigate();
  const view = useFetch(`pipeline:${name}:${version}`, (signal) => getPipeline(name, version, signal));
  const [at, setAt] = useState(0);
  const [values, setValues] = useState<Record<string, string>>({});
  const [sheets, setSheets] = useState<Record<string, Sheet | undefined | null>>({});
  const [problems, setProblems] = useState<Record<string, string[]>>({});
  const [general, setGeneral] = useState<string[]>([]);
  const [preview, setPreview] = useState<LaunchPreview>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const [chosen, setChosen] = useState(lastProject);
  const [title, setTitle] = useState("");
  const analyses = useFetch("analyses", (signal) => listAnalyses(signal));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  // Without logins, the server's own switch decides (`can_start`); with
  // them, the person's role too.
  const mayStart = !permissions.data?.account || allowed(permissions.data, "start-run");
  const [search] = useSearchParams();
  const [analysisChosen, setAnalysisChosen] = useState(search.get("analysis") ?? "");
  const v = view.data;
  // A remembered project that is gone falls back to none.
  const project = projects.data && !projects.data.some((p) => p.key === chosen) ? "" : chosen;
  // An analysis that does not exist falls back to none.
  const analysis = analyses.data?.find((a) => String(a.number) === analysisChosen);
  if (view.error) return <Problem error={view.error} />;
  if (!v) return <Loading />;
  const label = `${v.name}@${v.version}`;
  const graph = `/pipelines/${encodeURIComponent(v.name)}/${encodeURIComponent(v.version)}`;
  const steps = stepsFor(v.options);
  const step = steps[Math.min(at, steps.length - 1)] ?? steps[0];
  const stepOf = (option: string) => steps.findIndex((s) => s.options.some((o) => nameOf(o) === option));

  const edit = (option: string, value: string) => {
    setValues((vs) => ({ ...vs, [option]: value }));
    setPreview(undefined);
  };

  /** What is wrong with an option before anything is sent, and what to send. */
  const local = (o: LaunchOption): { problem?: string; given?: string; built?: string } => {
    const n = nameOf(o);
    if (o.samplesheet != null && n in sheets && sheets[n] !== null) {
      const sheet = sheets[n];
      if (!sheet || sheet.rows.length === 0) return { problem: "Build the rows from a folder first, and keep at least one row" };
      const gap = missing(sheet);
      return gap ? { problem: missingWords(gap) } : { built: toCsv(sheet) };
    }
    const value = (values[n] ?? "").trim();
    if (value === "") return o.default != null ? {} : { problem: `${n} must be given` };
    if (!value.startsWith("s3://")) return { problem: `Give an s3:// location, such as ${S3_EXAMPLE}` };
    return { given: value };
  };

  const review = async () => {
    setBusy(true);
    setError(undefined);
    setPreview(undefined);
    setGeneral([]);
    const given: Record<string, string> = {};
    const built: Record<string, string> = {};
    for (const o of v.options) {
      const l = local(o);
      if (l.given) given[nameOf(o)] = l.given;
      if (l.built) built[nameOf(o)] = l.built;
    }
    try {
      const got = await previewLaunch(label, given, built);
      if ("problems" in got) {
        const byField: Record<string, string[]> = {};
        const rest: string[] = [];
        for (const p of got.problems.problems) {
          const n = optionOf(v.options, p);
          if (n) (byField[n] ??= []).push(p.message);
          else rest.push(p.message);
        }
        setProblems(byField);
        setGeneral(rest);
      } else {
        setProblems({});
        setPreview(got.preview);
      }
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const goTo = (i: number) => {
    setAt(i);
    if (steps[i]?.key === "review") void review();
  };

  const onNext = () => {
    if (!step) return;
    const mine: Record<string, string[]> = {};
    for (const o of step.options) {
      const p = local(o).problem;
      if (p) mine[nameOf(o)] = [p];
    }
    setProblems((all) => {
      const kept = { ...all };
      for (const o of step.options) delete kept[nameOf(o)];
      return { ...kept, ...mine };
    });
    if (Object.keys(mine).length > 0) return;
    if (step.key === "review" && !preview) return;
    goTo(at + 1);
  };

  const start = async () => {
    if (!preview) return;
    setBusy(true);
    setError(undefined);
    try {
      const run = await startLaunch(preview.preview, analysis ? { analysis: analysis.number, title } : { project, title });
      if (!analysis) rememberProject(project);
      navigate(`/runs/${run}`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const reviewProblems = Object.entries(problems).flatMap(([option, list]) => list.map((message) => ({ option, message })));
  const rows = preview ? Object.values(preview.keys).flat().length : 0;
  const nextStep = steps[at + 1];
  const field = (o: LaunchOption) => (
    <OptionField
      key={o.option}
      option={o}
      value={values[nameOf(o)] ?? ""}
      problems={problems[nameOf(o)] ?? []}
      onChange={(value) => edit(nameOf(o), value)}
      pipeline={label}
      sheet={nameOf(o) in sheets ? sheets[nameOf(o)] : null}
      onSheet={(s) => {
        setSheets((all) => ({ ...all, [nameOf(o)]: s }));
        setPreview(undefined);
      }}
    />
  );

  return (
    <section className="grid gap-4">
      <PageHeader
        crumbs={[{ label: "Pipelines", to: "/pipelines" }, { label: `${v.name} ${v.version}`, to: graph }]}
        title={`Start ${v.name} ${v.version}`}
        actions={
          <ol data-field="steps" aria-label="Steps" className="flex flex-wrap items-center gap-1.5">
            {steps.map((s, i) => {
              const done = i < at;
              const here = i === at;
              return (
                <li key={s.key} data-step-name={s.label} aria-current={here ? "step" : undefined} className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={i > at}
                    onClick={() => goTo(i)}
                    className={cx(
                      "inline-flex items-center gap-1.5 text-xs whitespace-nowrap disabled:cursor-default",
                      here ? "font-semibold text-ink" : done ? "text-ok-ink hover:underline" : "text-muted",
                    )}
                  >
                    <span
                      aria-hidden="true"
                      className={cx(
                        "flex size-5 items-center justify-center rounded-full text-xs font-bold",
                        here ? "bg-accent text-on-accent" : done ? "bg-ok-soft text-ok-ink" : "border border-line-strong bg-surface text-muted",
                      )}
                    >
                      {done ? "✓" : i + 1}
                    </span>
                    {s.label}
                  </button>
                  {i < steps.length - 1 && <span aria-hidden="true" className={cx("h-0.5 w-4", done ? "bg-ok" : "bg-line")} />}
                </li>
              );
            })}
          </ol>
        }
      />
      {v.error && <Banner tone="bad" title={`This version cannot be launched: ${v.error}`} />}

      <div className="rounded-lg border border-line bg-surface">
        <div className="grid gap-5 p-6">
          {step?.key.startsWith("sheet:") && (
            <>
              <div>
                <h2 className="font-mono text-md font-semibold">{step.label}</h2>
                <p className="text-ink-2">
                  A table, one row per task: a CSV file in S3
                  {step.options[0]?.from_folder ? ", or rows built from a folder of FASTQ files" : ""}.
                </p>
              </div>
              {step.options.map(field)}
            </>
          )}
          {step?.key === "inputs" && (
            <>
              <div>
                <h2 className="text-md font-semibold">Inputs</h2>
                <p className="text-ink-2">The pipeline's other files. Leave one empty to use the pipeline's own.</p>
              </div>
              {step.options.map(field)}
            </>
          )}
          {step?.key === "review" && (
            <>
              <div>
                <h2 className="text-md font-semibold">Review</h2>
                <p className="text-ink-2">elrio checks every input. Nothing has started.</p>
              </div>
              {busy && <Loading />}
              {error && <Problem error={error} />}
              {!busy && (reviewProblems.length > 0 || general.length > 0) && (
                <Banner tone="bad" title={`${reviewProblems.length + general.length} ${reviewProblems.length + general.length === 1 ? "problem" : "problems"} to fix`}>
                  <ul data-field="problems">
                    {reviewProblems.map((p) => {
                      const i = stepOf(p.option);
                      return (
                        <li key={`${p.option}:${p.message}`} className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-bad-line px-4 py-2">
                          <Mono>{p.option}</Mono>
                          <span className="min-w-0 flex-1 wrap-anywhere text-ink-2">{p.message}</span>
                          {i >= 0 && (
                            <Button variant="quiet" onClick={() => setAt(i)}>
                              Fix in {steps[i]?.label}
                            </Button>
                          )}
                        </li>
                      );
                    })}
                    {general.map((m) => (
                      <li key={m} className="border-t border-bad-line px-4 py-2 text-ink-2">
                        {m}
                      </li>
                    ))}
                  </ul>
                </Banner>
              )}
              {preview && (
                <>
                  <Banner tone="ok" title="Every file found, nothing listed twice" />
                  <Preview p={preview} options={v.options} />
                  <ul className="grid gap-1">
                    {steps
                      .filter((s) => s.options.length > 0)
                      .map((s) => (
                        <li key={s.key} className="flex flex-wrap items-center justify-between gap-2 rounded-md bg-subtle px-3 py-1.5">
                          <span>
                            {s.label}:{" "}
                            {s.options
                              .map((o) => {
                                const n = nameOf(o);
                                const sheet = sheets[n];
                                if (sheet) return `${n} built from ${sheet.built.location}`;
                                return values[n]?.trim() ? `${n} ${values[n]?.trim()}` : `${n}, the pipeline's own`;
                              })
                              .join("; ")}
                          </span>
                          <Button variant="quiet" onClick={() => setAt(steps.indexOf(s))}>
                            Change
                          </Button>
                        </li>
                      ))}
                  </ul>
                </>
              )}
            </>
          )}
          {step?.key === "start" && preview && (
            <div className="grid justify-items-start gap-3">
              <h2 className="text-md font-semibold">Ready to start</h2>
              <p data-field="start-line" className="max-w-2xl text-md">
                Start {v.name} {v.version}
                {rows > 0 ? ` over ${rows} ${rows === 1 ? "row" : "rows"}` : ""}, reading {preview.files.length}{" "}
                {preview.files.length === 1 ? "file" : "files"} ({bytes(preview.files.reduce((t, f) => t + f.size, 0))}):{" "}
                {preview.steps.map((s) => `${s.step} ${s.count === 1 ? "once" : `${s.count} times`}`).join(", ")}.
              </p>
              <div className="grid w-full max-w-xl gap-3 sm:grid-cols-2">
                <Field id="launch-analysis" label="Analysis" hint="Optional: the question the run tries to answer.">
                  <select
                    id="launch-analysis"
                    className={inputClass}
                    value={analysis ? String(analysis.number) : ""}
                    onChange={(e) => setAnalysisChosen(e.target.value)}
                  >
                    <option value="">No analysis</option>
                    {(analyses.data ?? []).map((a) => (
                      <option key={a.number} value={String(a.number)}>
                        {a.number} · {a.name}
                      </option>
                    ))}
                  </select>
                </Field>
                {analysis ? (
                  <p data-field="launch-analysis-project" className="self-center text-ink-2">
                    {analysis.project
                      ? `In ${projects.data?.find((p) => p.key === analysis.project)?.name ?? analysis.project}, the analysis's project.`
                      : "In no project, as the analysis is in none."}
                  </p>
                ) : (
                  <Field id="launch-project" label="Project" hint="Optional: where the run is filed.">
                    <select id="launch-project" className={inputClass} value={project} onChange={(e) => setChosen(e.target.value)}>
                      <option value="">No project</option>
                      {(projects.data ?? []).map((p) => (
                        <option key={p.key} value={p.key}>
                          {p.name} ({p.key})
                        </option>
                      ))}
                    </select>
                  </Field>
                )}
                <Field id="launch-title" label="Title" hint="Optional: what the run is for.">
                  <input
                    id="launch-title"
                    type="text"
                    value={title}
                    maxLength={200}
                    onChange={(e) => setTitle(e.target.value)}
                    placeholder="Batch 3, GENCODE 46"
                    className={inputClass}
                  />
                </Field>
              </div>
              <p className="text-ink-2">
                The history will record that it was started from the web page. elrio checks every file once more before it starts, and the
                run's page opens.
              </p>
              {(preview.warnings ?? []).length > 0 && (
                <div data-field="launch-warnings" className="w-full max-w-2xl">
                  <Banner tone="warn" title="Before you start">
                    <ul className="grid gap-1 border-t border-warn-line px-4 py-2 text-ink-2">
                      {(preview.warnings ?? []).map((w) => (
                        <li key={w}>{w}</li>
                      ))}
                    </ul>
                  </Banner>
                </div>
              )}
              {(preview.waiting_for ?? []).length > 0 && (
                <div data-field="launch-waiting-for" className="w-full max-w-2xl">
                  <Banner tone="run" title="Images are being built">
                    <p className="border-t border-run-line px-4 py-2 text-ink-2">
                      {(preview.waiting_for ?? []).map((w) => w.steps.join(", ")).join("; ")} need{" "}
                      {(preview.waiting_for ?? []).length === 1 ? "an image" : "images"} that are being built now. If you start it, the run starts by
                      itself once they are built, and its page shows the builds meanwhile.
                    </p>
                  </Banner>
                </div>
              )}
              {!preview.can_start && (
                <Banner tone="run" title="Starting runs is switched off on this server">
                  <p className="border-t border-run-line px-4 py-2 text-ink-2">
                    This <Mono>elrio serve</Mono> was started without <Mono>--allow-launch</Mono>.
                  </p>
                </Banner>
              )}
              {error && <Problem error={error} />}
              {!mayStart && (
                <Banner tone="run" title="Your role does not start runs">
                  <p className="border-t border-run-line px-4 py-2 text-ink-2">Ask an admin for the role launch.</p>
                </Banner>
              )}
              <Button variant="primary" onClick={() => void start()} disabled={busy || !preview.can_start || !mayStart}>
                Start the run
              </Button>
            </div>
          )}
        </div>
        <div
          data-field="wizard-buttons"
          className="flex items-center gap-3 rounded-b-lg border-t border-line bg-surface px-6 py-3 md:sticky md:bottom-0"
        >
          <Button onClick={() => setAt(Math.max(0, at - 1))} disabled={at === 0}>
            Back
          </Button>
          <span className="text-xs text-muted">
            Step {at + 1} of {steps.length}
          </span>
          {nextStep && (
            <Button
              variant="primary"
              className="ml-auto"
              onClick={onNext}
              disabled={busy || (step?.key === "review" && !preview)}
            >
              {nextStep.key === "review" ? "Check and review ›" : `Next: ${nextStep.label} ›`}
            </Button>
          )}
        </div>
      </div>
    </section>
  );
}

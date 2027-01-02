// The launch wizard (ARCHITECTURE.md §15): its steps come from the pipeline, a step per table named
// after its input, Inputs for its other files, Settings (§4.6), then Review and Start. Each
// file is typed or browsed, in S3 or, where the server allows it, on the
// computer elrio runs on; or, for a table whose
// pipeline allows it, built from a folder. Next waits until a step is complete; Review checks
// everything and links each problem back to its step. Start asks which
// analysis the run joins, if any (`?analysis=N` chooses it in advance), and
// otherwise which project, remembering the last one, and for a title.
// `?like=<run>` fills it in with what that run was given. The step is in the
// address (`?step=`), so that the browser's Back goes to the step before, and
// what is filled in stays in this browser tab until the run starts.
import { useEffect, useRef, useState } from "react";
import { Link, useNavigate, useParams, useSearchParams } from "react-router";
import {
  fileText,
  getPipeline,
  getRun,
  runAddress,
  runName,
  whyNotStart,
  getPermissions,
  listAnalyses,
  listProjects,
  previewLaunch,
  startLaunch,
  type LaunchPreview,
  type LaunchProblem,
  type Permissions,
  type RunView,
} from "../api/client";
import type { LaunchOption, LaunchSetting, ParamValue, PipelineVersionView, SheetColumn, StepCount } from "../api/types";
import { isAway, useFetch } from "../api/useFetch";
import { Loading, Mono, Problem } from "../components/common";
import { ErrorPage } from "../components/ErrorPage";
import { browseFrom, FolderBrowser, isPlace, usePlaces } from "../components/FolderBrowser";
import { missing, missingWords, SheetBuilder, toCsv, type Sheet } from "../components/SheetBuilder";
import { Banner } from "../components/ui/Banner";
import { Button } from "../components/ui/Button";
import { Field, inputClass } from "../components/ui/Field";
import { PageHeader } from "../components/ui/PageHeader";
import { bytes } from "../lib/format";
import { cx } from "../lib/cx";
import { holds, inOrder, settingWords, takes } from "../lib/pipeline";
import { builtSheet, inPipeline } from "../lib/run";

const S3_EXAMPLE = "s3://lab-data/2026-11-10/samples.csv";
const LOCAL_EXAMPLE = "~/data/samples.csv";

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

/** What a person has filled in. */
interface Draft {
  values: Record<string, string>;
  /** By setting: what was chosen. The others have their defaults. */
  settings: Record<string, string>;
  sheets: Record<string, Sheet | undefined | null>;
  kept: Record<string, string>;
  project: string;
  analysis: string;
  title: string;
  /** Start was pressed, and no answer has come. */
  starting?: true;
}

function savedDraft(key: string): Draft | undefined {
  try {
    const text = sessionStorage.getItem(key);
    return text ? (JSON.parse(text) as Draft) : undefined;
  } catch {
    return undefined;
  }
}

function saveDraft(key: string, draft: string | undefined) {
  try {
    if (draft === undefined) sessionStorage.removeItem(key);
    else sessionStorage.setItem(key, draft);
  } catch {
    // Not kept: the form is empty after the page is left.
  }
}

/** The option a problem belongs to, by its input, samplesheet or setting. */
function optionOf({ options, settings = [] }: PipelineVersionView, p: LaunchProblem): string | undefined {
  const s = settings.find((s) => p.setting != null && s.name === p.setting);
  if (s) return nameOf(s);
  const o = options.find(
    (o) => (p.input != null && o.input === p.input) || (p.samplesheet != null && o.samplesheet === p.samplesheet),
  );
  return o?.option.replace(/^--/, "");
}

/** One setting: a list, a switch or a field, filled in with its default. */
function SettingField({
  setting: s,
  value,
  problems,
  onChange,
}: {
  setting: LaunchSetting;
  value: string;
  problems: string[];
  onChange: (v: string) => void;
}) {
  const id = `setting-${s.name}`;
  const own = s.default != null ? settingWords(s.default) : undefined;
  const input = { id, "aria-invalid": problems.length > 0, "aria-describedby": `${id}-hint` };
  const kinds = s.type === "choice" ? (s.choices ?? []) : ["yes", "no"];
  return (
    <Field
      id={id}
      option={nameOf(s)}
      label={s.name}
      problems={problems}
      hint={
        <>
          {s.description && (
            <span data-field="description" className="block text-sm wrap-anywhere text-ink">
              {s.description}
            </span>
          )}
          {(s.type === "number" || s.type === "options") && `${takes(s)}. `}
          {own === undefined ? "Required." : `The pipeline's own: ${own}.`}
        </>
      }
    >
      {s.type === "yes_no" && own !== undefined ? (
        <span className="flex items-center gap-2">
          <input {...input} type="checkbox" role="switch" checked={value === "yes"} onChange={(e) => onChange(e.target.checked ? "yes" : "no")} />
          <span aria-hidden="true">{value === "yes" ? "Yes" : "No"}</span>
        </span>
      ) : s.type === "choice" || s.type === "yes_no" ? (
        <select {...input} value={value} onChange={(e) => onChange(e.target.value)} className={inputClass}>
          {own === undefined && <option value="">Choose one</option>}
          {kinds.map((c) => (
            <option key={c}>{c}</option>
          ))}
        </select>
      ) : (
        <input
          {...input}
          type="text"
          inputMode={s.type === "number" ? "numeric" : undefined}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          className={inputClass}
        />
      )}
    </Field>
  );
}

function Columns({ columns, local }: { columns: SheetColumn[]; local: boolean }) {
  return (
    <div data-field="columns" className="grid gap-1 rounded-md bg-subtle px-3 py-2">
      <p>Its first line must name these columns:</p>
      <ul className="grid gap-1">
        {columns.map((c) => (
          <li key={c.name} data-column={c.name} className="text-ink-2">
            <span className="font-mono font-semibold text-ink">{c.name}</span>: {holds(c, local)}
          </li>
        ))}
      </ul>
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
  kept,
  onReplace,
  was,
  local,
}: {
  option: LaunchOption;
  value: string;
  problems: string[];
  onChange: (v: string) => void;
  pipeline: string;
  /** null: give a file; undefined or a sheet: build one. */
  sheet: Sheet | undefined | null;
  onSheet: (s: Sheet | undefined | null) => void;
  /** The samplesheet this form built for an earlier run, used again. */
  kept?: { run: string; rows: number };
  onReplace: () => void;
  /** The file an earlier run read from a computer's own disk, where this
   * form takes none. */
  was?: string;
  /** Whether files may be on the computer elrio runs on. */
  local: boolean;
}) {
  const name = option.option.replace(/^--/, "");
  const building = option.samplesheet != null && option.from_folder != null && sheet !== null;
  const id = `option-${name}`;
  const places = usePlaces();
  const [browsing, setBrowsing] = useState<{ start: string } | { problem: string }>();
  const cannot = browsing && "problem" in browsing ? [browsing.problem] : [];
  const where = local ? " A path on the computer that elrio runs on, or an address in S3." : "";
  const hint = (
    <>
      {option.description && (
        <span data-field="description" className="block text-sm wrap-anywhere text-ink">
          {option.description}
        </span>
      )}
      {(option.optional && option.default == null ? "Optional: a run may go without it." : option.default != null ? `Leave empty to use the pipeline's own ${option.default}.` : "Required.") + where}
    </>
  );
  const label = option.samplesheet == null ? name : (building ? "FASTQ files" : "CSV file") + (local ? "" : " in S3");
  if (kept) {
    return (
      <Field id={id} option={name} label="Rows" hint={hint} problems={problems}>
        <div data-field="kept-sheet" className="flex flex-wrap items-center gap-3">
          <span id={id}>
            The samplesheet built for {kept.run}: {kept.rows} {kept.rows === 1 ? "row" : "rows"}
          </span>
          <Button onClick={onReplace}>Use another</Button>
        </div>
      </Field>
    );
  }
  return (
    <Field id={id} option={name} label={label} hint={hint} problems={building ? problems : [...problems, ...cannot]}>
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
      {!building && (option.columns ?? []).length > 0 && <Columns columns={option.columns ?? []} local={local} />}
      {building && <SheetBuilder pipeline={pipeline} option={name} local={local} sheet={sheet ?? undefined} onChange={onSheet} />}
      <div className={cx("flex gap-2", building && "hidden")}>
        <input
          id={id}
          type="text"
          value={value}
          onChange={(e) => {
            onChange(e.target.value);
            if (cannot.length > 0) setBrowsing(undefined);
          }}
          placeholder={
            option.samplesheet ? (local ? `${LOCAL_EXAMPLE} or ${S3_EXAMPLE}` : S3_EXAMPLE) : local ? "~/… or s3://…" : "s3://…"
          }
          aria-invalid={problems.length > 0}
          aria-describedby={`${id}-hint`}
          className={cx(inputClass, "flex-1")}
        />
        <Button onClick={() => setBrowsing(browseFrom(value, { local, places }))}>Browse</Button>
      </div>
      {was && !building && value.trim() === "" && (
        <p data-field="was-local" className="text-warn-ink">
          The earlier run read <Mono>{was}</Mono> from a computer. Here it has to be in S3.
        </p>
      )}
      {!building && browsing && "start" in browsing && (
        <FolderBrowser
          key={browsing.start}
          start={browsing.start}
          places={places}
          onFile={(l) => {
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
            <Mono>{s.step}</Mono> runs {times(s)}
            {s.made_by && `, after ${s.made_by} makes its table`}
          </li>
        ))}
        {Object.entries(p.left_out ?? {}).map(([step, why]) => (
          <li key={step} data-left-out={step}>
            <Mono>{step}</Mono> is left out: {why}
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

/** How many times a step would run, such as "3 times". */
function times(s: StepCount): string {
  const n = s.count ?? s.up_to;
  if (n == null) return "once per row of its table";
  const words = n === 1 ? "once" : `${n} times`;
  return s.count != null ? words : n === 1 ? "at most once" : `up to ${words}`;
}

/** What decides how many times the steps run that wait for a table which
 * another step makes. */
function undecided(steps: StepCount[]): string {
  return steps
    .filter((s) => s.count == null)
    .map((s) => ` How many times ${s.step} runs depends on the table that ${s.made_by} makes.`)
    .join("");
}

/** How many rows a samplesheet that this form wrote has. */
const rowsIn = (csv: string) => Math.max(0, csv.trimEnd().split("\n").length - 1);

interface WizardStep {
  key: string;
  label: string;
  /** The options this step gives. */
  options: LaunchOption[];
  settings?: LaunchSetting[];
}

const nameOf = (o: { option: string }) => o.option.replace(/^--/, "");

/** The wizard's steps for a pipeline's options: one per table, named after
 * its input, one for every other input, one for the settings, then Review and
 * Start. */
function stepsFor(options: LaunchOption[], settings: LaunchSetting[]): WizardStep[] {
  const sheets = options.filter((o) => o.samplesheet != null);
  const inputs = options.filter((o) => o.samplesheet == null);
  return [
    ...sheets.map((o) => ({ key: `sheet:${nameOf(o)}`, label: sheets.length === 1 ? "Samplesheet" : `Samplesheet ${nameOf(o)}`, options: [o] })),
    ...(inputs.length ? [{ key: "inputs", label: "Inputs", options: inputs }] : []),
    ...(settings.length ? [{ key: "settings", label: "Settings", options: [], settings }] : []),
    { key: "review", label: "Review", options: [] },
    { key: "start", label: "Start", options: [] },
  ];
}

/** What the form starts with when it is opened from a run's page. */
interface Like {
  run: RunView;
  /** By option: its location. */
  values: Record<string, string>;
  /** By setting: what it was, where this version can still take it. */
  settings: Record<string, string>;
  /** By option: the text of a samplesheet that this form built then. */
  kept: Record<string, string>;
  /** By option: the whole path of a file that was on a computer. */
  local: Record<string, string>;
}

/** A setting's value as this form has it. */
const written = (v: ParamValue) => (v === "" ? "" : settingWords(v));

/** Reads what a run was given, by the options that give it. */
async function likeRun(run: string, name: string, version: string, signal: AbortSignal): Promise<Like> {
  const [v, pipeline] = await Promise.all([getRun(run, signal), getPipeline(name, version, signal)]);
  const like: Like = { run: v, values: {}, settings: {}, kept: {}, local: {} };
  for (const s of pipeline.settings ?? []) {
    const was = v.chosen?.[s.name]?.value;
    if (was === undefined || (s.type === "choice" && !s.choices?.includes(String(was)))) continue;
    like.settings[s.name] = written(was);
  }
  for (const o of pipeline.options) {
    const location = o.samplesheet != null ? v.samplesheets?.[o.samplesheet] : v.sources?.find((s) => s.name === o.input)?.location;
    // The pipeline's own file, which an empty field uses.
    if (!location || inPipeline(location) || location === o.default) continue;
    const built = builtSheet(location);
    if (location.startsWith("s3://")) like.values[nameOf(o)] = location;
    else if (built) like.kept[nameOf(o)] = await fileText(built, signal);
    else like.local[nameOf(o)] = location;
  }
  return like;
}

export function Launch() {
  const { name = "", version = "default" } = useParams();
  const [search] = useSearchParams();
  const run = search.get("like");
  const like = useFetch(`like:${name}:${version}:${run ?? ""}`, (signal) => (run ? likeRun(run, name, version, signal) : Promise.resolve(null)));
  const permissions = useFetch("permissions", (signal) => getPermissions(signal));
  const [round, setRound] = useState(0);
  // What is filled in is kept for one person, so the form waits to know who.
  if (!permissions.data && permissions.error) {
    return (
      <section className="grid gap-4">
        <PageHeader title={`Start ${name} ${version}`} />
        <Banner tone="warn" title="This page can't tell who you are just now, so the form is not open yet.">
          <p className="border-t border-warn-line px-4 py-2 text-ink-2">
            {permissions.error.message}. {isAway(permissions.error) ? "This page keeps trying." : "Reload the page to try again."}
          </p>
        </Banner>
      </section>
    );
  }
  if ((like.data === undefined && !like.error) || !permissions.data) return <Loading />;
  // It is asked for again until there is an answer. An empty form meanwhile
  // would start a run on the pipeline's own files.
  if (like.data === undefined && like.error && isAway(like.error)) {
    return (
      <section className="grid gap-4">
        <PageHeader title={`Start ${name} ${version}`} />
        <Banner tone="warn" title="The run to copy can't be read just now. This page keeps trying.">
          <p className="border-t border-warn-line px-4 py-2 text-ink-2">
            {like.error.message}.{" "}
            <Link to={`/pipelines/${encodeURIComponent(name)}/${encodeURIComponent(version)}/start`} className="text-link">
              Start with an empty form
            </Link>
          </p>
        </Banner>
      </section>
    );
  }
  // Each person's own: two may use one browser, one after the other. A form
  // that opened empty, because its run could not be read, is not one that was
  // filled in from that run.
  const from = run ? `${run}${like.data ? "" : " unread"}` : "";
  const draftKey = ["elrio:start", permissions.data.account?.number ?? "", name, version, from, search.get("analysis") ?? "", ...(search.get("project") ? [search.get("project")] : [])].join(":");
  return (
    <LaunchForm
      key={`${draftKey}:${round}`}
      like={like.data ?? undefined}
      likeError={like.error}
      permissions={permissions.data}
      draftKey={draftKey}
      onStartAgain={() => {
        saveDraft(draftKey, undefined);
        setRound((n) => n + 1);
      }}
    />
  );
}

function LaunchForm({
  like,
  likeError,
  permissions,
  draftKey,
  onStartAgain,
}: {
  like?: Like;
  likeError?: Error;
  permissions?: Permissions;
  /** Where what is filled in is kept. */
  draftKey: string;
  onStartAgain: () => void;
}) {
  const { name = "", version = "default" } = useParams();
  const navigate = useNavigate();
  const view = useFetch(`pipeline:${name}:${version}`, (signal) => getPipeline(name, version, signal));
  const [search, setSearch] = useSearchParams();
  const [empty] = useState<Draft>(() => ({
    values: { ...like?.values, ...(permissions?.local_files && like?.local) },
    settings: like?.settings ?? {},
    sheets: {},
    kept: like?.kept ?? {},
    project: like ? (like.run.project ?? "") : (search.get("project") ?? lastProject()),
    analysis: search.get("analysis") ?? (like?.run.analysis != null ? String(like.run.analysis) : ""),
    title: like?.run.title ?? "",
  }));
  const [saved] = useState(() => savedDraft(draftKey));
  const from = saved ?? empty;
  const [values, setValues] = useState(from.values);
  const [settings, setSettings] = useState(from.settings ?? {});
  const [kept, setKept] = useState(from.kept);
  const [sheets, setSheets] = useState(from.sheets);
  const [problems, setProblems] = useState<Record<string, string[]>>({});
  const [general, setGeneral] = useState<string[]>([]);
  const [preview, setPreview] = useState<LaunchPreview>();
  // The run reads files in one of the team's own buckets, and that bucket is
  // connected to these projects alone.
  const only = preview?.only_projects ?? undefined;
  /** A check is on its way. */
  const [busy, setBusy] = useState(false);
  /** A start is on its way. Only its own answer ends it: with the review's
   * check ending it too, going back and on again could start a second run. */
  const [starting, setStarting] = useState(false);
  /** A start was asked for and its answer never came: the page was left or
   * reloaded first, or the connection broke. A run may have started. */
  const [unanswered, setUnanswered] = useState(saved?.starting === true);
  const [error, setError] = useState<Error>();
  const projects = useFetch("projects", (signal) => listProjects(signal));
  const [chosen, setChosen] = useState(from.project);
  const [title, setTitle] = useState(from.title);
  const analyses = useFetch("analyses", (signal) => listAnalyses(signal));
  // Without logins, the server's own switch decides; with them, the
  // person's role too. Said at the top of the form, before any work goes
  // into it. The server refuses even to check inputs for such a role.
  const whyNot = whyNotStart(permissions);
  const [analysisChosen, setAnalysisChosen] = useState(from.analysis);
  const v = view.data;
  // A remembered project that is gone falls back to none.
  const known = projects.data && !projects.data.some((p) => p.key === chosen) ? "" : chosen;
  // An analysis that does not exist falls back to none.
  const analysis = analyses.data?.find((a) => String(a.number) === analysisChosen);
  const project = !only || only.includes(known) ? known : only.length === 1 ? (only[0] ?? "") : "";
  const into = analysis ? (analysis.project ?? "") : project;
  const wrongProject = !!only && !only.includes(into);
  const steps = stepsFor(v?.options ?? [], v?.settings ?? []);
  const stepOf = (option: string) => steps.findIndex((s) => [...s.options, ...(s.settings ?? [])].some((o) => nameOf(o) === option));

  // The newest check's number. One that answers after a change is not used.
  const check = useRef(0);
  const changed = () => {
    check.current += 1;
    setPreview(undefined);
    setBusy(false);
  };
  const edit = (option: string, value: string) => {
    setValues((vs) => ({ ...vs, [option]: value }));
    changed();
  };

  // Whether files on the computer that elrio runs on may be given too.
  const here = permissions?.local_files ?? false;

  /** What is wrong with an option before anything is sent, and what to send. */
  const local = (o: LaunchOption): { problem?: string; given?: string; built?: string } => {
    const n = nameOf(o);
    const text = kept[n];
    if (text !== undefined) return { built: text };
    if (o.samplesheet != null && n in sheets && sheets[n] !== null) {
      const sheet = sheets[n];
      if (!sheet || sheet.rows.length === 0) return { problem: "Build the rows from a folder first, and keep at least one row" };
      const gap = missing(sheet);
      return gap ? { problem: missingWords(gap) } : { built: toCsv(sheet) };
    }
    const value = (values[n] ?? "").trim();
    if (value === "") return o.default != null || o.optional ? {} : { problem: `${n} must be given` };
    if (!isPlace(value, here)) {
      const s3 = `an s3:// location, such as ${S3_EXAMPLE}`;
      return { problem: here ? `Give the file's whole path, such as ${LOCAL_EXAMPLE}, or ${s3}` : `Give ${s3}` };
    }
    return { given: value };
  };

  const settingOf = (s: LaunchSetting) => settings[s.name] ?? (s.default != null ? written(s.default) : "");
  /** What is wrong with a setting before anything is sent. elrio checks the
   * rest. */
  const settingProblem = (s: LaunchSetting): string | undefined => {
    const value = settingOf(s).trim();
    if (value === "") return s.default == null ? `${s.name} must be chosen` : s.type === "number" ? `${s.name} must be given` : undefined;
    if (s.type !== "number") return undefined;
    const fine = /^-?\d+$/.test(value) && Number(value) >= (s.min ?? -Infinity) && Number(value) <= (s.max ?? Infinity);
    return fine ? undefined : `${s.name} must be ${takes(s).replace("A", "a")}`;
  };
  const wrongIn = (s: WizardStep) => s.options.some((o) => local(o).problem !== undefined) || (s.settings ?? []).some((x) => settingProblem(x) !== undefined);

  // The step in the address, but none after one that is not complete, or
  // Start before the check: an address can be opened with an empty form.
  // A form with nothing kept opens at its first step, whatever the address
  // says: Back from a run that has just started would otherwise lead to a
  // review of the pipeline's own files, ready to start.
  const [opening, setOpening] = useState(!saved && search.has("step"));
  const asked = opening ? 0 : Math.max(0, steps.findIndex((s) => s.key === search.get("step")));
  const gap = steps.findIndex(wrongIn);
  const last = gap >= 0 ? gap : preview ? steps.length - 1 : steps.length - 2;
  const at = Math.min(asked, last);
  const step = steps[at];
  const goTo = (i: number, replace = false) => {
    const key = steps[i]?.key ?? "";
    setSearch(
      (now) => {
        const next = new URLSearchParams(now);
        if (i === 0) next.delete("step");
        else next.set("step", key);
        return next;
      },
      { replace },
    );
  };

  const review = async () => {
    if (!v) return;
    const mine = (check.current += 1);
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
    const known = new Set((v.settings ?? []).map((s) => s.name));
    const choices = Object.fromEntries(Object.entries(settings).flatMap(([n, value]) => (known.has(n) ? [[n, value.trim()]] : [])));
    try {
      const got = await previewLaunch(`${v.name}@${v.version}`, given, built, choices);
      if (mine !== check.current) return;
      if ("problems" in got) {
        const byField: Record<string, string[]> = {};
        const rest: string[] = [];
        for (const p of got.problems.problems) {
          const n = optionOf(v, p);
          if (n) (byField[n] ??= []).push(p.message);
          else rest.push(p.message);
        }
        setProblems(byField);
        setGeneral(rest);
      } else {
        setProblems({});
        // As the graph has them, and not by name, which put a merge first.
        const order = inOrder(v.graph).map((n) => n.name);
        const steps = [...got.preview.steps].sort((a, b) => order.indexOf(a.step) - order.indexOf(b.step));
        setPreview({ ...got.preview, steps });
      }
    } catch (e) {
      if (mine === check.current) setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      if (mine === check.current) setBusy(false);
    }
  };

  const ready = v !== undefined && whyNot !== "role";
  // However the review is opened, with Next, the browser's buttons or a
  // reload, it checks everything again.
  const reviewing = ready && step?.key === "review";
  const newest = useRef(review);
  newest.current = review;
  useEffect(() => {
    if (reviewing) void newest.current();
  }, [reviewing]);
  // The address says which step is shown.
  const moved = ready && asked !== at;
  const move = useRef(goTo);
  move.current = goTo;
  useEffect(() => {
    if (moved) move.current(at, true);
  }, [moved, at]);
  const named = search.has("step");
  useEffect(() => {
    if (!opening) return;
    if (named) move.current(0, true);
    else setOpening(false);
  }, [opening, named]);

  const draft = JSON.stringify({ values, settings, sheets, kept, project: chosen, analysis: analysisChosen, title, starting: starting || unanswered || undefined } satisfies Draft);
  const untouched = draft === JSON.stringify(empty);
  useEffect(() => saveDraft(draftKey, untouched ? undefined : draft), [draftKey, draft, untouched]);

  if (view.error) return <ErrorPage error={view.error} what="pipeline" name={`${name} ${version}`} on={{ label: "See all pipelines", to: "/pipelines" }} />;
  if (!v) return <Loading />;
  if (whyNot === "role") {
    return (
      <section className="grid gap-4">
        <PageHeader
          crumbs={[{ label: "Pipelines", to: "/pipelines" }, { label: `${v.name} ${v.version}`, to: `/pipelines/${encodeURIComponent(v.name)}/${encodeURIComponent(v.version)}` }]}
          title={`Start ${v.name} ${v.version}`}
        />
        <Banner tone="run" title="Your role does not start runs">
          <p className="border-t border-run-line px-4 py-2 text-ink-2">Ask an admin for the role launch.</p>
        </Banner>
      </section>
    );
  }
  const label = `${v.name}@${v.version}`;
  const graph = `/pipelines/${encodeURIComponent(v.name)}/${encodeURIComponent(v.version)}`;

  const onNext = () => {
    if (!step) return;
    const mine: Record<string, string[]> = {};
    for (const o of step.options) {
      const p = local(o).problem;
      if (p) mine[nameOf(o)] = [p];
    }
    for (const s of step.settings ?? []) {
      const p = settingProblem(s);
      if (p) mine[nameOf(s)] = [p];
    }
    setProblems((all) => {
      const kept = { ...all };
      for (const o of [...step.options, ...(step.settings ?? [])]) delete kept[nameOf(o)];
      return { ...kept, ...mine };
    });
    if (Object.keys(mine).length > 0) return;
    if (step.key === "review" && !preview) return;
    goTo(at + 1);
  };

  const start = async () => {
    if (!preview || starting) return;
    setStarting(true);
    setError(undefined);
    try {
      const run = await startLaunch(preview.preview, analysis ? { analysis: analysis.number, title } : { project, title });
      if (!analysis) rememberProject(project);
      saveDraft(draftKey, undefined);
      navigate(`/runs/${run}`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
      if (e instanceof Error && isAway(e)) {
        setUnanswered(true);
      } else if (!unanswered) {
        // elrio refused, so nothing started. Said here too, for a form that
        // was left meanwhile and is opened again.
        const now = savedDraft(draftKey);
        if (now) saveDraft(draftKey, JSON.stringify({ ...now, starting: undefined }));
      }
      // Not after a run started: the form would be kept once more.
      setStarting(false);
    }
  };

  const reviewProblems = Object.entries(problems).flatMap(([option, list]) => list.map((message) => ({ option, message })));
  const used = (s: LaunchSetting) => preview?.settings?.[s.name];
  /** A setting in the review, such as "peaks broad (the pipeline's own is
   * narrow)". */
  const shown = (s: LaunchSetting): string => {
    const u = used(s);
    if (!u) return "";
    return settingWords(u.value) + (u.default != null && u.value !== u.default ? ` (the pipeline's own is ${settingWords(u.default)})` : "");
  };
  const changes = (v.settings ?? []).filter((s) => used(s) && used(s)?.value !== used(s)?.default);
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
      kept={nameOf(o) in kept && like ? { run: runName(like.run), rows: rowsIn(kept[nameOf(o)] ?? "") } : undefined}
      onReplace={() => {
        setKept(({ [nameOf(o)]: _, ...rest }) => rest);
        changed();
      }}
      was={here ? undefined : like?.local[nameOf(o)]}
      local={here}
      onSheet={(s) => {
        setSheets((all) => ({ ...all, [nameOf(o)]: s }));
        changed();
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
      {v.description && (
        <p data-field="pipeline-description" className="wrap-anywhere">
          {v.description}
        </p>
      )}
      {like && (
        <p data-field="like" className="text-ink-2">
          Filled in with what{" "}
          <Link to={runAddress(like.run)} className="text-link">
            {runName(like.run)}
          </Link>{" "}
          was given. Every step runs again.
        </p>
      )}
      {saved && (
        <p data-field="draft" className="flex flex-wrap items-center gap-2 text-ink-2">
          As you left it in this tab.
          <Button
            variant="quiet"
            disabled={starting}
            onClick={() => {
              goTo(0, true);
              onStartAgain();
            }}
          >
            {like ? `Fill it in from ${runName(like.run)} again` : "Empty the form"}
          </Button>
        </p>
      )}
      {unanswered && (
        <Banner tone="warn" title="This form's run may have started already">
          <p data-field="unanswered" className="border-t border-warn-line px-4 py-2 text-ink-2">
            elrio was asked to start it, and its answer never came. Look for the run in{" "}
            <Link to="/" className="text-link">
              Runs
            </Link>{" "}
            first: if it is there, starting this form again makes a second one.
          </p>
        </Banner>
      )}
      {likeError && <Banner tone="warn" title={`The form is empty, because the run to copy could not be read: ${likeError.message}`} />}
      {v.error && <Banner tone="bad" title={`This version cannot be launched: ${v.error}`} />}
      {(whyNot === "off" || preview?.can_start === false) && (
        <Banner tone="run" title="Starting runs is switched off on this server">
          <p className="border-t border-run-line px-4 py-2 text-ink-2">
            This <Mono>elrio serve</Mono> was started without <Mono>--allow-launch</Mono>. The form still checks your files.
          </p>
        </Banner>
      )}

      <div className="rounded-lg border border-line bg-surface">
        <div className="grid gap-5 p-6">
          {step?.key.startsWith("sheet:") && (
            <>
              <div>
                <h2 className="text-md font-semibold">{step.label}</h2>
                <p className="text-ink-2">
                  A table with a row for each <Mono>{step.options[0]?.columns?.find((c) => c.kind === "key")?.name ?? "sample"}</Mono>.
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
          {step?.key === "settings" && (
            <>
              <div>
                <h2 className="text-md font-semibold">Settings</h2>
                <p className="text-ink-2">How this run does its work. The run's page lists them all afterwards.</p>
              </div>
              {(step.settings ?? []).map((s) => (
                <SettingField
                  key={s.name}
                  setting={s}
                  value={settingOf(s)}
                  problems={problems[nameOf(s)] ?? []}
                  onChange={(value) => {
                    setSettings((all) => ({ ...all, [s.name]: value }));
                    changed();
                  }}
                />
              ))}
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
                            <Button variant="quiet" onClick={() => goTo(i)}>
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
                      .filter((s) => s.options.length > 0 || s.settings)
                      .map((s) => (
                        <li key={s.key} className="flex flex-wrap items-center justify-between gap-2 rounded-md bg-subtle px-3 py-1.5">
                          <span>
                            {s.label}:{" "}
                            {s.options
                              .map((o) => {
                                const n = nameOf(o);
                                const sheet = sheets[n];
                                if (n in kept) return `${n} as in ${like ? runName(like.run) : ""}`;
                                if (sheet) return `${n} built from ${sheet.built.location}`;
                                return values[n]?.trim() ? `${n} ${values[n]?.trim()}` : o.default != null ? `${n}, the pipeline's own` : `no ${n}`;
                              })
                              .concat((s.settings ?? []).map((x) => `${x.name} ${shown(x)}`))
                              .join("; ")}
                          </span>
                          <Button variant="quiet" onClick={() => goTo(steps.indexOf(s))}>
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
                {rows > 0 ? ` over ${rows} ${rows === 1 ? "row" : "rows"}` : ""}
                {changes.length > 0 ? ` with ${changes.map((s) => `${s.name} ${settingWords(used(s)?.value ?? "")}`).join(", ")}` : ""}, reading {preview.files.length}{" "}
                {preview.files.length === 1 ? "file" : "files"} ({bytes(preview.files.reduce((t, f) => t + f.size, 0))}):{" "}
                {preview.steps.map((s) => `${s.step} ${times(s)}`).join(", ")}.
                {undecided(preview.steps)}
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
                  <Field id="launch-project" label="Project" hint={only ? "Only these may use the run's files, which are in one of your own buckets." : "Optional: where the run is filed."}>
                    <select id="launch-project" className={inputClass} value={project} onChange={(e) => setChosen(e.target.value)}>
                      {(!only || project === "") && <option value="">{only ? "choose…" : "No project"}</option>}
                      {(projects.data ?? []).filter((p) => !only || only.includes(p.key)).map((p) => (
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
                The history will record that it was started from the web UI. elrio checks every file once more before it starts, and the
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
              {wrongProject && (
                <div data-field="launch-wrong-project" className="w-full max-w-2xl">
                  <Banner tone="warn" title={only.length === 0 ? "No project of yours may use these files" : "Choose a project for this run"}>
                    <p className="border-t border-warn-line px-4 py-2 text-ink-2">
                      {only.length === 0
                        ? "They are in different buckets, and no project that you are in is connected to all of them. An elrio admin can connect one."
                        : `It reads files in a bucket that is connected only to ${only.join(", ")}.${analysis ? " This analysis is not in one of them." : ""}`}
                    </p>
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
              {error && <Problem error={error} />}
              <Button variant="primary" onClick={() => void start()} disabled={busy || starting || wrongProject || !preview.can_start || whyNot !== undefined}>
                Start the run
              </Button>
            </div>
          )}
        </div>
        <div
          data-field="wizard-buttons"
          className="flex items-center gap-3 rounded-b-lg border-t border-line bg-surface px-6 py-3 md:sticky md:bottom-0"
        >
          <Button onClick={() => goTo(Math.max(0, at - 1))} disabled={at === 0}>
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
              disabled={busy || starting || (step?.key === "review" && !preview)}
            >
              {nextStep.key === "review" ? "Check and review ›" : `Next: ${nextStep.label} ›`}
            </Button>
          )}
        </div>
      </div>
    </section>
  );
}

// The one place the pages talk to elrio's API (ARCHITECTURE.md §15). Its
// types are generated from the Rust types in schema/api.schema.json.
import type {
  BucketConnection,
  Buckets,
  RunPlaces,
  Action,
  LaunchWaiting,
  PipelineAdded,
  AnalysisSummary,
  AnalysisView,
  ApiTypes,
  BuildDetail,
  BuildView,
  BuiltTable,
  FolderListing,
  LaunchPreview,
  ImagesBuilding,
  RunComparison,
  RunHistory,
  VersionImages,
  LaunchView,
  LaunchProblems,
  LoggedEvent,
  PipelineGraph,
  PipelineListing,
  Permissions,
  Account,
  AgentKey,
  Directory,
  HandedOff,
  MadeKey,
  PipelineVersionView,
  RequestAnswered,
  RequestView,
  Role,
  ProjectFolder,
  ProjectView,
  Provenance,
  Readings,
  CleanupPreview,
  RunChanged,
  RunCleaning,
  RunChoices,
  RunCounts,
  RunStopping,
  RunSummary,
  RunView,
  Folder,
  Verdict,
  StreamReading,
  StreamWaiting,
} from "./types";

export type {
  Action,
  AnalysisSummary,
  AnalysisView,
  BuildDetail,
  BuildState,
  BuildView,
  BuiltTable,
  ImageWait,
  ImagesBuilding,
  RunComparison,
  RunHistory,
  VersionImages,
  LaunchView,
  LaunchWaiting,
  PipelineAdded,
  FolderListing,
  GraphEdge,
  GraphNode,
  LaunchPreview,
  LaunchProblem,
  LaunchProblems,
  LoggedEvent,
  Machine,
  Permissions,
  Account,
  AgentKey,
  MadeKey,
  PipelineGraph,
  RequestView,
  Role,
  PipelineListing,
  PipelineVersionView,
  ProjectFolder,
  ProjectView,
  Provenance,
  Readings,
  RunCounts,
  RunSummary,
  Program,
  RunView,
  StreamReading,
  Verdict,
  VerdictView,
} from "./types";
export type LogLine = ApiTypes["log_line"];
export type StepView = RunView["steps"][string];

const BASE = "/api/v1";

/** An answer that was not a success, with the API's own message. */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

/** On a server with logins (ARCHITECTURE.md §19), an answer of 401 means
 * nobody is logged in: the browser goes to sign in, and comes back here. */
function signInIfNeeded(res: Response) {
  // A load balancer in front that checks sign-ins sends the browser to the
  // sign-in service once one has ended, which only a whole page can follow.
  if (res.status !== 401 && res.type !== "opaqueredirect") return;
  const back = window.location.pathname + window.location.search;
  window.location.assign(`/sign-in?return=${encodeURIComponent(back)}`);
}

async function getJson<T>(path: string, signal?: AbortSignal, stay = false): Promise<T> {
  const res = await fetch(BASE + path, { signal, redirect: "manual" });
  if (!stay) signInIfNeeded(res);
  if (!res.ok) {
    let message = `${res.status} ${res.statusText}`;
    try {
      const body = (await res.json()) as { error?: string };
      if (body.error) message = body.error;
    } catch {
      // Not JSON: keep the status.
    }
    throw new ApiError(res.status, message);
  }
  return (await res.json()) as T;
}

/** The part of a step's address after `/steps/`: `count` or `count/alpha`. */
export function stepPath(name: string): string {
  const m = /^(.*)\[(.*)\]$/.exec(name);
  return m ? `${encodeURIComponent(m[1] ?? "")}/${encodeURIComponent(m[2] ?? "")}` : encodeURIComponent(name);
}

/** A task's full name from its address: `count`, or `count[alpha]`. */
export function stepName(step: string, key?: string): string {
  return key === undefined ? step : `${step}[${key}]`;
}

/** Which runs, and in what order. Nothing given is every run, newest first;
 * of several values, a run must have one. */
export interface RunQuery {
  /** Only these, by their run ids. */
  run?: string[];
  search?: string;
  state?: string[];
  pipeline?: string[];
  version?: string[];
  /** Projects' keys, or `-` for runs in none. */
  project?: string[];
  analysis?: number;
  sign_off?: string[];
  started_by?: string[];
  /** Milliseconds since the Unix epoch: from this one, and before that one. */
  started_from?: number;
  started_until?: number;
  /** A column, such as `took`, with a `-` before it for the largest first. */
  order?: string;
}

function runQuery(q: RunQuery & { skip?: number; limit?: number }): string {
  const out = new URLSearchParams();
  for (const [k, v] of Object.entries(q)) for (const one of Array.isArray(v) ? v : [v]) if (one !== undefined && one !== "") out.append(k, String(one));
  const s = out.toString();
  return s && `?${s}`;
}

export function listRuns(q: RunQuery & { skip?: number; limit?: number } = {}, signal?: AbortSignal) {
  return getJson<RunSummary[]>(`/runs${runQuery(q)}`, signal);
}

/** How many of these runs there are, and how many each choice of a filter
 * would give, whatever that filter says now. */
export function countRuns(q: RunQuery = {}, signal?: AbortSignal) {
  return getJson<RunCounts>(`/runs/counts${runQuery(q)}`, signal);
}

/** How many runs each project and each analysis holds. */
export function runPlaces(signal?: AbortSignal) {
  return getJson<RunPlaces>("/runs/places", signal);
}

/** The pipelines, versions and people that the runs here can be narrowed to. */
export function runChoices(q: Pick<RunQuery, "project" | "analysis" | "pipeline"> = {}, signal?: AbortSignal) {
  return getJson<RunChoices>(`/runs/choices${runQuery(q)}`, signal);
}

export function getRun(run: string, signal?: AbortSignal) {
  return getJson<RunView>(`/runs/${encodeURIComponent(run)}`, signal);
}

/** What people and agents did to a run, newest first. */
export function getRunHistory(run: string, signal?: AbortSignal) {
  return getJson<RunHistory>(`/runs/${encodeURIComponent(run)}/history`, signal);
}

/** Two runs, step by step: `a` is the first of them. */
export function compareRuns(a: string, b: string, signal?: AbortSignal) {
  return getJson<RunComparison>(`/runs/${encodeURIComponent(a)}/compare/${encodeURIComponent(b)}`, signal);
}

/** The graph of the steps of a run's pipeline; without nodes when elrio has no copy of it. */
export function getRunGraph(run: string, signal?: AbortSignal) {
  return getJson<PipelineGraph>(`/runs/${encodeURIComponent(run)}/graph`, signal);
}

/** Every project, by key, with how many runs it holds. */
export function listProjects(signal?: AbortSignal) {
  return getJson<ProjectView[]>("/projects", signal);
}

/** Where a run's page is: at its number in lowercase, such as
 * `/runs/rnaseq-14` or `/runs/rnaseq-draft-7`, or its run ID if it has none.
 * Pages show `RNASEQ-14`. */
export function runAddress(r: { run_id: string; number?: string | null }): string {
  return `/runs/${runKey(r)}`;
}

/** A run in an address: its number in lowercase, or its run ID. */
export function runKey(r: { run_id: string; number?: string | null }): string {
  return r.number?.toLowerCase() ?? r.run_id;
}

/** What pages call a run: its number, such as `RNASEQ-14`, or the start of
 * its run ID if it has none. */
export function runName(r: { run_id: string; number?: string | null }): string {
  return r.number ?? r.run_id.slice(0, 12);
}

export function listAnalyses(signal?: AbortSignal) {
  return getJson<AnalysisSummary[]>("/analyses", signal);
}

export function getAnalysis(n: number | string, signal?: AbortSignal) {
  return getJson<AnalysisView>(`/analyses/${encodeURIComponent(String(n))}`, signal);
}

/** An analysis's page: `/analyses/12`. */
export function analysisAddress(n: number): string {
  return `/analyses/${n}`;
}

/** Adds an analysis, optionally in a project; answers it, with its number. */
export async function addAnalysis(name: string, project?: string): Promise<AnalysisView> {
  const res = await postJson("/analyses", { name, ...(project ? { project } : {}), by: FROM_THE_PAGE });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as AnalysisView;
}

/** Renames an analysis; its number stays. */
export async function renameAnalysis(n: number, name: string): Promise<AnalysisView> {
  const res = await postJson(`/analyses/${n}/name`, { name, by: FROM_THE_PAGE });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as AnalysisView;
}

/** Files an analysis, and so its runs, in a project, or in none when empty. */
export async function fileAnalysis(n: number, project: string): Promise<AnalysisView> {
  const res = await postJson(`/analyses/${n}/project`, project ? { project, by: FROM_THE_PAGE } : { by: FROM_THE_PAGE });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as AnalysisView;
}

/** Puts a run in an analysis, and so in its project, or takes it out when
 * `analysis` is empty. Its number stays. */
export async function setRunAnalysis(run: string, analysis: string): Promise<RunChanged> {
  const body = analysis ? { analysis: Number(analysis), by: FROM_THE_PAGE } : { by: FROM_THE_PAGE };
  const res = await postJson(`/runs/${encodeURIComponent(run)}/analysis`, body);
  if (!res.ok) throw await failure(res);
  return (await res.json()) as RunChanged;
}

/** Stands for no project, in addresses and in the filter of the runs. */
export const NO_PROJECT = "-";

/** A project's page, its key in lowercase: `/projects/atlas`. */
export function projectAddress(key: string): string {
  return `/projects/${key.toLowerCase()}`;
}

export function listPipelines(signal?: AbortSignal) {
  return getJson<PipelineListing[]>("/pipelines", signal);
}

/** A version of a pipeline with its graph of steps; `default` for the default version. */
export function getPipeline(name: string, version: string, signal?: AbortSignal) {
  return getJson<PipelineVersionView>(
    `/pipelines/${encodeURIComponent(name)}/${encodeURIComponent(version)}`,
    signal,
  );
}

async function postJson(path: string, body: unknown): Promise<Response> {
  return fetch(BASE + path, {
    method: "POST",
    redirect: "manual",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
}

async function failure(res: Response): Promise<ApiError> {
  signInIfNeeded(res);
  let message = `${res.status} ${res.statusText}`;
  try {
    message = ((await res.json()) as { error?: string }).error ?? message;
  } catch {
    // Keep the status.
  }
  return new ApiError(res.status, message);
}

/** What a launch would do, or every problem with its inputs. */
export async function previewLaunch(
  pipeline: string,
  options: Record<string, string>,
  tables: Record<string, string> = {},
  settings: Record<string, string> = {},
): Promise<{ preview: LaunchPreview } | { problems: LaunchProblems }> {
  const res = await postJson("/launches/preview", { pipeline, options, tables, settings });
  if (res.status === 422) return { problems: (await res.json()) as LaunchProblems };
  if (!res.ok) throw await failure(res);
  return { preview: (await res.json()) as LaunchPreview };
}

/** Starts a previewed launch, recorded as started from the web UI, filed
 * in an analysis (and so its project) or a project, with a title when given. */
export async function startLaunch(
  preview: string,
  filed: { project?: string; analysis?: number; title?: string } = {},
): Promise<string> {
  const title = filed.title?.trim();
  const res = await postJson("/runs", {
    preview,
    started_by: { type: "web_page" },
    ...(filed.analysis != null ? { analysis: filed.analysis } : filed.project ? { project: filed.project } : {}),
    ...(title ? { title } : {}),
  });
  if (!res.ok) throw await failure(res);
  return ((await res.json()) as { run_id: string }).run_id;
}

/** What this server lets the person at this page do (`can`), and who they
 * are on a server with logins (`account`). */
export function getPermissions(signal?: AbortSignal): Promise<Permissions> {
  return getJson<Permissions>("/permissions", signal);
}

/** Whether the answer from [getPermissions] allows an action. */
export function allowed(p: Permissions | undefined, action: Action): boolean {
  return p?.can?.includes(action) ?? false;
}

/** Why the person at this page can start no run: their role does not start
 * runs, or the server has starting switched off. The role comes first,
 * because the server refuses such a person even a check of their files.
 * Nothing when they can start one. */
export function whyNotStart(p: Permissions | undefined): "off" | "role" | undefined {
  if (!p) return undefined;
  // `can` is empty for everyone while starting is off, so it can't say.
  if (p.account?.role === "member") return "role";
  if (!p.can_change) return "off";
  return p.account && !allowed(p, "start-run") ? "role" : undefined;
}

/** Every account that may log in to a server with logins, and that could once. */
export function listAccounts(signal?: AbortSignal) {
  return getJson<Account[]>("/accounts", signal);
}

/** Adds an account that may log in; on a Cognito server, Cognito emails
 * an invite. */
export async function addAccount(email: string, name: string, role: Role): Promise<Account> {
  const res = await postJson("/accounts", { email, name, role });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as Account;
}

/** Gives an account another role. */
export async function setAccountRole(account: number, role: Role): Promise<Account> {
  const res = await postJson(`/accounts/${account}/role`, { role });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as Account;
}

/** Removes an account: it can no longer log in. */
export async function removeAccount(account: number): Promise<Account> {
  const res = await postJson(`/accounts/${account}/remove`, {});
  if (!res.ok) throw await failure(res);
  return (await res.json()) as Account;
}

/** Emails an account's invite again, with a new first password (Cognito). */
export async function sendInvite(account: number): Promise<Account> {
  const res = await postJson(`/accounts/${account}/invite`, {});
  if (!res.ok) throw await failure(res);
  return (await res.json()) as Account;
}

/** A project's members, who see its runs on a server with logins. */
export function listMembers(key: string, signal?: AbortSignal) {
  return getJson<Account[]>(`/projects/${encodeURIComponent(key)}/members`, signal);
}

/** Lets an account, by number or email, see a project's runs. */
export async function addMember(key: string, account: string): Promise<Account> {
  const res = await postJson(`/projects/${encodeURIComponent(key)}/members`, { account });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as Account;
}

/** Stops an account seeing a project's runs. */
export async function removeMember(key: string, account: number): Promise<Account> {
  const res = await postJson(`/projects/${encodeURIComponent(key)}/members/${account}/remove`, {});
  if (!res.ok) throw await failure(res);
  return (await res.json()) as Account;
}

/** A project's S3 folders, which only its members and admins may browse or
 * start runs on. */
export function listProjectFolders(key: string, signal?: AbortSignal) {
  return getJson<ProjectFolder[]>(`/projects/${encodeURIComponent(key)}/folders`, signal);
}

/** Closes an S3 folder to everyone but the project's members and admins. */
export async function addProjectFolder(key: string, folder: string): Promise<void> {
  const res = await postJson(`/projects/${encodeURIComponent(key)}/folders`, { folder });
  if (!res.ok) throw await failure(res);
}

/** Opens a project's S3 folder again. */
export async function removeProjectFolder(key: string, folder: string): Promise<void> {
  const res = await postJson(`/projects/${encodeURIComponent(key)}/folders/remove`, { folder });
  if (!res.ok) throw await failure(res);
}

/** Whom the directory switch lets in: anyone at its domain, or, when the
 * domain is null, only people an admin added. */
export function getDirectory(signal?: AbortSignal) {
  return getJson<Directory>("/directory", signal);
}

/** Lets in anyone the sign-in service vouches for at the company's domain. */
export async function openDirectory(domain: string): Promise<Directory> {
  const res = await postJson("/directory", { domain });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as Directory;
}

/** Lets nobody new in through the directory; those who joined stay. */
export async function closeDirectory(): Promise<Directory> {
  const res = await postJson("/directory/close", {});
  if (!res.ok) throw await failure(res);
  return (await res.json()) as Directory;
}

/** The logged-in person's agents' keys, without the keys themselves. */
export function listKeys(signal?: AbortSignal) {
  return getJson<AgentKey[]>("/keys", signal);
}

/** Makes a key for an agent that acts for the logged-in person. The key
 * itself is in the answer, this once only. */
export async function makeKey(agent: string): Promise<MadeKey> {
  const res = await postJson("/keys", { agent });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as MadeKey;
}

/** Allows a key on the laptop that ran `elrio login`, for an agent, or,
 * with `asPerson`, for the person's own command line: a code for the
 * browser to take back to it. */
export async function handOffKey(agent: string, challenge: string, asPerson = false): Promise<HandedOff> {
  const res = await postJson("/keys/hand-off", { agent, challenge, as_person: asPerson });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as HandedOff;
}

/** Cancels one of the logged-in person's keys; it stops working at once. */
export async function cancelKey(id: string): Promise<AgentKey> {
  const res = await postJson(`/keys/${encodeURIComponent(id)}/cancel`, {});
  if (!res.ok) throw await failure(res);
  return (await res.json()) as AgentKey;
}

/** A launch that waited for its images to be built, by the run id it
 * answered with. */
export function getLaunch(run: string, signal?: AbortSignal) {
  return getJson<LaunchView>(`/launches/${encodeURIComponent(run)}`, signal);
}

/** Image builds, newest first. */
export function listBuilds(signal?: AbortSignal) {
  return getJson<BuildView[]>("/builds", signal);
}

/** One build with its log: whole once it ended, so far while it runs. */
export function getBuild(build: string, signal?: AbortSignal) {
  return getJson<BuildDetail>(`/builds/${encodeURIComponent(build)}`, signal);
}

/** Agents' requests, newest first, with what each waiting one would do. */
export function listRequests(signal?: AbortSignal) {
  return getJson<RequestView[]>("/requests", signal);
}

/** The same, for the menu, which asks on every page. Once the login has
 * ended it stays on the page, which may hold a half-filled form. */
export function listRequestsQuietly(signal?: AbortSignal) {
  return getJson<RequestView[]>("/requests", signal, true);
}

/** Whether a waiting request is another person's own command line, which
 * only they may answer. */
export function isAnothers(r: RequestView, p: Permissions | undefined): boolean {
  return r.by.type === "account" && r.by.account !== p?.account?.number;
}

/** Whether the person at this page may answer a request that waits. */
export function mayAnswer(r: RequestView, p: Permissions | undefined): boolean {
  return r.state === "waiting" && !isAnothers(r, p) && r.actions.every((a) => allowed(p, a));
}

/** Sent to the window once a request has been answered here. */
export const ANSWERED = "elrio:answered";

/** Fetches a pipeline version from git and adds it to the catalogue; its
 * images start building. An agent's waits for a person instead. */
export async function addVersion(name: string, version: string, source: string): Promise<PipelineAdded | LaunchWaiting> {
  const res = await postJson("/pipelines", { name, version, source });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as PipelineAdded | LaunchWaiting;
}

/** Which of the images that a pipeline version builds are there. */
export function versionImages(name: string, version: string, signal?: AbortSignal) {
  return getJson<VersionImages>(`/pipelines/${encodeURIComponent(name)}/${encodeURIComponent(version)}/builds`, signal);
}

/** Starts builds of a pipeline version's images that are not built yet. */
export async function buildImages(name: string, version: string): Promise<ImagesBuilding> {
  const res = await postJson(`/pipelines/${encodeURIComponent(name)}/${encodeURIComponent(version)}/builds`, {});
  if (!res.ok) throw await failure(res);
  return (await res.json()) as ImagesBuilding;
}

/** Approves or declines a waiting request, as the logged-in person. */
export async function answerRequest(request: string, approved: boolean): Promise<RequestAnswered> {
  const res = await postJson(`/requests/${encodeURIComponent(request)}/answer`, { approved });
  if (!res.ok) throw await failure(res);
  window.dispatchEvent(new Event(ANSWERED));
  return (await res.json()) as RequestAnswered;
}

/** Changes in every tab of this browser when somebody signs out. */
const SIGNED_OUT = "elrio:signed-out";

/** Empties this tab, too, when its person signs out in another one. */
export function followSignOut() {
  window.addEventListener("storage", (e) => {
    if (e.key !== SIGNED_OUT) return;
    sessionStorage.clear();
    window.location.assign("/sign-in");
  });
}

/** Ends this browser's login, and goes to sign in again. */
export async function signOut(): Promise<void> {
  const res = await postJson("/sign-out", {});
  if (!res.ok) throw await failure(res);
  try {
    // Forms that this person left half filled in.
    sessionStorage.clear();
    localStorage.setItem(SIGNED_OUT, String(Date.now()));
  } catch {
    // Nothing is kept in this browser.
  }
  window.location.assign("/sign-in");
}

const FROM_THE_PAGE = { type: "web_page" } as const;

/** Adds a project, recorded as done in the web UI. */
export async function addProject(name: string, key?: string): Promise<ProjectView> {
  const res = await postJson("/projects", { name, ...(key ? { key } : {}), by: FROM_THE_PAGE });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as ProjectView;
}

/** Sets a run's title, or clears it when empty. */
export async function setRunTitle(run: string, title: string): Promise<RunChanged> {
  const res = await postJson(`/runs/${encodeURIComponent(run)}/title`, { title, by: FROM_THE_PAGE });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as RunChanged;
}

/** Asks for a run to stop, whether it is going or has yet to start; with
 * logins, as the person. */
export async function stopRun(run: string): Promise<RunStopping> {
  const res = await postJson(`/runs/${encodeURIComponent(run)}/stop`, { by: FROM_THE_PAGE });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as RunStopping;
}

/** What cleaning up a run would delete. */
export function getCleanup(run: string, signal?: AbortSignal) {
  return getJson<CleanupPreview>(`/runs/${encodeURIComponent(run)}/clean-up`, signal);
}

/** Deletes the files that a run's steps made for each other. They go after
 * the answer. */
export async function cleanUpRun(run: string): Promise<RunCleaning> {
  const res = await postJson(`/runs/${encodeURIComponent(run)}/clean-up`, { by: FROM_THE_PAGE });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as RunCleaning;
}

/** Cleans up a project's runs this many days after they succeed; with
 * nothing, only by hand. */
export async function setProjectCleanup(key: string, afterDays?: number): Promise<ProjectView> {
  const res = await postJson(`/projects/${encodeURIComponent(key)}/clean-up`, afterDays === undefined ? {} : { after_days: afterDays });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as ProjectView;
}

/** Signs a run off within its analysis, recorded as done from the page;
 * with logins, as the person. */
export async function signOff(run: string, verdict: Verdict): Promise<RunChanged> {
  const res = await postJson(`/runs/${encodeURIComponent(run)}/sign-off`, { verdict, by: FROM_THE_PAGE });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as RunChanged;
}

/** Files a run in a project, or in none when `project` is empty. Its
 * number stays the same. */
export async function fileRun(run: string, project: string): Promise<RunChanged> {
  const body = project ? { project, by: FROM_THE_PAGE } : { by: FROM_THE_PAGE };
  const res = await postJson(`/runs/${encodeURIComponent(run)}/project`, body);
  if (!res.ok) throw await failure(res);
  return (await res.json()) as RunChanged;
}

/** A table's columns, with rows built from an S3 folder's files. */
export function tableFromFolder(pipeline: string, option: string, location: string, signal?: AbortSignal) {
  const q = new URLSearchParams({ pipeline, option, location });
  return getJson<BuiltTable>(`/tables/from-folder?${q.toString()}`, signal);
}

/** The team's own buckets: the places that the caller's projects may use and,
 * for whoever may connect them, every bucket's name. */
export function getBuckets(signal?: AbortSignal) {
  return getJson<Buckets>("/buckets", signal);
}

/** Lets a project's runs, or everyone's, use a place in a bucket. */
export async function connectBucket(connection: BucketConnection): Promise<void> {
  const res = await postJson("/buckets/connect", connection);
  if (!res.ok) throw await failure(res);
}

/** Takes that away again. Runs that have started go on. */
export async function disconnectBucket(connection: BucketConnection): Promise<void> {
  const res = await postJson("/buckets/disconnect", connection);
  if (!res.ok) throw await failure(res);
}

/** An S3 folder's files and sub-folders: names and sizes only. */
export function listFolder(location: string, signal?: AbortSignal) {
  return getJson<Folder>(`/folders?location=${encodeURIComponent(location)}`, signal);
}

export function getReadings(run: string, step: string, attempt?: string, signal?: AbortSignal) {
  const q = attempt ? `?attempt=${encodeURIComponent(attempt)}` : "";
  return getJson<Readings>(`/runs/${encodeURIComponent(run)}/steps/${stepPath(step)}/readings${q}`, signal);
}

export function getProvenance(digest: string, recursive = false, signal?: AbortSignal) {
  return getJson<Provenance>(
    `/files/${encodeURIComponent(digest)}/provenance${recursive ? "?recursive=true" : ""}`,
    signal,
  );
}

/** The start of a file, as text. */
export interface FileStart {
  text: string;
  /** Whether there is more of it. */
  truncated: boolean;
  size: number | null;
  /** What `viewUrl` sends it as, for a picture or an HTML report. */
  shownAs: string | undefined;
}

/** A folder output's entries, or a file's start as text (at most `limit` bytes). */
export async function getFile(
  digest: string,
  limit: number,
  signal?: AbortSignal,
): Promise<{ folder: FolderListing } | FileStart> {
  const res = await fetch(`${BASE}/files/${encodeURIComponent(digest)}`, { signal, redirect: "manual" });
  if (!res.ok) throw await failure(res);
  if ((res.headers.get("content-type") ?? "").startsWith("application/json")) {
    return { folder: (await res.json()) as FolderListing };
  }
  const length = res.headers.get("content-length");
  const size = length === null ? null : Number(length);
  const reader = res.body?.getReader();
  const chunks: Uint8Array[] = [];
  let read = 0;
  let truncated = false;
  while (reader) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(value);
    read += value.length;
    if (read >= limit) {
      truncated = true;
      await reader.cancel();
      break;
    }
  }
  const bytes = new Uint8Array(Math.min(read, limit));
  let at = 0;
  for (const c of chunks) {
    const part = c.subarray(0, bytes.length - at);
    bytes.set(part, at);
    at += part.length;
    if (at >= bytes.length) break;
  }
  return { text: new TextDecoder().decode(bytes), truncated, size, shownAs: res.headers.get("elrio-shown-as") ?? undefined };
}

/** All of a small file's text, such as a samplesheet that was built here. */
export async function fileText(digest: string, signal?: AbortSignal): Promise<string> {
  const res = await fetch(`${BASE}/files/${encodeURIComponent(digest)}`, { signal, redirect: "manual" });
  signInIfNeeded(res);
  if (!res.ok) throw new ApiError(res.status, `${res.status} ${res.statusText}`);
  return res.text();
}

/** Where the browser goes to save a file, under `name` when there is one. */
export function downloadUrl(digest: string, name?: string): string {
  return `${BASE}/files/${encodeURIComponent(digest)}/download${name ? `?name=${encodeURIComponent(name)}` : ""}`;
}

/** A picture or a report as itself, sealed off (ARCHITECTURE.md §15.3). */
export function viewUrl(digest: string): string {
  return `${BASE}/files/${encodeURIComponent(digest)}/view`;
}

/** A file's page. It says which run and step a person came from, and which
 * folders, the outermost first: the same bytes may have been made many
 * times, under other names. */
export function fileAddress(digest: string, from: { run?: string; step?: string; folders?: string[] } = {}): string {
  const q = new URLSearchParams();
  if (from.run) q.set("run", from.run);
  if (from.step) q.set("step", from.step);
  if (from.folders?.length) q.set("in", from.folders.join("."));
  const qs = q.toString();
  return `/files/${digest}${qs ? `?${qs}` : ""}`;
}

/** The pause before following a stream again that the browser gave up on. */
const FOLLOW_AGAIN_MS = 3_000;

/**
 * Follows a run's stream: every history entry, then each new one, each
 * reading, and which steps wait for a machine, as they change. The browser
 * reconnects by itself, resuming after the last entry, except after an
 * answer such as 502 from a server that restarts: then this starts again.
 * Returns a function that closes the stream.
 */
export function followRun(
  run: string,
  on: { entry: (e: LoggedEvent) => void; reading: (r: StreamReading) => void; waiting: (w: StreamWaiting) => void; connected: (yes: boolean) => void },
): () => void {
  let source: EventSource;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let over = false;
  const follow = () => {
    source = new EventSource(`${BASE}/runs/${encodeURIComponent(run)}/events`);
    source.addEventListener("entry", (m) => {
      const e = JSON.parse((m as MessageEvent<string>).data) as LoggedEvent;
      if (e.event.type === "run_finished" || e.event.type === "run_lost") over = true;
      on.entry(e);
    });
    source.addEventListener("reading", (m) => on.reading(JSON.parse((m as MessageEvent<string>).data) as StreamReading));
    source.addEventListener("waiting", (m) => on.waiting(JSON.parse((m as MessageEvent<string>).data) as StreamWaiting));
    source.addEventListener("open", () => on.connected(true));
    source.addEventListener("error", () => {
      if (!over) on.connected(false);
      // The server ends the stream once the run has ended. The browser would
      // reconnect to a stream that can only end again, so stop instead.
      if (over) source.close();
      else if (source.readyState === EventSource.CLOSED) retry = setTimeout(follow, FOLLOW_AGAIN_MS);
    });
  };
  follow();
  return () => {
    if (retry) clearTimeout(retry);
    source.close();
  };
}

/**
 * Reads a step's log line by line, following it while the step writes
 * when asked. Resolves when the answer ends; `signal` stops it early.
 */
export async function readLog(
  run: string,
  step: string,
  opts: { attempt?: string; follow?: boolean; stream?: "stdout" | "stderr" },
  onLine: (line: LogLine) => void,
  signal?: AbortSignal,
): Promise<void> {
  const q = new URLSearchParams();
  if (opts.attempt) q.set("attempt", opts.attempt);
  if (opts.follow) q.set("follow", "true");
  if (opts.stream) q.set("stream", opts.stream);
  const qs = q.toString();
  const res = await fetch(
    `${BASE}/runs/${encodeURIComponent(run)}/steps/${stepPath(step)}/log${qs ? `?${qs}` : ""}`,
    { signal, redirect: "manual" },
  );
  signInIfNeeded(res);
  if (!res.ok || !res.body) {
    let message = `${res.status} ${res.statusText}`;
    try {
      message = ((await res.json()) as { error?: string }).error ?? message;
    } catch {
      // Keep the status.
    }
    throw new ApiError(res.status, message);
  }
  const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
  let buffered = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    buffered += value;
    let eol = buffered.indexOf("\n");
    while (eol >= 0) {
      const line = buffered.slice(0, eol);
      buffered = buffered.slice(eol + 1);
      if (line) onLine(JSON.parse(line) as LogLine);
      eol = buffered.indexOf("\n");
    }
  }
}

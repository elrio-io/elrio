// Generated from schema/api.schema.json by scripts/gen-types.mjs.
// Do not edit: run `pnpm --filter ui gen:types`.

/**
 * What a person may do, by default (decided by Jordan on 2026-12-06).
 */
export type Role = "member" | "launch" | "admin";
/**
 * An account's number: unique in the install, given in order from 1 and
 * never reused. The history names a person only by it.
 */
export type AccountNumber = number;
/**
 * An analysis's number: unique in the install, given in order from 1 and
 * never reused (ARCHITECTURE.md §18). Shown as `12`, and on the pages at
 * `/analyses/12`.
 */
export type AnalysisNumber = number;
/**
 * A project's key, such as ATLAS.
 */
export type ProjectKey = string;
/**
 * Who proposed, started or approved something.
 */
export type Actor =
  | {
      type: "operator";
    }
  | {
      for_account?: AccountNumber | null;
      name: string;
      type: "agent";
    }
  | {
      app: string;
      type: "prompt";
    }
  | {
      type: "web_page";
    }
  | {
      account: AccountNumber;
      type: "account";
    };
/**
 * A run's number from its pipeline, such as RNASEQ-14 or RNASEQ-DRAFT-7.
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[0-9A-HJKMNP-TV-Z]{26}$".
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[0-9A-HJKMNP-TV-Z]{26}$".
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[0-9A-HJKMNP-TV-Z]{26}$".
 */
export type RunNumber = string;
/**
 * Identifier for a step, input, output or param.
 */
export type Name = string;
/**
 * Where a pipeline's snapshot was taken from.
 */
export type PipelineSource =
  | {
      /**
       * The tag, branch or commit that was asked for.
       */
      asked_for: string;
      /**
       * The full commit the revision pointed to.
       */
      commit: string;
      /**
       * The folder in the repository; empty for its top.
       */
      folder: string;
      /**
       * As given, such as `github.com/your-lab/pipelines`.
       */
      repository: string;
      type: "git";
    }
  | {
      path: string;
      type: "local";
    };
/**
 * BLAKE3 digest, lowercase hex.
 */
export type Digest = string;
/**
 * Identifies one execution of a plan (a ULID).
 */
export type RunId = string;
/**
 * Where a run stands.
 */
export type RunState = ("running" | "succeeded" | "failed" | "cancelled") | "interrupted" | "lost";
/**
 * Whether a run's results count, within its analysis (ARCHITECTURE.md §18).
 */
export type Verdict =
  | {
      type: "accepted";
    }
  | {
      reason?: string | null;
      type: "rejected";
    }
  | {
      by_run: RunId;
      type: "superseded";
    }
  | {
      type: "cleared";
    };
/**
 * Who may use what an admin connected to elrio (ARCHITECTURE.md §18).
 */
export type Reach =
  | {
      type: "everyone";
    }
  | {
      key: ProjectKey;
      type: "project";
    };
/**
 * Identifies one build of a container image (a ULID). Never hashed.
 */
export type BuildId = string;
/**
 * Where a build stands.
 */
export type BuildState = ("building" | "succeeded" | "failed") | "waiting" | "lost";
/**
 * step id
 */
export type StepId = string;
export type ColumnKind = "key" | "file" | "value";
export type Event =
  | {
      /**
       * Who agreed to a run that an agent asked for: the operator, or a
       * prompt in the agent's app (ARCHITECTURE.md §15.1). Absent
       * otherwise, and in older histories.
       */
      approved_by?: Actor | null;
      /**
       * Host path of each source input, for auditing.
       */
      bindings: {
        /**
         * This interface was referenced by `undefined`'s JSON-Schema definition
         * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]*(/[A-Za-z0-9_-][A-Za-z0-9_.-]*)*$".
         */
        [k: string]: string;
      };
      engine_version: string;
      executor: string;
      /**
       * The steps that were left out before the run started, each with
       * why, such as "trim is no".
       */
      left_out?: {
        /**
         * This interface was referenced by `undefined`'s JSON-Schema definition
         * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
         */
        [k: string]: string;
      };
      /**
       * The supported pipeline the run was launched as, if any
       * (ARCHITECTURE.md §17). Absent in older histories.
       */
      pipeline?: Name | null;
      /**
       * Exactly which pipeline it ran (ARCHITECTURE.md §17). Absent in
       * older histories and for a spec file run directly.
       */
      pipeline_version?: PipelineRef | null;
      plan_hash: Digest;
      /**
       * The outputs that the pipeline marks as results, by step
       * (ARCHITECTURE.md §16.9). Absent when it marks none, and in older
       * histories.
       */
      results?: {
        /**
         * This interface was referenced by `undefined`'s JSON-Schema definition
         * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
         */
        [k: string]: Name[];
      };
      /**
       * The run's reuse plan, if it reuses results from an earlier run
       * (ARCHITECTURE.md §16.5). Absent in older histories.
       */
      reuse?: ReusePlan | null;
      /**
       * Where each samplesheet was read from. Absent in older histories.
       */
      samplesheets?: {
        /**
         * This interface was referenced by `undefined`'s JSON-Schema definition
         * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
         */
        [k: string]: string;
      };
      /**
       * Every setting, the defaults included (ARCHITECTURE.md §4.6).
       * Absent for a pipeline without any, and in older histories.
       */
      settings?: {
        [k: string]: SettingUsed;
      };
      /**
       * Who started the run: a person, or an agent by name
       * (ARCHITECTURE.md §15). Absent in older histories.
       */
      started_by?: Actor | null;
      type: "run_started";
    }
  | {
      /**
       * True once the run holds its own checked copy of it (ARCHITECTURE.md
       * §16.4). False in older histories, where runs shared one copy.
       */
      copied?: boolean;
      digest: Digest;
      /**
       * True if it was downloaded or read in for this run; false if the
       * store's imported data already had it.
       */
      fetched: boolean;
      size: number;
      source: SourceId;
      type: "source_mirrored";
    }
  | {
      step: StepId;
      task_hash: Digest;
      type: "task_ready";
    }
  | {
      manifest: Digest;
      step: StepId;
      task_hash: Digest;
      type: "task_cache_hit";
    }
  | {
      /**
       * Every blob copied in, including the manifest's and tree entries.
       */
      blobs: Digest[];
      from_run: RunId;
      manifest: Digest;
      step: StepId;
      task_hash: Digest;
      type: "task_reused";
    }
  | {
      from_run: RunId;
      reason: string;
      step: StepId;
      task_hash: Digest;
      type: "reuse_refused";
    }
  | {
      attempt: AttemptId;
      step: StepId;
      task_hash: Digest;
      type: "task_started";
    }
  | {
      attempt: AttemptId;
      step: StepId;
      task_hash: Digest;
      type: "task_succeeded";
    }
  | {
      attempt?: AttemptId | null;
      reason: FailureReason;
      step: StepId;
      task_hash: Digest;
      type: "task_failed";
    }
  | {
      attempt: AttemptId;
      step: StepId;
      task_hash: Digest;
      type: "task_cancelled";
    }
  | {
      /**
       * Every blob referenced by the manifest, including tree entries.
       */
      blobs: Digest[];
      manifest: Digest;
      step: StepId;
      task_hash: Digest;
      type: "outputs_committed";
    }
  | {
      manifest: Digest;
      step: StepId;
      task_hash: Digest;
      type: "commit_deduplicated";
    }
  | {
      committed: Digest;
      ours: Digest;
      step: StepId;
      task_hash: Digest;
      type: "determinism_violation";
    }
  | {
      step: StepId;
      task_hash: Digest;
      type: "decision_recorded";
      value: string;
    }
  | {
      /**
       * The tables that each of those steps runs over, by step. One that
       * only takes something from such a step isn't here.
       */
      over: {
        /**
         * This interface was referenced by `undefined`'s JSON-Schema definition
         * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
         */
        [k: string]: TableRead[];
      };
      /**
       * step id
       */
      step: string;
      /**
       * Its tables, by output.
       */
      tables: {
        [k: string]: TableMade;
      };
      /**
       * Each step planned from them, with its tasks. A step has none when
       * no row is for it.
       */
      tasks: {
        /**
         * This interface was referenced by `undefined`'s JSON-Schema definition
         * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
         */
        [k: string]: StepId[];
      };
      type: "steps_planned";
    }
  | {
      reason: SkipReason;
      step: StepId;
      type: "task_skipped";
      /**
       * It waited for a table that was never made, so its tasks aren't
       * known and `step` stands for all of them.
       */
      unplanned?: boolean;
    }
  | {
      /**
       * What ended a failed run (ARCHITECTURE.md §1, invariant 6). Absent
       * for succeeded and cancelled runs, and in older histories.
       */
      reason?: RunFailure | null;
      status: RunStatus;
      type: "run_finished";
    }
  | {
      from_host: string;
      /**
       * Where the new orchestrator runs, and where the old one did.
       */
      host: string;
      /**
       * When the old one was last seen, in milliseconds since the Unix
       * epoch.
       */
      last_seen_ms: number;
      /**
       * Says who is in charge from here on: one more than before.
       */
      token: number;
      type: "run_taken_over";
    }
  | {
      host: string;
      /**
       * When its orchestrator was last seen, in milliseconds since the
       * Unix epoch.
       */
      last_seen_ms: number;
      type: "run_lost";
    }
  | {
      kind: RunKind;
      number: number;
      pipeline: PipelineCode;
      type: "run_numbered";
    }
  | {
      /**
       * The analysis it is in, if any.
       */
      analysis?: AnalysisNumber | null;
      by?: Actor | null;
      /**
       * Its project; for a run in an analysis, the analysis's project at
       * that moment (the analysis's own project is the one that counts).
       */
      project?: ProjectKey | null;
      type: "run_filed";
    }
  | {
      analysis: AnalysisNumber;
      by?: Actor | null;
      type: "run_signed_off";
      verdict: Verdict;
    }
  | {
      by?: Actor | null;
      title?: string | null;
      type: "run_titled";
    }
  | {
      /**
       * Who agreed, when an agent asked.
       */
      approved_by?: Actor | null;
      by: Actor;
      type: "run_stop_asked";
    }
  | {
      /**
       * The project's setting, when that did it: this many days after the
       * run succeeded.
       */
      after_days?: number | null;
      /**
       * Who agreed, when an agent asked.
       */
      approved_by?: Actor | null;
      /**
       * Who asked. Absent when the project's setting did it.
       */
      by?: Actor | null;
      bytes: number;
      /**
       * How many files, the run's copies of its inputs included.
       */
      files: number;
      /**
       * The outputs whose files are deleted, by task.
       */
      outputs: {
        /**
         * This interface was referenced by `undefined`'s JSON-Schema definition
         * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}(\[[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63}(,[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63})*\])?$".
         */
        [k: string]: Name[];
      };
      type: "run_cleanup_started";
    }
  | {
      type: "run_cleaned_up";
    }
  | {
      attempt: number;
      cause: SourceFailure;
      retry_in_ms: number;
      source: SourceId;
      type: "source_retried";
    }
  | {
      attempts: number;
      cause: SourceFailure;
      source: SourceId;
      type: "source_failed";
    }
  | {
      attempt: AttemptId;
      step: StepId;
      task_hash: Digest;
      type: "attempt_measured";
      usage: Usage;
    }
  | {
      attempt: AttemptId;
      /**
       * False when rebuilt from the database after the machine was lost.
       */
      complete: boolean;
      readings?: SavedLog | null;
      stderr?: SavedLog | null;
      stdout?: SavedLog | null;
      step: StepId;
      task_hash: Digest;
      type: "attempt_logged";
    }
  | {
      attempt: AttemptId;
      /**
       * What went wrong on the machine; absent when it was shutting down.
       */
      fault?: MachineFault | null;
      /**
       * The cloud's notice that it was taking the machine back, if any.
       */
      notice?: ReclaimNotice | null;
      step: StepId;
      task_hash: Digest;
      type: "task_handed_back";
      /**
       * The attempt's last reading when it was handed back.
       */
      usage?: Usage | null;
      worker: string;
    }
  | {
      attempt: AttemptId;
      failure?: FailureReason | null;
      manifest: Digest;
      matched: boolean;
      outputs: {
        [k: string]: VerifiedOutput;
      };
      step: StepId;
      task_hash: Digest;
      type: "task_verified";
    };
/**
 * Which eligible steps are reused.
 */
export type Selection =
  | {
      type: "all";
    }
  | {
      steps: StepSelector[];
      type: "rerun";
    }
  | {
      steps: StepSelector[];
      type: "only";
    };
/**
 * A step name, which covers every sample of it, or one step instance, as
 * `salmon_quant` or `salmon_quant[S7]`.
 */
export type StepSelector = string;
/**
 * A param value. Floats are deliberately unsupported (ARCHITECTURE.md §3.2):
 * pass decimals as strings.
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
 */
export type ParamValue = boolean | number | string | string[];
/**
 * source id
 */
export type SourceId = string;
/**
 * Identifies one execution attempt of a task (a ULID).
 */
export type AttemptId = string;
export type FailureReason =
  | {
      code: number;
      /**
       * The last line of the tool's log that reads like an error
       * (ARCHITECTURE.md §6.4).
       */
      last_error?: string | null;
      type: "exited";
    }
  | {
      signal: number;
      type: "signalled";
    }
  | {
      type: "timed_out";
    }
  | {
      limit_mb: number;
      type: "out_of_memory";
    }
  | {
      free_mb?: number | null;
      scratch_peak_mb?: number | null;
      type: "out_of_disk";
    }
  | {
      output: Name;
      type: "missing_output";
    }
  | {
      claims: number;
      type: "worker_lost";
    }
  | {
      times: number;
      type: "machine_reclaimed";
    }
  | {
      fault: MachineFault;
      times: number;
      type: "machine_fault";
    }
  | {
      output: Name;
      type: "wrong_output_kind";
    }
  | {
      message: string;
      output: Name;
      type: "bad_table";
    }
  | {
      message: string;
      type: "engine";
    };
/**
 * The part of elrio's own work on a step that a machine failed at.
 */
export type Doing = "fetching_inputs" | "running" | "saving_results";
export type SkipReason =
  | {
      decision: StepId;
      recorded: string;
      type: "decision_gate";
    }
  | {
      type: "upstream_failed";
      upstream: StepId;
    }
  | {
      type: "upstream_skipped";
      upstream: StepId;
    }
  | {
      source: SourceId;
      type: "input_failed";
    };
/**
 * What ended a failed run.
 */
export type RunFailure =
  | {
      failed: StepId[];
      type: "steps";
    }
  | {
      cause: SourceFailure;
      source: SourceId;
      type: "source";
    }
  | {
      failed: SourceId[];
      steps: StepId[];
      type: "inputs";
    }
  | {
      message: string;
      type: "engine";
    };
/**
 * Why an input could not be copied into the store. Each message includes
 * the underlying error's whole source chain.
 */
export type SourceFailure =
  | {
      message: string;
      type: "changed";
    }
  | {
      message: string;
      type: "gone";
    }
  | {
      message: string;
      type: "denied";
    }
  | {
      message: string;
      type: "network";
    }
  | {
      message: string;
      type: "lost";
    }
  | {
      message: string;
      type: "local";
    }
  | {
      message: string;
      type: "copy_mismatch";
    };
export type RunStatus = "succeeded" | "failed" | "cancelled";
/**
 * What a run ran, which decides how it is counted (ARCHITECTURE.md §18).
 */
export type RunKind = "run" | "draft" | "test";
/**
 * A pipeline's code, such as RNASEQ.
 */
export type PipelineCode = string;
/**
 * How a figure was obtained.
 */
export type Accuracy = "exact" | "sampled" | "largest_process";
/**
 * A cloud elrio can read a reclaim notice from (ARCHITECTURE.md §14.3).
 */
export type Cloud = "aws";
export type OutputKind = "file" | "dir";
/**
 * Adds an account that may log in (ARCHITECTURE.md §19).
 * Which of `elrio cloud up` or `down` to keep in the install's history.
 */
export type Change2 = "up" | "down";
/**
 * Where a launch that did not start at once stands.
 */
export type LaunchState = "waiting" | "starting" | "started" | "failed" | "stopped";
/**
 * Something an agent can ask elrio to do. The list is closed: an action
 * that is not on it cannot be asked for.
 */
export type Action =
  | "start-run"
  | "reuse-earlier-work"
  | "rerun-with-more-memory"
  | "run-draft-on-test-data"
  | "run-draft-on-real-samples"
  | "publish-version"
  | "start-run-unasked"
  | "add-project"
  | "title-run"
  | "file-run"
  | "add-analysis"
  | "rename-analysis"
  | "file-run-in-analysis"
  | "file-analysis"
  | "manage-accounts"
  | "manage-project"
  | "connect-data"
  | "sign-off"
  | "stop-run"
  | "clean-up-run";
/**
 * One of an attempt's two output streams.
 */
export type Stream = "stdout" | "stderr";
/**
 * What happens when an agent asks for an action.
 */
export type Rule = "allowed" | "ask" | "never";
/**
 * From what a step reads, to the step.
 */
export type GraphEdge = {
  from: string;
  /**
   * The step's inputs this edge feeds; empty for a decision gate.
   */
  inputs: Name[];
  to: string;
} & GraphEdge1;
export type GraphEdge1 =
  | {
      kind: "one";
    }
  | {
      kind: "rows";
    }
  | {
      kind: "each_row";
    }
  | {
      kind: "all_rows";
    }
  | {
      key: string;
      kind: "one_row";
    }
  | {
      equals: string;
      kind: "only_if";
    };
export type NodeKind = "input" | "table" | "step" | "decision";
/**
 * What kind of folder a table can be built from (ARCHITECTURE.md §15).
 */
export type FromFolder = "fastq";
export type SettingType = "choice" | "number" | "text" | "options" | "yes_no";
/**
 * The command a task runs, with `{params.X}`, `{inputs.X}` and `{outputs.X}`
 * placeholders. `{{` and `}}` are literal braces.
 */
export type CommandTemplate =
  | {
      argv: string[];
    }
  | {
      script: string;
    };
export type ExecutorLock =
  | {
      container: {
        image_digest: string;
        platform: string;
      };
    }
  | {
      process: {};
    };
/**
 * Relative path inside the task working directory.
 */
export type RelPath = string;
/**
 * Identifies one request from an agent that a rule must allow (a ULID).
 */
export type RequestId = string;
/**
 * Where a request stands.
 */
export type RequestState = ("approved" | "declined") | "waiting" | "refused" | "allowed" | "lapsed";
/**
 * How an attempt ended.
 */
export type AttemptOutcome = "succeeded" | "failed" | "cancelled";
/**
 * The software that a task ran.
 */
export type Program =
  | {
      /**
       * A name for it, such as `salmon:1.10`, where a version in the
       * catalogue names this exact image.
       */
      image?: string | null;
      /**
       * The image's ID, which names exactly this software.
       */
      image_digest: string;
      platform: string;
      type: "container";
    }
  | {
      type: "process";
    };
/**
 * A step's state, as its label.
 */
export type StepState =
  | ("pending" | "ready" | "running" | "succeeded" | "committed" | "failed" | "skipped" | "cancelled")
  | "queued"
  | "reused";
/**
 * One way two task identities differ, in plain words.
 */
export type Change =
  | {
      a: string;
      b: string;
      type: "program";
    }
  | {
      type: "command";
    }
  | {
      name: Name;
      type: "input";
    }
  | {
      a?: string | null;
      b?: string | null;
      name: Name;
      type: "param";
    }
  | {
      type: "outputs";
    }
  | {
      type: "sandbox";
    };
export type StepStatus =
  ("only_in_a" | "only_in_b") | "same" | "reused" | "differs" | "differs_though_nothing_changed" | "unfinished";
export type Deed = {
  /**
   * Who agreed, when an agent asked.
   */
  approved_by?: Actor | null;
  /**
   * Who did it. Absent in older histories.
   */
  by?: Actor | null;
  /**
   * Its place in the run's history.
   */
  seq: number;
  /**
   * Milliseconds since the Unix epoch.
   */
  ts_ms: number;
} & Deed1;
export type Deed1 =
  | {
      type: "started";
    }
  | {
      analysis?: AnalysisNumber | null;
      /**
       * It went to a project that the caller does not see, so neither the
       * project nor the analysis is given.
       */
      hidden?: boolean;
      project?: ProjectKey | null;
      type: "filed";
    }
  | {
      title?: string | null;
      type: "titled";
    }
  | {
      type: "signed_off";
      verdict: Verdict;
    }
  | {
      type: "stop_asked";
    }
  | {
      after_days?: number | null;
      bytes: number;
      type: "cleaned_up";
    };

/**
 * Every shape the API answers with. Only its schema is used, to publish
 * `schema/api.schema.json`; it is never built.
 */
export interface ApiTypes {
  account_role: AccountRole;
  accounts: Account[];
  add_pipeline: AddPipeline;
  agent_keys: AgentKey[];
  analyses: AnalysisSummary[];
  analysis: AnalysisView;
  analysis_filing: AnalysisFiling;
  analysis_name: AnalysisName;
  browsed_folder: Folder;
  bucket_connection: BucketConnection;
  buckets: Buckets;
  build: BuildDetail;
  builds: BuildView[];
  built_table: BuiltTable;
  clean_up_run: CleanUpRun;
  cleanup_preview: CleanupPreview;
  collect_key: CollectKey;
  directory: Directory;
  entry: LoggedEvent;
  error: ApiError;
  folder: FolderListing;
  folder_of_project: FolderOfProject;
  handed_off: HandedOff;
  images_building: ImagesBuilding;
  install_change: InstallChange;
  key_hand_off: KeyHandOff;
  launch_preview: LaunchPreview;
  launch_problems: LaunchProblems;
  launch_request: LaunchRequest;
  launch_start: LaunchStart;
  launch_started: LaunchStarted;
  launch_view: LaunchView;
  launch_waiting: LaunchWaiting;
  /**
   * One line of a step's log.
   */
  log_line:
    | {
        stream: Stream;
        text: string;
        /**
         * When it left the machine, for output read while the step ran.
         */
        ts_ms?: number | null;
        type: "output";
      }
    | {
        complete: boolean;
        left_out_bytes: number;
        type: "end";
      }
    | {
        type: "none";
        why: string;
      };
  made_key: MadeKey;
  new_account: NewAccount;
  new_analysis: NewAnalysis;
  new_install_change: NewInstallChange;
  new_key: NewKey;
  new_project: NewProject;
  new_upgrade: NewUpgrade;
  open_directory: OpenDirectory;
  permissions: Permissions;
  pipeline: PipelineVersionView;
  pipeline_added: PipelineAdded;
  pipelines: PipelineListing[];
  project_cleanup: ProjectCleanup;
  project_folders: ProjectFolder[];
  project_member: ProjectMember;
  projects: ProjectView[];
  provenance: Provenance;
  reading: StreamReading;
  readings: Readings;
  request: RequestView;
  request_answer: RequestAnswer;
  request_answered: RequestAnswered;
  run: RunView;
  run_analysis: RunAnalysis;
  run_changed: RunChanged;
  run_choices: RunChoices;
  run_cleaning: RunCleaning;
  run_comparison: RunComparison;
  run_counts: RunCounts;
  run_filing: RunFiling;
  run_graph: PipelineGraph;
  run_history: RunHistory;
  run_places: RunPlaces;
  run_stopping: RunStopping;
  run_title: RunTitle;
  runs: RunSummary[];
  sign_off: SignOff;
  signed_out: SignedOut;
  stop_run: StopRun;
  upgrade: Upgrade;
  version_images: VersionImages;
  waiting: StreamWaiting;
}
/**
 * Gives an account another role.
 */
export interface AccountRole {
  role: Role;
}
/**
 * An account that may log in, or that could once: a person now, perhaps a service later.
 */
export interface Account {
  email: string;
  name: string;
  number: AccountNumber;
  /**
   * Removed accounts can no longer log in; the history still names them.
   */
  removed?: boolean;
  role: Role;
}
/**
 * Asks `elrio serve` to fetch a pipeline version from git and add it to
 * the catalogue.
 */
export interface AddPipeline {
  name: string;
  /**
   * `<repository>//<folder>@<tag, branch or commit>`.
   */
  source: string;
  version: string;
}
/**
 * A key a person made for an agent, which acts for them. The key itself
 * is shown once and never stored.
 */
export interface AgentKey {
  /**
   * The agent's name, such as `claude-code`, as the person gave it.
   */
  agent: string;
  /**
   * The person's own command line, which acts as them, with their role
   * and none of the agents' rules (`elrio login` without `--agent`).
   */
  as_person?: boolean;
  /**
   * Milliseconds since the Unix epoch.
   */
  created_ms: number;
  /**
   * When it stops working: 30 days after it was made.
   */
  expires_ms: number;
  /**
   * Random, 16 hex characters; names the key in the history.
   */
  id: string;
}
/**
 * An analysis, with how many runs are in it now.
 */
export interface AnalysisSummary {
  /**
   * Milliseconds since the Unix epoch.
   */
  created_ms: number;
  name: string;
  number: AnalysisNumber;
  /**
   * The project it is in, if any; its runs are in it too.
   */
  project?: ProjectKey | null;
  runs: number;
}
/**
 * An analysis with its runs, newest first.
 */
export interface AnalysisView {
  /**
   * Milliseconds since the Unix epoch.
   */
  created_ms: number;
  name: string;
  number: AnalysisNumber;
  /**
   * The project it is in, if any; its runs are in it too.
   */
  project?: ProjectKey | null;
  runs: RunSummary[];
}
/**
 * A run in the list of runs.
 */
export interface RunSummary {
  /**
   * The analysis it is in now, if any.
   */
  analysis?: AnalysisNumber | null;
  /**
   * Who agreed to it, when an agent asked (ARCHITECTURE.md §15.1).
   */
  approved_by?: Actor | null;
  ended_ms?: number | null;
  number?: RunNumber | null;
  /**
   * The supported pipeline it was launched as, if any.
   */
  pipeline?: string | null;
  /**
   * Exactly which pipeline it ran, where the history says.
   */
  pipeline_version?: PipelineRef | null;
  plan_hash?: Digest | null;
  /**
   * The project it is in now: its analysis's, if it has one
   * (ARCHITECTURE.md §18).
   */
  project?: ProjectKey | null;
  /**
   * The run it reused steps from, if it has a reuse plan.
   */
  reuse_from?: RunId | null;
  run_id: RunId;
  /**
   * Who started it, where the history says.
   */
  started_by?: Actor | null;
  started_ms?: number | null;
  state: RunState;
  steps: StepCounts;
  /**
   * What it is for, if someone said.
   */
  title?: string | null;
  /**
   * Its verdict within its analysis, if a person signed it off.
   */
  verdict?: VerdictView | null;
}
/**
 * Which pipeline a run ran: a catalogue version, or a snapshot taken for
 * that run alone.
 */
export interface PipelineRef {
  /**
   * The pipeline's name, when it came from the catalogue.
   */
  name?: Name | null;
  source: PipelineSource;
  /**
   * The snapshot's fingerprint: a folder tree in the store.
   */
  tree: string;
  /**
   * Its version in the catalogue; absent when it was not in it.
   */
  version?: string | null;
}
/**
 * How many steps are in each state.
 */
export interface StepCounts {
  /**
   * Whether there may be more than `total`: how many tasks a step has is
   * not always known before it starts.
   */
  at_least?: boolean;
  cancelled: number;
  /**
   * Succeeded or committed.
   */
  done: number;
  failed: number;
  pending: number;
  /**
   * Waiting for a worker machine.
   */
  queued?: number;
  reused: number;
  running: number;
  skipped: number;
  total: number;
}
/**
 * A run's verdict within its analysis, with who gave it and when.
 */
export interface VerdictView {
  by?: Actor | null;
  /**
   * Milliseconds since the Unix epoch.
   */
  ts_ms: number;
  verdict: Verdict;
}
/**
 * The project to file an analysis in, and so its runs; none when
 * `project` is absent.
 */
export interface AnalysisFiling {
  by?: Actor | null;
  project?: ProjectKey | null;
}
/**
 * An analysis's new name.
 */
export interface AnalysisName {
  by?: Actor | null;
  name: string;
}
/**
 * A folder's contents, in S3 or on this machine: names and sizes only.
 */
export interface Folder {
  files: FolderFile[];
  /**
   * Each sub-folder's `s3://` address or path, ending in `/`.
   */
  folders: string[];
  location: string;
  /**
   * How many more files and sub-folders there are than are listed here.
   */
  not_listed?: number;
}
/**
 * One file in a [`Folder`].
 */
export interface FolderFile {
  location: string;
  name: string;
  size: number;
}
/**
 * A place in one of the team's own buckets, and whose runs may use it.
 */
export interface BucketConnection {
  /**
   * `s3://<bucket>/` or `s3://<bucket>/<folder>/`.
   */
  place: string;
  to: Reach;
}
/**
 * The team's own buckets on this server, and what of them the caller's
 * projects may use (ARCHITECTURE.md §18).
 */
export interface Buckets {
  /**
   * Their names (`elrio serve --data-buckets`), for whoever may connect
   * them; otherwise empty.
   */
  buckets: string[];
  connected: BucketConnection[];
}
/**
 * One build with its log: the whole log once it ended, or what it has
 * written so far while it runs.
 */
export interface BuildDetail {
  build: BuildView;
  log: string;
}
/**
 * One build, folded from its history.
 */
export interface BuildView {
  asked_by: Actor;
  build: BuildId;
  finished_ms?: number | null;
  folder: string;
  /**
   * The machine that built it.
   */
  host?: string | null;
  /**
   * The image's exact ID, once built.
   */
  image?: string | null;
  /**
   * The platform the runtime gives the built image, such as
   * `linux/arm64`.
   */
  image_platform?: string | null;
  lock: Digest;
  /**
   * Why it failed.
   */
  message?: string | null;
  pipeline?: Name | null;
  platform: string;
  /**
   * Milliseconds since the Unix epoch.
   */
  requested_ms: number;
  /**
   * Its size as kept in the store, in bytes.
   */
  size?: number | null;
  started_ms?: number | null;
  state: BuildState;
  steps: StepId[];
  tag: string;
  toml: Digest;
}
/**
 * A table built from an S3 folder (`GET /api/v1/tables/from-folder`).
 */
export interface BuiltTable {
  columns: SheetColumn[];
  location: string;
  /**
   * The launch option it is for, such as `samplesheet`.
   */
  option: string;
  rows: PairedRow[];
  table: Name;
  /**
   * Files that made no row, such as a first read without its second.
   */
  unpaired: string[];
}
/**
 * One column of a samplesheet.
 */
export interface SheetColumn {
  /**
   * The only values the pipeline accepts, when it limits them.
   */
  choices?: string[];
  kind: ColumnKind;
  name: Name;
  /**
   * What a form fills in for every row, for the person to check.
   */
  prefill?: string | null;
}
/**
 * A row's files, paired from a folder, with the key they suggest.
 */
export interface PairedRow {
  /**
   * One per file column, in order.
   */
  files: string[];
  key: string;
}
/**
 * Asking for a run's intermediate files to be deleted (ARCHITECTURE.md
 * §16.9).
 */
export interface CleanUpRun {
  by?: Actor | null;
}
/**
 * What a cleanup of a run would delete.
 */
export interface CleanupPreview {
  bytes: number;
  /**
   * All of them together.
   */
  files: number;
  /**
   * How much space that frees: on one computer, a file that another run
   * has too takes no space of its own.
   */
  frees_bytes: number;
  /**
   * Whether the files are in S3, where the bucket may keep deleted ones
   * for a while. On one computer they are gone at once.
   */
  in_s3: boolean;
  input_bytes: number;
  /**
   * The run's own copies of its inputs. elrio keeps the imported ones.
   */
  input_files: number;
  /**
   * By step and output, the largest first. A file that several of them
   * made counts for the first.
   */
  parts: CleanupPart[];
  run_id: RunId;
}
/**
 * An output whose files a cleanup deletes, in all tasks of its step.
 */
export interface CleanupPart {
  bytes: number;
  files: number;
  /**
   * Whether it is a folder. It goes as a whole, with any file in it that
   * no step read.
   */
  folder: boolean;
  output: string;
  step: string;
}
/**
 * `elrio login` collecting its key: the code the browser brought, and the
 * verifier only the laptop knows.
 */
export interface CollectKey {
  code: string;
  verifier: string;
}
/**
 * Whom the directory switch lets in: anyone the sign-in service vouches
 * for at this domain, or, when `None`, only people an admin added.
 */
export interface Directory {
  domain?: string | null;
}
/**
 * An `entry` message of a run's stream.
 */
export interface LoggedEvent {
  event: Event;
  run_id: RunId;
  seq: number;
  /**
   * Milliseconds since the Unix epoch.
   */
  ts_ms: number;
}
/**
 * A run's choice to reuse results from one earlier run.
 */
export interface ReusePlan {
  /**
   * Who approved it. A plan proposed by an agent does not start without
   * a person here.
   */
  approved_by?: Actor | null;
  /**
   * Identifies one execution of a plan (a ULID).
   */
  from_run: string;
  proposed_by: Actor;
  /**
   * Made with `--resume`: the source run must not have succeeded.
   */
  resume: boolean;
  select: Selection;
}
/**
 * A setting that a run had, and the pipeline's own value for it.
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
 */
export interface SettingUsed {
  /**
   * Absent when the pipeline has none, so that a person had to choose.
   */
  default?: ParamValue | null;
  value: ParamValue;
}
/**
 * What a machine could not do for a step, and the error it met.
 */
export interface MachineFault {
  doing: Doing;
  message: string;
}
/**
 * A table that a step made and another runs over.
 */
export interface TableRead {
  digest: Digest;
  output: Name;
  /**
   * Identifier for a step, input, output or param.
   */
  step: string;
}
/**
 * A table that a step made while its run went on.
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
 */
export interface TableMade {
  digest: Digest;
  rows: number;
}
/**
 * What one attempt used, as recorded in the history.
 */
export interface Usage {
  /**
   * False when this is a lost worker's last heartbeat reading rather than
   * the attempt's final one.
   */
  complete: boolean;
  cpu_usec?: Figure | null;
  /**
   * The machine it ran on; absent in usage recorded before 2026-12-15.
   */
  machine?: Machine | null;
  /**
   * Without file cache; absent in usage recorded before 2026-12-06.
   */
  memory_in_use_peak_bytes?: Figure | null;
  /**
   * With file cache.
   */
  memory_peak_bytes?: Figure | null;
  requested: Resources;
  scratch_peak_bytes?: Figure | null;
  wall_ms: number;
}
/**
 * One figure and how it was obtained.
 */
export interface Figure {
  accuracy: Accuracy;
  value: number;
}
/**
 * The machine an attempt ran on, and whether its image was emulated: built
 * for another processor, as most bioinformatics images are on an Apple
 * Silicon Mac (ARCHITECTURE.md §6.4).
 */
export interface Machine {
  /**
   * True when the image was built for another processor, so it ran under
   * emulation: often 2 to 5 times slower.
   */
  emulated: boolean;
  /**
   * The image's platform, for a container, such as `linux/amd64`.
   */
  image_platform?: string | null;
  /**
   * The operating system elrio ran on, as Rust names it: `linux` or
   * `macos`.
   */
  os: string;
  /**
   * Where the step ran, in images' terms, such as `linux/arm64`: the
   * container runtime's machine for a container, this one for a process.
   */
  platform: string;
}
/**
 * What the step asked for.
 */
export interface Resources {
  cpus?: number;
  memory_mb?: number;
}
/**
 * A saved log or readings file, as recorded in the history.
 */
export interface SavedLog {
  /**
   * Uncompressed size.
   */
  bytes: number;
  /**
   * BLAKE3 digest, lowercase hex.
   */
  digest: string;
  /**
   * Path relative to the store root, e.g. `logs/<run>/count/<attempt>/stderr.log.gz`.
   */
  key: string;
  /**
   * Bytes of the stream left out to keep it under the size limit.
   */
  left_out_bytes: number;
  /**
   * Compressed size, as stored.
   */
  stored_bytes: number;
}
/**
 * A cloud's notice that it is taking a machine back, such as AWS's spot
 * interruption notice.
 */
export interface ReclaimNotice {
  /**
   * What the cloud said it would do, such as `terminate` or `stop`.
   */
  action: string;
  cloud: Cloud;
  /**
   * When, in the cloud's own words (RFC 3339 for AWS).
   */
  time: string;
}
/**
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
 */
export interface VerifiedOutput {
  committed: Digest;
  rerun: Digest;
}
/**
 * An error answer from the API.
 */
export interface ApiError {
  error: string;
}
/**
 * A folder output's entries, as the API lists them.
 */
export interface FolderListing {
  digest: Digest;
  entries: TreeEntry[];
}
export interface TreeEntry {
  digest: Digest;
  executable: boolean;
  kind: OutputKind;
  /**
   * A single path component.
   */
  name: string;
  size: number;
}
/**
 * An S3 folder to add to a project, or take from it.
 */
export interface FolderOfProject {
  /**
   * Such as `s3://lab-data/client-a/`.
   */
  folder: string;
}
/**
 * A code for the browser to take to the laptop, which collects the key
 * with it within 5 minutes.
 */
export interface HandedOff {
  code: string;
  /**
   * Set where something in front of elrio checks who is signed in before
   * elrio sees a request (ARCHITECTURE.md §19): the laptop signs in there
   * too, in the same browser.
   */
  front?: Front | null;
}
/**
 * The sign-in service as a laptop's own client of it: what stands in front
 * of elrio lets in requests that carry its access token.
 */
export interface Front {
  /**
   * The client identifier for command lines. It has no secret.
   */
  client: string;
  /**
   * Its issuer URL.
   */
  issuer: string;
}
/**
 * Builds asked for a pipeline version's images
 * (`POST /api/v1/pipelines/{name}/{version}/builds`).
 */
export interface ImagesBuilding {
  /**
   * Images whose builds started, or were running already.
   */
  building: ImageWait[];
  /**
   * Images built already.
   */
  built: ImageWait[];
}
/**
 * An image a launch waits for.
 */
export interface ImageWait {
  /**
   * The steps that use it.
   */
  steps: string[];
  /**
   * The image's name, made from its recipe; its builds carry the same
   * `tag`.
   */
  tag: string;
}
/**
 * `elrio cloud up` or `down`, as the install's history keeps it.
 */
export interface InstallChange {
  by: Actor;
  change: Change2;
  /**
   * When, in milliseconds since the Unix epoch.
   */
  ts_ms: number;
  version: string;
}
/**
 * Asks for a key for an agent on the laptop that sent `challenge`, from
 * the page `elrio login --agent` opens.
 */
export interface KeyHandOff {
  /**
   * The agent's name, such as `claude-code`; ignored for the command
   * line.
   */
  agent: string;
  /**
   * A key for the person's own command line, acting as them, from
   * `elrio login` without `--agent`.
   */
  as_person?: boolean;
  /**
   * From `elrio login`: 64 hex characters.
   */
  challenge: string;
}
/**
 * What a launch would do. Nothing has started.
 */
export interface LaunchPreview {
  /**
   * The analysis it would be filed in, if any.
   */
  analysis?: AnalysisNumber | null;
  /**
   * Whether this server may start it: false without `--allow-launch`.
   */
  can_start: boolean;
  /**
   * When the preview is forgotten, in milliseconds since the Unix epoch.
   */
  expires_ms: number;
  /**
   * Every file the run would read.
   */
  files: PreviewFile[];
  /**
   * Each table's keys, one per task of a step that runs per row.
   */
  keys: {
    [k: string]: string[];
  };
  /**
   * The steps that would not run, each with why, such as "trim is no".
   */
  left_out?: {
    /**
     * This interface was referenced by `undefined`'s JSON-Schema definition
     * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
     */
    [k: string]: string;
  };
  /**
   * Of the caller's projects, the only ones it can go in, because it
   * reads files in a bucket that is connected to those alone. Absent when
   * any will do, and when it already has a project that will.
   */
  only_projects?: ProjectKey[] | null;
  pipeline: string;
  /**
   * The catalogue version it would run, with its snapshot and source.
   */
  pipeline_version?: PipelineRef | null;
  plan_hash: Digest;
  /**
   * Names this preview when starting it; usable once, for an hour.
   */
  preview: string;
  /**
   * The project it would be filed in, if any (ARCHITECTURE.md §18): its
   * analysis's, when it has one.
   */
  project?: ProjectKey | null;
  /**
   * What would be reused, when reuse options were given.
   */
  reuse?: Preview | null;
  /**
   * Every setting, with the defaults.
   */
  settings?: {
    [k: string]: SettingUsed;
  };
  /**
   * Each step, with how many times it would run (once per sample for a
   * step that runs per sample).
   */
  steps: StepCount[];
  /**
   * Its title, if one was given.
   */
  title?: string | null;
  /**
   * Images it needs that are not built yet: starting it waits for their
   * builds, which have started (ARCHITECTURE.md §6.7).
   */
  waiting_for?: ImageWait[];
  /**
   * What to know before starting it, in words, such as a step that asks
   * for more memory than Docker has on a server that runs steps itself
   * (`crate::fit`).
   */
  warnings?: string[];
}
/**
 * One file a launch would read.
 */
export interface PreviewFile {
  /**
   * The input, or a samplesheet's file as `table/sample/column/index`.
   */
  input: string;
  location: string;
  size: number;
}
export interface Preview {
  /**
   * Whether more than `to_run` may run: how many tasks some step has
   * depends on a table that a step has yet to make.
   */
  at_least?: boolean;
  from_run: RunId;
  reused: number;
  steps: PreviewStep[];
  to_run: number;
}
/**
 * One step of a previewed run.
 */
export interface PreviewStep {
  /**
   * Why it would run, or a note on a reused step, in plain words.
   */
  reason?: string | null;
  reused: boolean;
  step: StepId;
}
/**
 * A step and how many times it would run.
 */
export interface StepCount {
  /**
   * Absent when a table that a step makes during the run decides it.
   */
  count?: number | null;
  /**
   * The step that makes the table that it waits for.
   */
  made_by?: string | null;
  step: string;
  /**
   * The most times it would run, when `count` is absent and the table has
   * a `max_rows`.
   */
  up_to?: number | null;
}
/**
 * A launch's problems; `422` from a preview.
 */
export interface LaunchProblems {
  error: string;
  problems: LaunchProblem[];
}
/**
 * One thing wrong with a launch's inputs, with the input or samplesheet
 * it concerns.
 */
export interface LaunchProblem {
  input?: Name | null;
  /**
   * The key of the row a samplesheet problem is about.
   */
  key?: string | null;
  /**
   * In plain words, such as "B has no fastq_2 file".
   */
  message: string;
  samplesheet?: Name | null;
  setting?: Name | null;
}
/**
 * A launch to preview: a supported pipeline, a location for each option,
 * and the reuse options.
 */
export interface LaunchRequest {
  /**
   * The analysis to file the run in, and so its project; not with
   * `project`.
   */
  analysis?: AnalysisNumber | null;
  /**
   * A local path or `s3://` URL for each option, keyed by the option's
   * name with or without its `--`, such as `samplesheet` or `--genome`.
   */
  options?: {
    [k: string]: string;
  };
  /**
   * A supported pipeline's name, as `GET /api/v1/pipelines` lists it.
   */
  pipeline: string;
  /**
   * The project to file the run in, by its key; none when absent
   * (ARCHITECTURE.md §18).
   */
  project?: ProjectKey | null;
  reuse?: ReuseRequest | null;
  /**
   * The settings to choose, by name, such as `peaks` (ARCHITECTURE.md
   * §4.6). The others have their defaults.
   */
  settings?: {
    [k: string]: ParamValue;
  };
  /**
   * A table's CSV text instead of its location, keyed by its option,
   * such as one the launch form built. elrio keeps it in its store.
   */
  tables?: {
    [k: string]: string;
  };
  /**
   * A title saying what the run is for.
   */
  title?: string | null;
}
/**
 * Reuse from a named run, as `elrio run`'s options.
 */
export interface ReuseRequest {
  rerun?: string[];
  resume?: string | null;
  reuse_from?: string | null;
  reuse_only?: string[];
}
/**
 * Starts a previewed launch.
 */
export interface LaunchStart {
  analysis?: AnalysisNumber | null;
  preview: string;
  /**
   * A project and title chosen when starting, such as on the launch
   * form's last step, in place of the preview's.
   */
  project?: ProjectKey | null;
  /**
   * Who is starting it; a person when absent.
   */
  started_by?: Actor | null;
  title?: string | null;
}
/**
 * A run that has started, is `starting`, or will start by itself once the
 * images in `waiting_for` are built, or the upgrade of elrio under way is
 * done.
 */
export interface LaunchStarted {
  run_id: RunId;
  /**
   * It is taking more than a few seconds to start, as when its images
   * are copied first. `GET /api/v1/launches/{run_id}` says how it goes.
   */
  starting?: boolean;
  waiting_for?: ImageWait[];
  /**
   * It waits for an upgrade that is replacing the server machine
   * (ARCHITECTURE.md §14.7), and starts once that is done.
   */
  waiting_for_upgrade?: boolean;
}
/**
 * A launch that did not start at once (`GET /api/v1/launches/{run}`).
 */
export interface LaunchView {
  /**
   * Milliseconds since the Unix epoch.
   */
  asked_ms: number;
  /**
   * Why nothing ran, when it failed; or, while it starts, what to know.
   */
  message?: string | null;
  pipeline: string;
  /**
   * Identifies one execution of a plan (a ULID).
   */
  run_id: string;
  state: LaunchState;
  /**
   * Who stopped it, when it was stopped.
   */
  stopped_by?: Actor | null;
  /**
   * The images it waits for; none when it waits for an upgrade that is
   * replacing the server machine, or is starting.
   */
  waiting_for: ImageWait[];
}
/**
 * A launch an agent asked for that waits for a person (ARCHITECTURE.md
 * §15.1). Nothing has started.
 */
export interface LaunchWaiting {
  /**
   * The actions it asks for, each of whose rules is "ask a person".
   */
  actions: Action[];
  /**
   * On a server with logins, the page where a logged-in person approves
   * it: `/requests`. Neither a key nor an app prompt can (§19).
   */
  approve_at?: string | null;
  /**
   * How a person approves it: the command, on a server without logins,
   * or where on the web, on one with logins.
   */
  approve_with: string;
  /**
   * Names the request when answering it.
   */
  request: string;
  /**
   * The run it starts or changes once approved; absent for filing an
   * analysis.
   */
  run_id?: RunId | null;
  /**
   * What the person is asked to agree to, in words.
   */
  summary: string;
  /**
   * Always "a person".
   */
  waiting_for: string;
}
/**
 * A key just made: the key itself is shown this once.
 */
export interface MadeKey {
  key: AgentKey;
  /**
   * The key, starting `elrio_key_`; never shown again.
   */
  token: string;
}
export interface NewAccount {
  email: string;
  name: string;
  role: Role;
}
/**
 * An analysis to add, optionally in a project.
 */
export interface NewAnalysis {
  by?: Actor | null;
  name: string;
  project?: ProjectKey | null;
}
/**
 * An up or a down to record: `elrio cloud down` sends it before the
 * server goes, `elrio cloud up` once it answers again.
 */
export interface NewInstallChange {
  change: Change2;
  /**
   * The version the server runs.
   */
  version: string;
}
/**
 * Makes a key for an agent, which acts for the logged-in person.
 */
export interface NewKey {
  /**
   * The agent's name, such as `claude-code`.
   */
  agent: string;
}
/**
 * A project to add (ARCHITECTURE.md §18). Its key is suggested from its
 * name when absent.
 */
export interface NewProject {
  /**
   * Who adds it; a person when absent.
   */
  by?: Actor | null;
  key?: ProjectKey | null;
  name: string;
}
/**
 * An upgrade to record: `elrio cloud upgrade` sends it once the server
 * runs the new version (ARCHITECTURE.md §14.7).
 */
export interface NewUpgrade {
  /**
   * The version before, if known.
   */
  from?: string | null;
  /**
   * The version the server runs now.
   */
  to: string;
}
/**
 * Opens the directory switch for the company's domain.
 */
export interface OpenDirectory {
  /**
   * Such as `example.com`.
   */
  domain: string;
}
/**
 * What agents may do: every action with its rule; and what the caller may
 * do, and who they are on a server with logins (ARCHITECTURE.md §19).
 */
export interface Permissions {
  /**
   * Who is logged in, on a server with logins.
   */
  account?: Account | null;
  actions: PermissionRule[];
  /**
   * Whether this server fetches new pipeline versions from git when
   * asked: true with `--allow-catalogue`.
   */
  adds_versions?: boolean;
  /**
   * The actions this caller may take: every one with `--allow-launch`
   * and no logins, their role's with logins, none without
   * `--allow-launch`.
   */
  can?: Action[];
  /**
   * Whether this server lets programs and pages start runs, add projects,
   * and title and file runs: true with `--allow-launch`.
   */
  can_change?: boolean;
  /**
   * Whether adding an account emails an invite, and an admin can send
   * it again: true with Cognito (`--cognito-user-pool`).
   */
  invites?: boolean;
  /**
   * Whether the launch form may list and use files on the machine this
   * server runs on: true with `--allow-launch` and no logins.
   */
  local_files?: boolean;
  /**
   * The elrio version this server runs.
   */
  version?: string;
}
export interface PermissionRule {
  action: Action;
  rule: Rule;
  /**
   * What the action does, in words.
   */
  what: string;
}
/**
 * A catalogue version with its graph of steps
 * (`GET /api/v1/pipelines/{name}/{version}`).
 */
export interface PipelineVersionView {
  added_by: Actor;
  /**
   * When it joined the catalogue, in milliseconds since the Unix epoch.
   */
  added_ms: number;
  default: boolean;
  /**
   * What the pipeline does, if it says.
   */
  description?: string | null;
  error?: string | null;
  graph: PipelineGraph;
  name: string;
  options: LaunchOption[];
  retired: boolean;
  /**
   * The settings that a launch may choose.
   */
  settings?: LaunchSetting[];
  source: PipelineSource;
  tree: Digest;
  version: string;
}
/**
 * What a pipeline's steps read, and from where (ARCHITECTURE.md §15).
 */
export interface PipelineGraph {
  edges: GraphEdge[];
  /**
   * Inputs, then tables, then steps, each by name.
   */
  nodes: GraphNode[];
}
/**
 * An input, a table or a step.
 */
export interface GraphNode {
  /**
   * What a step runs, with its placeholders: one command, or one for each
   * of its variants that has its own.
   */
  commands?: StepCommand[];
  /**
   * The table a step runs once per row of: a samplesheet, or a step's
   * output that is one. The first, for a step run once per combination of
   * several.
   */
  for_each?: Name | null;
  /**
   * `inputs.<name>`, `tables.<name>` or `steps.<name>`.
   */
  id: string;
  /**
   * A step's container image, as the spec names it.
   */
  image?: string | null;
  kind: NodeKind;
  name: Name;
  /**
   * The settings that a step needs to run at all, such as "trim is yes"
   * (ARCHITECTURE.md §4.6).
   */
  only_if?: string[];
  /**
   * A run may go without this input.
   */
  optional?: boolean;
  /**
   * A step's outputs, by name.
   */
  outputs?: Name[];
  /**
   * The CPUs and memory a step asks for.
   */
  resources?: Resources1 | null;
  /**
   * What picks between a step's variants, such as `row.mode`.
   */
  variants_by?: string | null;
}
/**
 * A step's command, as the pipeline writes it.
 */
export interface StepCommand {
  /**
   * A shell script, or a command's words with spaces between them, in
   * quotes where a shell would read more into one.
   */
  command: string;
  /**
   * The variant it is for, if not every task runs it.
   */
  variant?: string | null;
}
export interface Resources1 {
  cpus?: number;
  memory_mb?: number;
}
/**
 * One option a launch can give: a samplesheet or an input.
 */
export interface LaunchOption {
  /**
   * For a samplesheet: its columns.
   */
  columns?: SheetColumn[];
  /**
   * The spec's own location, which the option replaces.
   */
  default?: string | null;
  /**
   * What it is, if the pipeline says.
   */
  description?: string | null;
  /**
   * For a samplesheet: the kind of folder it can be built from, if its
   * pipeline allows that.
   */
  from_folder?: FromFolder | null;
  input?: Name | null;
  /**
   * True when the spec gives no location of its own, and no run starts
   * without one.
   */
  must_be_given: boolean;
  /**
   * As typed, such as `--genome`.
   */
  option: string;
  /**
   * A run may go without it (ARCHITECTURE.md §4.6).
   */
  optional?: boolean;
  samplesheet?: Name | null;
}
/**
 * A setting that a launch may choose (ARCHITECTURE.md §4.6).
 */
export interface LaunchSetting {
  /**
   * The values of a `choice`.
   */
  choices?: string[];
  /**
   * Its value when nobody chooses one. Without it, the person must.
   */
  default?: ParamValue | null;
  /**
   * What it does, for the people who choose it. Not part of the plan.
   */
  description?: string | null;
  /**
   * The largest value of a `number`.
   */
  max?: number | null;
  /**
   * The smallest value of a `number`.
   */
  min?: number | null;
  /**
   * Identifier for a step, input, output or param.
   */
  name: string;
  /**
   * As typed, such as `--min-length`.
   */
  option: string;
  type: SettingType;
}
/**
 * A version in the catalogue, once added.
 */
export interface PipelineAdded {
  /**
   * Images its steps need whose builds started when it was added.
   */
  building?: ImageWait[];
  default: boolean;
  /**
   * What happened, in words.
   */
  message: string;
  name: string;
  source: PipelineSource;
  tree: Digest;
  version: string;
}
/**
 * A pipeline in the catalogue, as `elrio pipelines` lists it.
 */
export interface PipelineListing {
  /**
   * A pipeline's code, such as RNASEQ.
   */
  code: string;
  name: string;
  /**
   * Oldest first; empty for a pipeline that has joined with no versions.
   */
  versions: VersionListing[];
}
/**
 * One version of a pipeline: its options, or why it cannot be launched.
 */
export interface VersionListing {
  added_by: Actor;
  /**
   * When it joined the catalogue, in milliseconds since the Unix epoch.
   */
  added_ms: number;
  default: boolean;
  /**
   * What the pipeline does, if it says.
   */
  description?: string | null;
  error?: string | null;
  options: LaunchOption[];
  retired: boolean;
  /**
   * The settings that a launch may choose.
   */
  settings?: LaunchSetting[];
  source: PipelineSource;
  tree: Digest;
  version: string;
}
/**
 * When a project's runs are cleaned up by themselves (ARCHITECTURE.md
 * §16.9).
 */
export interface ProjectCleanup {
  /**
   * This many days after each succeeds; absent for only by hand.
   */
  after_days?: number | null;
}
/**
 * An S3 folder that only its project's members may browse or launch on.
 */
export interface ProjectFolder {
  /**
   * `s3://<bucket>/<folder>/`.
   */
  folder: string;
  project: ProjectKey;
}
/**
 * An account to add to a project's members: its number or email.
 */
export interface ProjectMember {
  /**
   * Such as `3` or `lee@example.com`.
   */
  account: string;
}
/**
 * A project, with how many runs are in it now.
 */
export interface ProjectView {
  /**
   * Its runs are cleaned up this many days after they succeed; absent
   * when that is only done by hand (ARCHITECTURE.md §16.9).
   */
  cleanup_after_days?: number | null;
  /**
   * Milliseconds since the Unix epoch.
   */
  created_ms: number;
  key: ProjectKey;
  name: string;
  runs: number;
}
export interface Provenance {
  blob: Digest;
  /**
   * Usually one. Several if identical bytes were produced by different tasks.
   */
  producers: Producer[];
}
export interface Producer {
  /**
   * Which of the task's outputs is this blob (`manifest` for the manifest
   * itself; empty if it is a file inside a directory output).
   */
  as_outputs: string[];
  command: CommandTemplate;
  committed_at_ms: number;
  executor: ExecutorLock;
  /**
   * What the step called the file, such as `volcano.png`; absent for one
   * inside a folder output, or for a manifest.
   */
  file_name?: string | null;
  hermetic: boolean;
  /**
   * A name for the container image, such as `salmon:1.10`, where a
   * version in the catalogue names this exact image.
   */
  image?: string | null;
  inputs: {
    [k: string]: ProvenanceInput;
  };
  manifest: Digest;
  params: {
    [k: string]: ParamValue;
  };
  /**
   * Runs that reused this result, copied in from this run or from a run
   * that had reused it.
   */
  reused_by: RunId[];
  run_id: RunId;
  /**
   * The run's number, such as RNASEQ-14, if it has one.
   */
  run_number?: RunNumber | null;
  /**
   * The run's verdict within its analysis, if a person signed it off.
   */
  run_verdict?: Verdict | null;
  step: StepId;
  /**
   * The tables, made by other steps of the run, whose rows its step runs
   * for: they say that this task was there at all, and its values.
   */
  tables?: ProvenanceTable[];
  task_hash: Digest;
}
/**
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
 */
export interface ProvenanceInput {
  items: ProvenanceItem[];
  list: boolean;
}
export interface ProvenanceItem {
  /**
   * With `recursive`: this file's history is given earlier in the same
   * answer, so it is not repeated here and `provenance` is absent.
   */
  already_shown?: boolean;
  digest: Digest;
  /**
   * Present with `recursive`. Empty producers means a source input.
   */
  provenance?: Provenance | null;
  stage_as: RelPath;
}
/**
 * A table that a step made and another runs over.
 */
export interface ProvenanceTable {
  already_shown?: boolean;
  digest: Digest;
  output: Name;
  /**
   * Present with `recursive`, as for an input.
   */
  provenance?: Provenance | null;
  /**
   * Identifier for a step, input, output or param.
   */
  step: string;
}
/**
 * A `reading` message of a run's stream.
 */
export interface StreamReading {
  reading: ReadingView;
  step: string;
}
/**
 * A running attempt's latest reading.
 */
export interface ReadingView {
  attempt: AttemptId;
  reading: Reading;
  requested: Resources2;
  /**
   * Order within the attempt, from 1.
   */
  seq: number;
  ts_ms: number;
}
/**
 * What a running attempt has used so far. Executors send one every
 * reading interval and a last one before `execute` returns.
 */
export interface Reading {
  cpu_usec?: Figure | null;
  elapsed_ms: number;
  /**
   * Memory with file cache: what the kernel counts against the step.
   */
  memory_bytes?: Figure | null;
  /**
   * Memory the step needs and cannot give back: without file cache.
   * Absent in readings recorded before 2026-12-06.
   */
  memory_in_use_bytes?: Figure | null;
  memory_in_use_peak_bytes?: Figure | null;
  memory_peak_bytes?: Figure | null;
  /**
   * Output and temporary folders only, never the staged inputs.
   */
  scratch_bytes?: Figure | null;
  scratch_peak_bytes?: Figure | null;
}
/**
 * What the step asked for.
 */
export interface Resources2 {
  cpus?: number;
  memory_mb?: number;
}
/**
 * An attempt's readings.
 */
export interface Readings {
  attempt: AttemptId;
  readings: TimedReadingView[];
  /**
   * What the step asked for, when known.
   */
  requested?: Resources1 | null;
  step: string;
}
/**
 * A reading with when it was taken.
 */
export interface TimedReadingView {
  reading: Reading;
  ts_ms: number;
}
/**
 * One request, folded from its history.
 */
export interface RequestView {
  /**
   * What it asks, in words, for a request that starts no run, such as
   * "file RNASEQ-3 in ATLAS".
   */
  about?: string | null;
  actions: Action[];
  /**
   * The operator, a prompt in the agent's app, or a logged-in account.
   */
  answered_by?: Actor | null;
  answered_ms?: number | null;
  /**
   * Milliseconds since the Unix epoch.
   */
  asked_ms: number;
  /**
   * Who proposed, started or approved something.
   */
  by:
    | {
        type: "operator";
      }
    | {
        for_account?: AccountNumber | null;
        name: string;
        type: "agent";
      }
    | {
        app: string;
        type: "prompt";
      }
    | {
        type: "web_page";
      }
    | {
        account: AccountNumber;
        type: "account";
      };
  /**
   * What a person may do, by default (decided by Jordan on 2026-12-06).
   */
  needs: "member" | "launch" | "admin";
  /**
   * The pipeline it starts; empty for a request that starts no run.
   */
  pipeline: string;
  request: RequestId;
  /**
   * The run it starts, would have started, or changes.
   */
  run_id?: RunId | null;
  state: RequestState;
  /**
   * What a request still waiting would do, in words, such as
   * "claude-code asks to start rnaseq on 2 samples (8 files, 38.0 GB)";
   * kept with the request while it waits.
   */
  summary?: string | null;
}
/**
 * An answer to a waiting request. Only a person answers: the operator, or
 * whoever answered a prompt in the agent's app. An agent cannot.
 */
export interface RequestAnswer {
  approved: boolean;
  /**
   * Who proposed, started or approved something.
   */
  by?:
    | {
        type: "operator";
      }
    | {
        for_account?: AccountNumber | null;
        name: string;
        type: "agent";
      }
    | {
        app: string;
        type: "prompt";
      }
    | {
        type: "web_page";
      }
    | {
        account: AccountNumber;
        type: "account";
      };
}
/**
 * A request, answered.
 */
export interface RequestAnswered {
  analysis?: AnalysisNumber | null;
  approved: boolean;
  /**
   * What was answered: `start`, `stop_run`, `clean_up_run`, `file_run`,
   * `file_run_in_analysis`, `file_analysis` or `add_version`.
   */
  kind: string;
  /**
   * Where a filed run or analysis is now, on yes to a filing
   * (ARCHITECTURE.md §18).
   */
  project?: ProjectKey | null;
  request: RequestId;
  /**
   * The run that started, or was filed, on yes.
   */
  run_id?: RunId | null;
  /**
   * The run has not started yet: it waits for its images or an upgrade,
   * or is taking more than a few seconds to start.
   * `GET /api/v1/launches/{run_id}` says how it goes.
   */
  starting?: boolean;
}
/**
 * A whole run.
 */
export interface RunView {
  /**
   * The analysis it is in now, if any.
   */
  analysis?: AnalysisNumber | null;
  /**
   * Who agreed to it, when an agent asked (ARCHITECTURE.md §15.1).
   */
  approved_by?: Actor | null;
  /**
   * The pipeline's settings, as chosen when the run started, with the
   * defaults (ARCHITECTURE.md §4.6). Empty for a pipeline without any.
   */
  chosen?: {
    [k: string]: SettingUsed;
  };
  /**
   * Its cleanup, if its intermediate files were deleted.
   */
  cleanup?: CleanupView | null;
  ended_ms?: number | null;
  /**
   * Where its orchestrator runs, and how long ago it was seen, while
   * unfinished.
   */
  host?: string | null;
  inputs: InputProgress;
  /**
   * Only while it waits to be taken over.
   */
  interrupted?: InterruptedView | null;
  last_seen_s?: number | null;
  /**
   * The steps that were left out before it started, each with why, such
   * as "trim is no".
   */
  left_out?: {
    /**
     * This interface was referenced by `undefined`'s JSON-Schema definition
     * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
     */
    [k: string]: string;
  };
  lost?: LostRecord | null;
  /**
   * Why no worker machine can start for its waiting work, as when an AWS
   * account is not allowed one. `elrio serve` on the machine that asks
   * for them fills it in.
   */
  no_workers?: string | null;
  number?: RunNumber | null;
  /**
   * The numbers of the other runs that this view names: the ones its
   * steps were reused from, and the one that supersedes it.
   */
  numbers?: {
    [k: string]: RunNumber;
  };
  /**
   * The steps in the order that the history first names them, which is
   * one they can run in. A step run once per row is here once.
   */
  order?: string[];
  /**
   * The supported pipeline it was launched as, if any.
   */
  pipeline?: string | null;
  /**
   * Exactly which pipeline it ran, where the history says.
   */
  pipeline_version?: PipelineRef | null;
  plan_hash?: Digest | null;
  /**
   * Every step that the run has or will have, in an order they can run in.
   * Empty when that is not known.
   */
  planned?: PlannedStep[];
  /**
   * The project it is in now: its analysis's, if it has one
   * (ARCHITECTURE.md §18).
   */
  project?: ProjectKey | null;
  /**
   * What ended a failed run.
   */
  reason?: RunFailure | null;
  /**
   * The run it may reuse steps from, if it has a reuse plan.
   */
  reuse_from?: RunId | null;
  run_id: RunId;
  /**
   * Where each samplesheet was read from, by samplesheet.
   */
  samplesheets?: {
    [k: string]: string;
  };
  /**
   * Each step's settings, read from the manifests by [`load_outputs`]; a
   * step with no result yet is not here. One that is not the same in
   * every task of the step is null.
   */
  settings?: {
    [k: string]: {
      [k: string]: ParamValue | null;
    };
  };
  /**
   * Every file it read from outside, by name.
   */
  sources?: SourceView[];
  /**
   * Who started it, where the history says.
   */
  started_by?: Actor | null;
  started_ms?: number | null;
  /**
   * Where a run stands.
   */
  state: ("running" | "succeeded" | "failed" | "cancelled") | "interrupted" | "lost";
  /**
   * How it finished, if it did.
   */
  status?: RunStatus | null;
  steps: {
    [k: string]: StepView;
  };
  /**
   * Who asked for it to stop, if anyone did (ARCHITECTURE.md §15.2). It
   * is stopping until it has ended.
   */
  stop?: StopView | null;
  /**
   * Each time it was taken over, oldest first.
   */
  taken_over?: TakeoverView[];
  /**
   * What it is for, if someone said.
   */
  title?: string | null;
  /**
   * Its verdict within its analysis, if a person signed it off.
   */
  verdict?: VerdictView | null;
}
/**
 * A cleanup of a run (ARCHITECTURE.md §16.9).
 */
export interface CleanupView {
  /**
   * The project's setting, when that did it.
   */
  after_days?: number | null;
  /**
   * Who agreed, when an agent asked.
   */
  approved_by?: Actor | null;
  /**
   * Who asked; absent when the project's setting did it.
   */
  by?: Actor | null;
  bytes: number;
  /**
   * Whether every file is gone. Until then the cleanup goes on, or was
   * interrupted and will be finished.
   */
  done: boolean;
  /**
   * How many files it deletes, and how big they are together.
   */
  files: number;
  /**
   * Milliseconds since the Unix epoch.
   */
  ts_ms: number;
}
/**
 * How far copying a run's inputs has got.
 */
export interface InputProgress {
  copied: number;
  /**
   * Bytes of the copied inputs, and of those copied in this run.
   */
  copied_bytes: number;
  failed: {
    [k: string]: SourceFailure;
  };
  fetched_bytes: number;
  retrying: {
    [k: string]: InputRetry;
  };
  total: number;
  /**
   * Copies queued for a worker that no worker has taken yet, as while a
   * worker machine starts on AWS.
   */
  waiting_for_worker?: number;
}
/**
 * An input copy being retried.
 */
export interface InputRetry {
  /**
   * The try that failed.
   */
  attempt: number;
  cause: SourceFailure;
  retry_in_ms: number;
}
/**
 * A run that waits to be taken over (ARCHITECTURE.md §14.8).
 */
export interface InterruptedView {
  /**
   * Where its orchestrator ran.
   */
  host: string;
  last_seen_ms: number;
  /**
   * When it is lost, unless it is taken over by then.
   */
  until_ms: number;
}
/**
 * A loss the history records.
 */
export interface LostRecord {
  host: string;
  last_seen_ms: number;
}
/**
 * A step that a run has, or will have.
 */
export interface PlannedStep {
  /**
   * The step that makes that table.
   */
  made_by?: string | null;
  name: string;
  /**
   * Whether it runs once per row of a table.
   */
  per_row: boolean;
  /**
   * How many tasks it has. Absent when only the samplesheet says, as for
   * a step that runs for some of its rows, or a table whose rows may name
   * no file: elrio never reads that file again, because it may have
   * changed since.
   */
  tasks?: number | null;
  /**
   * The most tasks it can have, while that is all that is known: it runs
   * once per row of a table that a step has yet to make.
   */
  up_to?: number | null;
}
/**
 * A file or folder that went into a run from outside it.
 */
export interface SourceView {
  /**
   * The run's own copy of it, once it has one.
   */
  digest?: Digest | null;
  /**
   * Where it was read from: a path or an `s3://` address.
   */
  location: string;
  /**
   * The name the pipeline gives it, such as `genome`; for a file that a
   * samplesheet names, `<samplesheet>/<row>/<column>/<number>`.
   */
  name: string;
  size?: number | null;
}
/**
 * One step of a run.
 */
export interface StepView {
  attempts: AttemptView[];
  decision?: string | null;
  /**
   * When its latest attempt, or a failure without one, ended.
   */
  ended_ms?: number | null;
  /**
   * Why it last failed, including failures with no attempt.
   */
  failure?: FailureReason | null;
  /**
   * The name before `[sample]`, such as `count`.
   */
  group: string;
  /**
   * The row's key, for a step run once per row of a table.
   */
  key?: string | null;
  /**
   * Its output manifest, once committed or reused.
   */
  manifest?: Digest | null;
  /**
   * The step's name, such as `count[alpha]`.
   */
  name: string;
  /**
   * Its outputs, read from the manifest by [`load_outputs`]; empty until
   * then.
   */
  outputs: OutputView[];
  /**
   * The software that made them, read with them.
   */
  program?: Program | null;
  /**
   * The latest reading of its current attempt.
   */
  reading?: ReadingView | null;
  /**
   * The run it was reused from, when it was reused from a named run.
   */
  reused_from?: RunId | null;
  skipped?: SkipReason | null;
  state: StepState;
  task_hash?: Digest | null;
  /**
   * Since when it has waited for a worker machine, while it does.
   */
  waiting_since_ms?: number | null;
}
/**
 * One attempt of a step.
 */
export interface AttemptView {
  ended_ms?: number | null;
  /**
   * Each time its machine went away while running it, and it went back
   * on the queue, oldest first.
   */
  handed_back: HandBackView[];
  id: AttemptId;
  /**
   * False when its logs were rebuilt after its machine was lost.
   */
  logs_complete?: boolean | null;
  outcome?: AttemptOutcome | null;
  readings?: SavedLog | null;
  /**
   * Why it failed.
   */
  reason?: FailureReason | null;
  started_ms: number;
  stderr?: SavedLog | null;
  stdout?: SavedLog | null;
  /**
   * Its final figures, once it has ended.
   */
  usage?: Usage | null;
}
/**
 * A machine that went away while running an attempt (ARCHITECTURE.md
 * §14.3).
 */
export interface HandBackView {
  /**
   * What the machine could not do; absent when it was shutting down.
   */
  fault?: MachineFault | null;
  /**
   * The cloud's notice that it was taking the machine back, if any:
   * "its machine was reclaimed" rather than "its machine shut down".
   */
  notice?: ReclaimNotice | null;
  /**
   * When the hand-back was recorded, which is when the attempt ended.
   */
  ts_ms: number;
  /**
   * The attempt's last reading then.
   */
  usage?: Usage | null;
  worker: string;
}
/**
 * One output of a step.
 */
export interface OutputView {
  /**
   * Whether its files were deleted when the run was cleaned up.
   */
  deleted?: boolean;
  digest: Digest;
  /**
   * What the step called the file or folder, such as `volcano.png`.
   */
  file_name?: string;
  kind: OutputKind;
  name: string;
  /**
   * Whether another step of the run read it, or a file in it. What no
   * step read is an end result of the run, once the run has succeeded.
   */
  read_by_a_step?: boolean;
  /**
   * Whether it is a result of the run: no step read it, or the pipeline
   * marks it as one (ARCHITECTURE.md §16.9). True too before the run has
   * succeeded, for what no step has read yet.
   */
  result?: boolean;
  size: number;
}
/**
 * Someone's asking for a run to stop.
 */
export interface StopView {
  /**
   * Who agreed, when an agent asked.
   */
  approved_by?: Actor | null;
  by: Actor;
  /**
   * Milliseconds since the Unix epoch.
   */
  ts_ms: number;
}
/**
 * One time that another orchestrator took the run over.
 */
export interface TakeoverView {
  from_host: string;
  host: string;
  /**
   * When the one before was last seen.
   */
  last_seen_ms: number;
  ts_ms: number;
}
/**
 * The analysis to file a run in, or none when `analysis` is absent
 * (ARCHITECTURE.md §18). It takes the analysis's project; leaving keeps
 * the project it had through it.
 */
export interface RunAnalysis {
  analysis?: AnalysisNumber | null;
  by?: Actor | null;
}
/**
 * A run after a change to its title, project or analysis.
 */
export interface RunChanged {
  /**
   * The analysis it is in now, if any.
   */
  analysis?: AnalysisNumber | null;
  number?: RunNumber | null;
  /**
   * The project it is filed in now, if any.
   */
  project?: ProjectKey | null;
  run_id: RunId;
  title?: string | null;
}
/**
 * What a list of runs can be narrowed to.
 */
export interface RunChoices {
  /**
   * The pipelines that were run, by name.
   */
  pipelines: RunPipeline[];
  started_by: RunStarter[];
}
export interface RunPipeline {
  name: string;
  /**
   * The versions that were run, the one run last first; `draft` for files
   * that were not a version in the catalogue.
   */
  versions: RunVersion[];
}
/**
 * A version that was run.
 */
export interface RunVersion {
  /**
   * When the last of them started, in milliseconds since the Unix epoch.
   */
  last_ms: number;
  /**
   * How many runs it has had.
   */
  runs: number;
  version: string;
}
export interface RunStarter {
  /**
   * Who proposed, started or approved something.
   */
  actor:
    | {
        type: "operator";
      }
    | {
        for_account?: AccountNumber | null;
        name: string;
        type: "agent";
      }
    | {
        app: string;
        type: "prompt";
      }
    | {
        type: "web_page";
      }
    | {
        account: AccountNumber;
        type: "account";
      };
  /**
   * What to ask the list of runs for, such as `account:2`.
   */
  key: string;
}
/**
 * A run that is being cleaned up. Its page and `GET /api/v1/runs/{run}` say
 * when every file is gone.
 */
export interface RunCleaning {
  bytes: number;
  /**
   * How many files it deletes, and how big they are together.
   */
  files: number;
  number?: RunNumber | null;
  run_id: RunId;
}
/**
 * The answer of `GET /api/v1/runs/{run}/compare/{other}`.
 */
export interface RunComparison {
  a: RunId;
  b: RunId;
  /**
   * The runs that ended, or stand, before every step had its turn, and
   * whose history does not say which steps are missing from this report.
   */
  may_have_more?: RunId[];
  /**
   * The numbers of the two runs, and of those that they reused results
   * from, of the runs that the caller sees.
   */
  numbers: {
    [k: string]: RunNumber;
  };
  /**
   * The pipeline's settings that are not the same in both (ARCHITECTURE.md
   * §4.6).
   */
  settings?: {
    [k: string]: SettingComparison;
  };
  steps: {
    [k: string]: StepComparison;
  };
}
/**
 * A setting as each run had it; absent in one whose pipeline lacks it.
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
 */
export interface SettingComparison {
  a?: ParamValue | null;
  b?: ParamValue | null;
}
/**
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}(\[[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63}(,[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63})*\])?$".
 */
export interface StepComparison {
  /**
   * The run each side's result was reused from, if it was.
   */
  a_from?: RunId | null;
  /**
   * How it ended in each run; absent in one that does not have it.
   */
  a_state?: StepState | null;
  b_from?: RunId | null;
  b_state?: StepState | null;
  /**
   * What differs between the two tasks; for one that did not finish in
   * both, between its definitions in the two pipelines, where both runs
   * have one.
   */
  changes: Change[];
  /**
   * The steps that made what differs in each changed input, by input. One
   * that no step made, or that is a file in a step's folder, is not here.
   */
  made_by?: {
    /**
     * This interface was referenced by `undefined`'s JSON-Schema definition
     * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
     */
    [k: string]: string[];
  };
  outputs: {
    [k: string]: OutputComparison;
  };
  /**
   * Differences outside the fingerprint, when there are any.
   */
  outside?: Outside | null;
  status: StepStatus;
}
/**
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[A-Za-z_][A-Za-z0-9_]{0,63}$".
 */
export interface OutputComparison {
  a?: Digest | null;
  b?: Digest | null;
  same: boolean;
  /**
   * Signs that the output can never reproduce, such as its run's date.
   */
  warnings: string[];
}
/**
 * Settings that are not part of the fingerprint, as each run had them.
 */
export interface Outside {
  /**
   * @minItems 2
   * @maxItems 2
   */
  cpus?: [unknown, unknown] | null;
  /**
   * @minItems 2
   * @maxItems 2
   */
  memory_mb?: [unknown, unknown] | null;
}
/**
 * How many runs there are, by each thing that a list of them can be narrowed
 * by. Each is counted as if nothing were asked of that thing itself, so that
 * it says how many runs another choice would give.
 */
export interface RunCounts {
  cancelled: number;
  failed: number;
  /**
   * Those that wait to be taken over.
   */
  interrupted?: number;
  lost: number;
  /**
   * By the pipeline's name, whatever version is asked for.
   */
  pipelines: {
    [k: string]: number;
  };
  /**
   * By project key, with `-` for runs in no project.
   */
  projects: {
    [k: string]: number;
  };
  running: number;
  /**
   * By sign-off: `accepted`, `rejected`, `superseded`, or `none`.
   */
  sign_offs: {
    [k: string]: number;
  };
  /**
   * By who started them, by the keys of [`crate::run_filter::RunStarter`].
   */
  started_by: {
    [k: string]: number;
  };
  succeeded: number;
  /**
   * Those at any state.
   */
  total: number;
  /**
   * By version, when a pipeline is asked for.
   */
  versions: {
    [k: string]: number;
  };
}
/**
 * The project to file a run in, or none when `project` is absent
 * (ARCHITECTURE.md §18). The run keeps its number.
 */
export interface RunFiling {
  by?: Actor | null;
  project?: ProjectKey | null;
}
/**
 * What people and agents did to a run, newest first
 * (`GET /api/v1/runs/{run}/history`).
 */
export interface RunHistory {
  deeds: Deed[];
  /**
   * The numbers of the other runs it names, of those the caller sees.
   */
  numbers?: {
    [k: string]: RunNumber;
  };
}
/**
 * Where runs are filed: how many are in each analysis, in each project
 * outside its analyses, and in neither, and which were accepted.
 */
export interface RunPlaces {
  /**
   * Only places with a run in them, the one a run started in last first.
   */
  places: RunPlace[];
}
export interface RunPlace {
  /**
   * Those accepted now, newest first.
   */
  accepted?: NamedRun[];
  analysis?: AnalysisNumber | null;
  /**
   * When the last of them started, in milliseconds since the Unix epoch.
   */
  last_ms: number;
  project?: ProjectKey | null;
  /**
   * How many of them are running now.
   */
  running: number;
  runs: number;
}
/**
 * A run, by its number where it has one.
 */
export interface NamedRun {
  number?: RunNumber | null;
  run_id: RunId;
}
/**
 * A run that was asked to stop. It ends within moments, or within about
 * 20 seconds on worker machines, and its page and
 * `GET /api/v1/runs/{run}` say when it has.
 */
export interface RunStopping {
  /**
   * Absent for a run that had not started, which now never does.
   */
  number?: RunNumber | null;
  run_id: RunId;
}
/**
 * A run's new title; none, or an empty one, clears it.
 */
export interface RunTitle {
  by?: Actor | null;
  title?: string | null;
}
/**
 * A run's verdict within its analysis (ARCHITECTURE.md §18).
 */
export interface SignOff {
  by?: Actor | null;
  verdict: Verdict;
}
/**
 * The answer to signing out: where to sign in again.
 */
export interface SignedOut {
  sign_in: string;
}
/**
 * Asking for a run to stop (ARCHITECTURE.md §15.2).
 */
export interface StopRun {
  by?: Actor | null;
}
/**
 * One upgrade of the install, as the API lists it.
 */
export interface Upgrade {
  by: Actor;
  from?: string | null;
  to: string;
  /**
   * When, in milliseconds since the Unix epoch.
   */
  ts_ms: number;
}
/**
 * Which of the images that a pipeline version builds are there
 * (`GET /api/v1/pipelines/{name}/{version}/builds`).
 */
export interface VersionImages {
  built: ImageWait[];
  /**
   * Not built, or being built.
   */
  missing: ImageWait[];
}
/**
 * A `waiting` message of a run's stream.
 */
export interface StreamWaiting {
  steps: string[];
}

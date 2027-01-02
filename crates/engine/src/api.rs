//! The API's endpoints, listed once (ARCHITECTURE.md §15). `elrio serve`
//! builds its routes from this list, and the OpenAPI 3.1 document in
//! `schema/openapi.json` is built from it and the `schemars` schemas in
//! `schema/api.schema.json`, so no endpoint can be served undescribed.

use serde_json::{Map, Value, json};

/// Where a parameter goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum In {
    Path,
    Query,
    Header,
}

/// One parameter of an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Param {
    pub name: &'static str,
    pub place: In,
    /// `string`, `integer` or `boolean`.
    pub kind: &'static str,
    pub about: &'static str,
}

/// What an endpoint answers with when it succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// JSON of the named schema.
    Json(&'static str),
    /// JSON of the first schema, or `422` with the second when the request
    /// has problems to fix.
    JsonOrProblems(&'static str, &'static str),
    /// A JSON array of the named schema.
    JsonArray(&'static str),
    /// One JSON value of the named schema per line.
    JsonLines(&'static str),
    /// Server-Sent Events whose messages carry the named schemas.
    Events(&'static [&'static str]),
    /// The stored bytes.
    Bytes,
    /// The stored bytes with the file's own type, or `415`.
    Shown,
    /// Bytes, or a redirect to a signed link.
    Download,
    /// The OpenAPI document itself.
    OpenApi,
    /// `201 Created` with JSON of the named schema.
    Started(&'static str),
    /// `201 Created` with JSON of the first schema, or `202 Accepted` with
    /// the second while a request waits for a person.
    StartedOrWaiting(&'static str, &'static str),
}

/// An endpoint's HTTP method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    /// Only the endpoints that start runs, answer requests or add
    /// pipelines, each only when `elrio serve` allows it.
    Post,
}

/// One endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    /// A short name, also the handler's in `elrio serve`.
    pub id: &'static str,
    pub method: Method,
    /// The JSON schema of the request's body, for a `POST`.
    pub body: Option<&'static str>,
    /// The path, with `{name}` for each path parameter.
    pub path: &'static str,
    pub summary: &'static str,
    pub params: &'static [Param],
    pub answer: Answer,
}

const PROJECT_KEY: Param = Param {
    name: "key",
    place: In::Path,
    kind: "string",
    about: "A project's key, such as ATLAS",
};

const ACCOUNT: Param = Param {
    name: "account",
    place: In::Path,
    kind: "integer",
    about: "A person's account number, such as 7",
};

const RUN: Param = Param {
    name: "run",
    place: In::Path,
    kind: "string",
    about: "A run: its number, such as RNASEQ-14, or its run id",
};
const ANALYSIS: Param = Param {
    name: "analysis",
    place: In::Path,
    kind: "integer",
    about: "An analysis, by its number, such as 12",
};
const STEP: Param = Param {
    name: "step",
    place: In::Path,
    kind: "string",
    about: "The step's name, such as `count`",
};
const SAMPLE: Param = Param {
    name: "sample",
    place: In::Path,
    kind: "string",
    about: "The sample, for a step run once per sample",
};
const BUILD: Param = Param {
    name: "build",
    place: In::Path,
    kind: "string",
    about: "A build's id, such as 01KCZ3M9Q8T0V7Y4W2N6R5P1HX",
};
const DIGEST: Param = Param {
    name: "digest",
    place: In::Path,
    kind: "string",
    about: "A file's fingerprint",
};
const ATTEMPT: Param = Param {
    name: "attempt",
    place: In::Query,
    kind: "string",
    about: "An attempt id; the step's latest when absent",
};
/// Which runs to list, count, or read the choices of.
const FILTER: &[Param] = &[
    Param {
        name: "project",
        place: In::Query,
        kind: "string",
        about: "Only runs now in this project, by its key, such as ATLAS, or `-` for runs in no project; given several times, in any of them",
    },
    Param {
        name: "analysis",
        place: In::Query,
        kind: "integer",
        about: "Only runs now in this analysis, by its number, such as 12",
    },
    Param {
        name: "pipeline",
        place: In::Query,
        kind: "string",
        about: "Only runs of this pipeline, by its name, such as rnaseq; given several times, of any of them",
    },
    Param {
        name: "version",
        place: In::Query,
        kind: "string",
        about: "Only runs of this version of the pipeline, or `draft` for files that were not a version; given several times, of any of them",
    },
    Param {
        name: "sign_off",
        place: In::Query,
        kind: "string",
        about: "Only runs signed off so: accepted, rejected, superseded, or none; given several times, any of them",
    },
    Param {
        name: "started_by",
        place: In::Query,
        kind: "string",
        about: "Only runs that this one started, by a key from /api/v1/runs/choices, such as account:2; given several times, any of them",
    },
    Param {
        name: "started_from",
        place: In::Query,
        kind: "integer",
        about: "Only runs that started at this time or later, in milliseconds since the Unix epoch",
    },
    Param {
        name: "started_until",
        place: In::Query,
        kind: "integer",
        about: "Only runs that started before this time, in milliseconds since the Unix epoch",
    },
    Param {
        name: "search",
        place: In::Query,
        kind: "string",
        about: "Only runs with this in their name, title or run id, in any case",
    },
    Param {
        name: "state",
        place: In::Query,
        kind: "string",
        about: "Only runs that stand here now: running, succeeded, failed, cancelled, interrupted (its orchestrator went silent, and it waits for another to take it over) or lost; given several times, at any of them",
    },
    Param {
        name: "run",
        place: In::Query,
        kind: "string",
        about: "Only this run, by its run id, if it also fits the other filters; given several times, any of them",
    },
];
const LOG: &[Param] = &[
    ATTEMPT,
    Param {
        name: "stream",
        place: In::Query,
        kind: "string",
        about: "`stdout` or `stderr`; both when absent",
    },
    Param {
        name: "follow",
        place: In::Query,
        kind: "boolean",
        about: "Keep the answer open while the step writes",
    },
];

/// Every endpoint of `/api/v1/`.
pub const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        id: "runs",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs",
        summary: "Runs, a page at a time, newest first unless asked otherwise",
        params: &[
            Param {
                name: "before",
                place: In::Query,
                kind: "string",
                about: "Only runs that come after this one in the list (its number or run id)",
            },
            FILTER[0],
            FILTER[1],
            FILTER[2],
            FILTER[3],
            FILTER[4],
            FILTER[5],
            FILTER[6],
            FILTER[7],
            FILTER[8],
            FILTER[9],
            FILTER[10],
            Param {
                name: "order",
                place: In::Query,
                kind: "string",
                about: "What the runs are ordered by: name, title, pipeline, project, analysis, state, started_by, started, ended or took, with a `-` before it for the largest or newest first (`-started` when absent)",
            },
            Param {
                name: "skip",
                place: In::Query,
                kind: "integer",
                about: "Leave out this many of the first runs, for a page further on",
            },
            Param {
                name: "limit",
                place: In::Query,
                kind: "integer",
                about: "At most this many runs (default 50, at most 200)",
            },
        ],
        answer: Answer::JsonArray("RunSummary"),
    },
    Endpoint {
        id: "run_counts",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/counts",
        summary: "How many runs there are, and how many each choice of a filter would give",
        params: FILTER,
        answer: Answer::Json("RunCounts"),
    },
    Endpoint {
        id: "run_choices",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/choices",
        summary: "The pipelines, versions and people that the list of runs can be narrowed to",
        params: &[FILTER[0], FILTER[1]],
        answer: Answer::Json("RunChoices"),
    },
    Endpoint {
        id: "run_places",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/places",
        summary: "How many runs each project and analysis holds, how many of them are running, when the last started, and which are accepted, of the runs the caller sees",
        params: &[FILTER[0], FILTER[1]],
        answer: Answer::Json("RunPlaces"),
    },
    Endpoint {
        id: "run",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}",
        summary: "A run: its status, inputs and every step",
        params: &[RUN],
        answer: Answer::Json("RunView"),
    },
    Endpoint {
        id: "run_history",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}/history",
        summary: "What people and agents did to a run, newest first: who started, titled, moved, stopped it and signed it off, with the sign-offs that later ones replaced",
        params: &[RUN],
        answer: Answer::Json("RunHistory"),
    },
    Endpoint {
        id: "run_graph",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}/graph",
        summary: "The graph of the steps of the pipeline that a run ran; without nodes when elrio has no copy of that pipeline",
        params: &[RUN],
        answer: Answer::Json("PipelineGraph"),
    },
    Endpoint {
        id: "run_comparison",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}/compare/{other}",
        summary: "Two runs, step by step: which steps gave the same files, and why the others didn't. `a` is the first run, `b` the other",
        params: &[
            RUN,
            Param {
                name: "other",
                about: "The run to compare it with: its number or its run ID",
                ..RUN
            },
        ],
        answer: Answer::Json("RunComparison"),
    },
    Endpoint {
        id: "events",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}/events",
        summary: "A run's history entries and readings, as they are recorded, and which steps wait for a worker machine, until it ends",
        params: &[
            RUN,
            Param {
                name: "Last-Event-ID",
                place: In::Header,
                kind: "string",
                about: "Resume after this history entry",
            },
        ],
        answer: Answer::Events(&["LoggedEvent", "StreamReading", "StreamWaiting"]),
    },
    Endpoint {
        id: "log",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}/steps/{step}/log",
        summary: "A step's log, as `elrio logs --json`",
        params: &[RUN, STEP, LOG[0], LOG[1], LOG[2]],
        answer: Answer::JsonLines("LogLine"),
    },
    Endpoint {
        id: "sample_log",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}/steps/{step}/{sample}/log",
        summary: "A sample's step's log, as `elrio logs --json`",
        params: &[RUN, STEP, SAMPLE, LOG[0], LOG[1], LOG[2]],
        answer: Answer::JsonLines("LogLine"),
    },
    Endpoint {
        id: "readings",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}/steps/{step}/readings",
        summary: "Every reading of a step's attempt",
        params: &[RUN, STEP, ATTEMPT],
        answer: Answer::Json("Readings"),
    },
    Endpoint {
        id: "sample_readings",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}/steps/{step}/{sample}/readings",
        summary: "Every reading of a sample's step's attempt",
        params: &[RUN, STEP, SAMPLE, ATTEMPT],
        answer: Answer::Json("Readings"),
    },
    Endpoint {
        id: "file",
        method: Method::Get,
        body: None,
        path: "/api/v1/files/{digest}",
        summary: "A stored file's bytes, or a folder output's entries",
        params: &[DIGEST],
        answer: Answer::Bytes,
    },
    Endpoint {
        id: "view_file",
        method: Method::Get,
        body: None,
        path: "/api/v1/files/{digest}/view",
        summary: "A picture or an HTML report as itself, sealed off: for a frame or an image in a page, with no login and no access to elrio (ARCHITECTURE.md §15.3). `400` when a browser opens it as a whole page, and `415` for any other file",
        params: &[DIGEST],
        answer: Answer::Shown,
    },
    Endpoint {
        id: "download",
        method: Method::Get,
        body: None,
        path: "/api/v1/files/{digest}/download",
        summary: "A stored file to save: a redirect to a 15-minute signed S3 link, or the file",
        params: &[
            DIGEST,
            Param {
                name: "name",
                place: In::Query,
                kind: "string",
                about: "What to save it as; its fingerprint by default",
            },
        ],
        answer: Answer::Download,
    },
    Endpoint {
        id: "provenance",
        method: Method::Get,
        body: None,
        path: "/api/v1/files/{digest}/provenance",
        summary: "Which step made a file, from which inputs, as `elrio provenance --json`",
        params: &[
            DIGEST,
            Param {
                name: "recursive",
                place: In::Query,
                kind: "boolean",
                about: "Follow inputs back to their own producers",
            },
        ],
        answer: Answer::Json("Provenance"),
    },
    Endpoint {
        id: "projects",
        method: Method::Get,
        body: None,
        path: "/api/v1/projects",
        summary: "Every project, by key, with how many runs it holds, as `elrio projects --json`",
        params: &[],
        answer: Answer::JsonArray("ProjectView"),
    },
    Endpoint {
        id: "new_project",
        method: Method::Post,
        body: Some("NewProject"),
        path: "/api/v1/projects",
        summary: "With --allow-launch: adds a project, `201 ProjectView`; an agent's goes through the rules (add-project)",
        params: &[],
        answer: Answer::Json("ProjectView"),
    },
    Endpoint {
        id: "title_run",
        method: Method::Post,
        body: Some("RunTitle"),
        path: "/api/v1/runs/{run}/title",
        summary: "With --allow-launch: sets or clears a run's title; an agent's goes through the rules (title-run)",
        params: &[RUN],
        answer: Answer::Json("RunChanged"),
    },
    Endpoint {
        id: "stop_run",
        method: Method::Post,
        body: Some("StopRun"),
        path: "/api/v1/runs/{run}/stop",
        summary: "With --allow-launch: stops a run that is going or has yet to start. It ends as cancelled within moments, or within about 20 seconds on worker machines, keeps what it finished, and can be resumed. An agent's waits for a person (stop-run), `202 LaunchWaiting`",
        params: &[RUN],
        answer: Answer::Json("RunStopping"),
    },
    Endpoint {
        id: "cleanup_preview",
        method: Method::Get,
        body: None,
        path: "/api/v1/runs/{run}/clean-up",
        summary: "What cleaning up a run would delete, by step and output; 400 with the reason for a run that can't be cleaned up, such as one that failed (§16.9)",
        params: &[RUN],
        answer: Answer::Json("CleanupPreview"),
    },
    Endpoint {
        id: "clean_up_run",
        method: Method::Post,
        body: Some("CleanUpRun"),
        path: "/api/v1/runs/{run}/clean-up",
        summary: "With --allow-launch: deletes the files that a run's steps made for each other, and keeps its results, history and logs. The files go after the answer, and the run's `cleanup.done` says when all have. An agent's waits for a person (clean-up-run), `202 LaunchWaiting`",
        params: &[RUN],
        answer: Answer::Json("RunCleaning"),
    },
    Endpoint {
        id: "sign_off",
        method: Method::Post,
        body: Some("SignOff"),
        path: "/api/v1/runs/{run}/sign-off",
        summary: "With --allow-launch (sign-off): accepts, rejects or supersedes a run within its analysis, or clears its verdict. Agents never sign off",
        params: &[RUN],
        answer: Answer::Json("RunChanged"),
    },
    Endpoint {
        id: "file_run",
        method: Method::Post,
        body: Some("RunFiling"),
        path: "/api/v1/runs/{run}/project",
        summary: "With --allow-launch: files a run in a project, moves it to another, or takes it out; its number stays. An agent's waits for a person (file-run), `202 LaunchWaiting`",
        params: &[RUN],
        answer: Answer::Json("RunChanged"),
    },
    Endpoint {
        id: "run_analysis",
        method: Method::Post,
        body: Some("RunAnalysis"),
        path: "/api/v1/runs/{run}/analysis",
        summary: "With --allow-launch: puts a run in an analysis, and so in its project, moves it to another, or takes it out; its number stays. An agent's goes through the rules (file-run-in-analysis, and file-run when its project changes), `202 LaunchWaiting` when it waits for a person",
        params: &[RUN],
        answer: Answer::Json("RunChanged"),
    },
    Endpoint {
        id: "analyses",
        method: Method::Get,
        body: None,
        path: "/api/v1/analyses",
        summary: "Every analysis, by number, with its project and how many runs it holds, as `elrio analyses --json`",
        params: &[],
        answer: Answer::JsonArray("AnalysisSummary"),
    },
    Endpoint {
        id: "analysis",
        method: Method::Get,
        body: None,
        path: "/api/v1/analyses/{analysis}",
        summary: "One analysis, with its runs, newest first",
        params: &[ANALYSIS],
        answer: Answer::Json("AnalysisView"),
    },
    Endpoint {
        id: "new_analysis",
        method: Method::Post,
        body: Some("NewAnalysis"),
        path: "/api/v1/analyses",
        summary: "With --allow-launch: adds an analysis, `201 AnalysisView`; an agent's goes through the rules (add-analysis)",
        params: &[],
        answer: Answer::Json("AnalysisView"),
    },
    Endpoint {
        id: "rename_analysis",
        method: Method::Post,
        body: Some("AnalysisName"),
        path: "/api/v1/analyses/{analysis}/name",
        summary: "With --allow-launch: renames an analysis; an agent's goes through the rules (rename-analysis)",
        params: &[ANALYSIS],
        answer: Answer::Json("AnalysisView"),
    },
    Endpoint {
        id: "file_analysis",
        method: Method::Post,
        body: Some("AnalysisFiling"),
        path: "/api/v1/analyses/{analysis}/project",
        summary: "With --allow-launch: files an analysis, and so its runs, in a project, moves it, or takes it out. An agent's waits for a person (file-analysis), `202 LaunchWaiting`",
        params: &[ANALYSIS],
        answer: Answer::Json("AnalysisView"),
    },
    Endpoint {
        id: "pipelines",
        method: Method::Get,
        body: None,
        path: "/api/v1/pipelines",
        summary: "The pipeline catalogue: each pipeline's versions and the options each takes, as `elrio pipelines --json`",
        params: &[],
        answer: Answer::JsonArray("PipelineListing"),
    },
    Endpoint {
        id: "pipeline",
        method: Method::Get,
        body: None,
        path: "/api/v1/pipelines/{name}/{version}",
        summary: "One version of a pipeline, as the catalogue lists it, with its graph of steps: what each step reads, and whether once, per sample or from every sample",
        params: &[
            Param {
                name: "name",
                place: In::Path,
                kind: "string",
                about: "The pipeline's name, such as `rnaseq`",
            },
            Param {
                name: "version",
                place: In::Path,
                kind: "string",
                about: "A version, such as `1.0`, or `default`",
            },
        ],
        answer: Answer::Json("PipelineVersionView"),
    },
    Endpoint {
        id: "add_pipeline",
        method: Method::Post,
        body: Some("AddPipeline"),
        path: "/api/v1/pipelines",
        summary: "Fetches a pipeline version from git and adds it to the catalogue. Needs `elrio serve --allow-catalogue`",
        params: &[],
        answer: Answer::Started("PipelineAdded"),
    },
    Endpoint {
        id: "folders",
        method: Method::Get,
        body: None,
        path: "/api/v1/folders",
        summary: "A folder's files, with their names and sizes, and its sub-folders: at most 1,000 of each. In S3 or, where `local_files` in the permissions is true, on the machine `elrio serve` runs on",
        params: &[Param {
            name: "location",
            place: In::Query,
            kind: "string",
            about: "An `s3://` folder, or where `local_files` is true a path that starts with `/` or `~/`",
        }],
        answer: Answer::Json("Folder"),
    },
    Endpoint {
        id: "table_from_folder",
        method: Method::Get,
        body: None,
        path: "/api/v1/tables/from-folder",
        summary: "A table's columns, with rows built from a folder's files, for a table whose pipeline allows it (`from_folder`), and the files that made no row",
        params: &[
            Param {
                name: "pipeline",
                place: In::Query,
                kind: "string",
                about: "A pipeline's name, or name@version",
            },
            Param {
                name: "option",
                place: In::Query,
                kind: "string",
                about: "The table's option, such as `samplesheet`; needed only when the pipeline has several",
            },
            Param {
                name: "location",
                place: In::Query,
                kind: "string",
                about: "An `s3://` folder of FASTQ files",
            },
        ],
        answer: Answer::Json("BuiltTable"),
    },
    Endpoint {
        id: "launch_preview",
        method: Method::Post,
        body: Some("LaunchRequest"),
        path: "/api/v1/launches/preview",
        summary: "What a launch of a supported pipeline would do, after checking its inputs by name and size; starts nothing. Works without `elrio serve --allow-launch`, which `can_start` reports. `422` lists every problem with the inputs",
        params: &[],
        answer: Answer::JsonOrProblems("LaunchPreview", "LaunchProblems"),
    },
    Endpoint {
        id: "launch",
        method: Method::Post,
        body: Some("LaunchStart"),
        path: "/api/v1/runs",
        summary: "Starts a previewed launch, unless its files changed since; one an agent asks for waits for a person. Needs `elrio serve --allow-launch`",
        params: &[],
        answer: Answer::StartedOrWaiting("LaunchStarted", "LaunchWaiting"),
    },
    Endpoint {
        id: "permissions",
        method: Method::Get,
        body: None,
        path: "/api/v1/permissions",
        summary: "What agents may do: every action with its rule",
        params: &[],
        answer: Answer::Json("Permissions"),
    },
    Endpoint {
        id: "upgrades",
        method: Method::Get,
        body: None,
        path: "/api/v1/install/upgrades",
        summary: "Every upgrade of this install to another elrio version, newest first, with who upgraded",
        params: &[],
        answer: Answer::JsonArray("Upgrade"),
    },
    Endpoint {
        id: "record_upgrade",
        method: Method::Post,
        body: Some("NewUpgrade"),
        path: "/api/v1/install/upgrades",
        summary: "For an admin, a person: records that `elrio cloud upgrade` moved the install to the version this server runs (409 for any other version)",
        params: &[],
        answer: Answer::Started("Upgrade"),
    },
    Endpoint {
        id: "record_install_change",
        method: Method::Post,
        body: Some("NewInstallChange"),
        path: "/api/v1/install/changes",
        summary: "For an admin, a person: records that `elrio cloud down` took the install's machines down, or `elrio cloud up` brought them back, on the version this server runs (409 for any other version)",
        params: &[],
        answer: Answer::Started("InstallChange"),
    },
    Endpoint {
        id: "accounts",
        method: Method::Get,
        body: None,
        path: "/api/v1/accounts",
        summary: "Every account that may log in to a server with logins, and that could once, with its role (§19)",
        params: &[],
        answer: Answer::JsonArray("Account"),
    },
    Endpoint {
        id: "add_account",
        method: Method::Post,
        body: Some("NewAccount"),
        path: "/api/v1/accounts",
        summary: "With --allow-launch, for an admin (manage-accounts): adds an account that may log in; with --cognito-user-pool, also makes its Cognito user, which emails an invite",
        params: &[],
        answer: Answer::Started("Account"),
    },
    Endpoint {
        id: "account_role",
        method: Method::Post,
        body: Some("AccountRole"),
        path: "/api/v1/accounts/{account}/role",
        summary: "With --allow-launch, for an admin (manage-accounts): gives an account another role; the last admin stays one",
        params: &[ACCOUNT],
        answer: Answer::Json("Account"),
    },
    Endpoint {
        id: "remove_account",
        method: Method::Post,
        body: None,
        path: "/api/v1/accounts/{account}/remove",
        summary: "With --allow-launch, for an admin (manage-accounts): removes an account, ending its logins; with --cognito-user-pool, also switches off its Cognito user",
        params: &[ACCOUNT],
        answer: Answer::Json("Account"),
    },
    Endpoint {
        id: "send_invite",
        method: Method::Post,
        body: None,
        path: "/api/v1/accounts/{account}/invite",
        summary: "With --cognito-user-pool, for an admin (manage-accounts): emails an account's invite again, with a new first password; refused once they have chosen their own",
        params: &[ACCOUNT],
        answer: Answer::Json("Account"),
    },
    Endpoint {
        id: "directory",
        method: Method::Get,
        body: None,
        path: "/api/v1/directory",
        summary: "Whom the directory switch lets in: anyone the sign-in service vouches for at this domain, or only people an admin added (§19)",
        params: &[],
        answer: Answer::Json("Directory"),
    },
    Endpoint {
        id: "open_directory",
        method: Method::Post,
        body: Some("OpenDirectory"),
        path: "/api/v1/directory",
        summary: "With --allow-launch, for an admin (manage-accounts): lets in anyone the sign-in service vouches for at the company's domain, as a member",
        params: &[],
        answer: Answer::Json("Directory"),
    },
    Endpoint {
        id: "close_directory",
        method: Method::Post,
        body: None,
        path: "/api/v1/directory/close",
        summary: "With --allow-launch, for an admin (manage-accounts): lets nobody new in through the directory; those who joined stay",
        params: &[],
        answer: Answer::Json("Directory"),
    },
    Endpoint {
        id: "project_members",
        method: Method::Get,
        body: None,
        path: "/api/v1/projects/{key}/members",
        summary: "A project's members, who see its runs on a server with logins; 404 for a project the caller does not see (§18)",
        params: &[PROJECT_KEY],
        answer: Answer::JsonArray("Account"),
    },
    Endpoint {
        id: "add_project_member",
        method: Method::Post,
        body: Some("ProjectMember"),
        path: "/api/v1/projects/{key}/members",
        summary: "With --allow-launch, for an admin (manage-project): lets an account, by number or email, see the project's runs",
        params: &[PROJECT_KEY],
        answer: Answer::Json("Account"),
    },
    Endpoint {
        id: "remove_project_member",
        method: Method::Post,
        body: None,
        path: "/api/v1/projects/{key}/members/{account}/remove",
        summary: "With --allow-launch, for an admin (manage-project): stops an account seeing the project's runs",
        params: &[PROJECT_KEY, ACCOUNT],
        answer: Answer::Json("Account"),
    },
    Endpoint {
        id: "set_project_cleanup",
        method: Method::Post,
        body: Some("ProjectCleanup"),
        path: "/api/v1/projects/{key}/clean-up",
        summary: "With --allow-launch, for an admin (manage-project): cleans up the project's runs this many days after they succeed, or only by hand (§16.9)",
        params: &[PROJECT_KEY],
        answer: Answer::Json("ProjectView"),
    },
    Endpoint {
        id: "project_folders",
        method: Method::Get,
        body: None,
        path: "/api/v1/projects/{key}/folders",
        summary: "A project's S3 folders, which only its members and admins may browse or launch on, on a server with logins; 404 for a project the caller does not see (§18)",
        params: &[PROJECT_KEY],
        answer: Answer::JsonArray("ProjectFolder"),
    },
    Endpoint {
        id: "add_project_folder",
        method: Method::Post,
        body: Some("FolderOfProject"),
        path: "/api/v1/projects/{key}/folders",
        summary: "With --allow-launch, for an admin (manage-project): closes an S3 folder to everyone but the project's members and admins. Refused if it overlaps another project's",
        params: &[PROJECT_KEY],
        answer: Answer::Json("ProjectFolder"),
    },
    Endpoint {
        id: "remove_project_folder",
        method: Method::Post,
        body: Some("FolderOfProject"),
        path: "/api/v1/projects/{key}/folders/remove",
        summary: "With --allow-launch, for an admin (manage-project): opens a project's S3 folder again to anyone who may start runs",
        params: &[PROJECT_KEY],
        answer: Answer::Json("ProjectFolder"),
    },
    Endpoint {
        id: "buckets",
        method: Method::Get,
        body: None,
        path: "/api/v1/buckets",
        summary: "The places in the team's own buckets that runs in the caller's projects may use, on a server with logins; and for an admin (connect-data) the buckets' names (§18)",
        params: &[],
        answer: Answer::Json("Buckets"),
    },
    Endpoint {
        id: "connect_bucket",
        method: Method::Post,
        body: Some("BucketConnection"),
        path: "/api/v1/buckets/connect",
        summary: "With --allow-launch, for an admin (connect-data): lets runs in a project, or in any and in none, use a place in one of the team's own buckets",
        params: &[],
        answer: Answer::Json("BucketConnection"),
    },
    Endpoint {
        id: "disconnect_bucket",
        method: Method::Post,
        body: Some("BucketConnection"),
        path: "/api/v1/buckets/disconnect",
        summary: "With --allow-launch, for an admin (connect-data): takes that connection away. Runs that have started go on",
        params: &[],
        answer: Answer::Json("BucketConnection"),
    },
    Endpoint {
        id: "agent_keys",
        method: Method::Get,
        body: None,
        path: "/api/v1/keys",
        summary: "On a server with logins, the logged-in person's agents' keys, without the keys themselves; none without logins (§19)",
        params: &[],
        answer: Answer::JsonArray("AgentKey"),
    },
    Endpoint {
        id: "new_key",
        method: Method::Post,
        body: Some("NewKey"),
        path: "/api/v1/keys",
        summary: "With --allow-launch, on a server with logins: makes a key for an agent that acts for the logged-in person, shown once. An agent cannot make keys",
        params: &[],
        answer: Answer::Started("MadeKey"),
    },
    Endpoint {
        id: "hand_off_key",
        method: Method::Post,
        body: Some("KeyHandOff"),
        path: "/api/v1/keys/hand-off",
        summary: "With --allow-launch, on a server with logins: the logged-in person allows a key for an agent on the laptop that ran elrio login --agent, and gets a code for the browser to take to it. An agent cannot",
        params: &[],
        answer: Answer::Started("HandedOff"),
    },
    Endpoint {
        id: "collect_key",
        method: Method::Post,
        body: Some("CollectKey"),
        path: "/api/v1/keys/collect",
        summary: "With --allow-launch: elrio login collects the key the browser handed off, with the code and its verifier, once and within 5 minutes. Needs no login",
        params: &[],
        answer: Answer::Started("MadeKey"),
    },
    Endpoint {
        id: "cancel_key",
        method: Method::Post,
        body: None,
        path: "/api/v1/keys/{key}/cancel",
        summary: "With --allow-launch: cancels one of the logged-in person's agents' keys, which stops working at once",
        params: &[Param {
            name: "key",
            place: In::Path,
            kind: "string",
            about: "A key's id, from GET /api/v1/keys",
        }],
        answer: Answer::Json("AgentKey"),
    },
    Endpoint {
        id: "sign_out",
        method: Method::Post,
        body: None,
        path: "/api/v1/sign-out",
        summary: "Ends this browser's login, on a server with logins",
        params: &[],
        answer: Answer::Json("SignedOut"),
    },
    Endpoint {
        id: "version_images",
        method: Method::Get,
        body: None,
        path: "/api/v1/pipelines/{name}/{version}/builds",
        summary: "Which of the images that a pipeline version builds are there, and which are not",
        params: &[
            Param {
                name: "name",
                place: In::Path,
                kind: "string",
                about: "A pipeline's name, such as rnaseq",
            },
            Param {
                name: "version",
                place: In::Path,
                kind: "string",
                about: "One of its versions, such as 1.0",
            },
        ],
        answer: Answer::Json("VersionImages"),
    },
    Endpoint {
        id: "build_images",
        method: Method::Post,
        body: None,
        path: "/api/v1/pipelines/{name}/{version}/builds",
        summary: "Starts builds of a pipeline version's images that are not built yet, so that its launches need not wait. Needs `elrio serve --allow-launch`",
        params: &[
            Param {
                name: "name",
                place: In::Path,
                kind: "string",
                about: "A pipeline's name, such as rnaseq",
            },
            Param {
                name: "version",
                place: In::Path,
                kind: "string",
                about: "One of its versions, such as 1.0",
            },
        ],
        answer: Answer::Json("ImagesBuilding"),
    },
    Endpoint {
        id: "waiting_launch",
        method: Method::Get,
        body: None,
        path: "/api/v1/launches/{run_id}",
        summary: "A launch that did not start at once: waiting for its images or an upgrade, starting, started (its run exists) or failed, with why",
        params: &[Param {
            name: "run_id",
            place: In::Path,
            kind: "string",
            about: "The run id the launch answered with",
        }],
        answer: Answer::Json("LaunchView"),
    },
    Endpoint {
        id: "builds",
        method: Method::Get,
        body: None,
        path: "/api/v1/builds",
        summary: "Image builds, newest first: what each built, who asked, where it ran and how it went",
        params: &[],
        answer: Answer::JsonArray("BuildView"),
    },
    Endpoint {
        id: "build",
        method: Method::Get,
        body: None,
        path: "/api/v1/builds/{build}",
        summary: "One image build with its log: the whole log once it ended, or what it has written so far",
        params: &[BUILD],
        answer: Answer::Json("BuildDetail"),
    },
    Endpoint {
        id: "requests",
        method: Method::Get,
        body: None,
        path: "/api/v1/requests",
        summary: "Agents' requests, newest first, and how each was answered",
        params: &[],
        answer: Answer::JsonArray("RequestView"),
    },
    Endpoint {
        id: "answer",
        method: Method::Post,
        body: Some("RequestAnswer"),
        path: "/api/v1/requests/{request}/answer",
        summary: "Answers a waiting request; yes starts its run. Only a person answers. Needs `elrio serve --allow-launch`",
        params: &[Param {
            name: "request",
            place: In::Path,
            kind: "string",
            about: "A request id",
        }],
        answer: Answer::Json("RequestAnswered"),
    },
    Endpoint {
        id: "openapi",
        method: Method::Get,
        body: None,
        path: "/api/v1/openapi.json",
        summary: "This document",
        params: &[],
        answer: Answer::OpenApi,
    },
];

fn schema_ref(name: &str) -> Value {
    json!({ "$ref": format!("#/components/schemas/{name}") })
}

fn content(media: &str, schema: Value) -> Value {
    json!({ media: { "schema": schema } })
}

/// The OpenAPI 3.1 document for every endpoint.
pub fn openapi() -> Value {
    let api: Value = serde_json::from_str(&crate::view::api_schema().1).unwrap_or(Value::Null);
    // schemars refers to its definitions as `#/$defs/X`; OpenAPI keeps them
    // under `#/components/schemas/X`.
    let defs = api.get("$defs").cloned().unwrap_or_else(|| json!({}));
    let defs_text = serde_json::to_string(&defs)
        .unwrap_or_default()
        .replace("#/$defs/", "#/components/schemas/");
    let mut schemas: Map<String, Value> = serde_json::from_str(&defs_text).unwrap_or_default();
    // Types that appear only at the top of `ApiTypes`.
    if let Some(props) = api.get("properties").and_then(Value::as_object) {
        for (field, name) in [("entry", "LoggedEvent"), ("log_line", "LogLine")] {
            if !schemas.contains_key(name)
                && let Some(s) = props.get(field)
            {
                let text = serde_json::to_string(s)
                    .unwrap_or_default()
                    .replace("#/$defs/", "#/components/schemas/");
                schemas.insert(
                    name.into(),
                    serde_json::from_str(&text).unwrap_or(Value::Null),
                );
            }
        }
    }
    let error = json!({
        "description": "The error, in plain words",
        "content": content("application/json", schema_ref("ApiError")),
    });
    let mut paths = Map::new();
    for e in ENDPOINTS {
        let params: Vec<Value> = e
            .params
            .iter()
            .map(|p| {
                json!({
                    "name": p.name,
                    "in": match p.place { In::Path => "path", In::Query => "query", In::Header => "header" },
                    "required": p.place == In::Path,
                    "description": p.about,
                    "schema": { "type": p.kind },
                })
            })
            .collect();
        let ok = match e.answer {
            Answer::Json(t) => {
                json!({ "200": { "description": "OK", "content": content("application/json", schema_ref(t)) } })
            }
            Answer::JsonOrProblems(t, p) => json!({
                "200": { "description": "OK", "content": content("application/json", schema_ref(t)) },
                "422": { "description": "Problems to fix", "content": content("application/json", schema_ref(p)) },
            }),
            Answer::JsonArray(t) => {
                json!({ "200": { "description": "OK", "content": content("application/json", json!({ "type": "array", "items": schema_ref(t) })) } })
            }
            Answer::JsonLines(t) => {
                json!({ "200": { "description": "One JSON value per line", "content": content("application/x-ndjson", schema_ref(t)) } })
            }
            Answer::Events(ts) => {
                json!({ "200": { "description": format!("Server-Sent Events: `entry` messages carry {}, `reading` messages {}, `waiting` messages {}", ts[0], ts.get(1).copied().unwrap_or(""), ts.get(2).copied().unwrap_or("")), "content": content("text/event-stream", json!({ "type": "string" })) } })
            }
            Answer::Bytes => {
                json!({ "200": { "description": "The stored bytes, or a folder's entries", "content": {
                "application/octet-stream": { "schema": { "type": "string", "contentMediaType": "application/octet-stream" } },
                "application/json": { "schema": schema_ref("FolderListing") },
            } } })
            }
            Answer::Shown => {
                let as_is = json!({ "schema": { "type": "string" } });
                json!({
                    "200": { "description": "The file, with its own type, sealed off", "content": { "text/html": as_is, "image/*": as_is } },
                    "400": error,
                    "415": error,
                })
            }
            Answer::Download => json!({
                "200": { "description": "The stored bytes, from a local store", "content": { "application/octet-stream": { "schema": { "type": "string", "contentMediaType": "application/octet-stream" } } } },
                "307": { "description": "A redirect to a link signed for this file, valid for 15 minutes, from an S3 store" },
            }),
            Answer::OpenApi => {
                json!({ "200": { "description": "This document", "content": content("application/json", json!({ "type": "object" })) } })
            }
            Answer::Started(t) => {
                json!({ "201": { "description": "Started", "content": content("application/json", schema_ref(t)) } })
            }
            Answer::StartedOrWaiting(t, w) => json!({
                "201": { "description": "Started", "content": content("application/json", schema_ref(t)) },
                "202": { "description": "Waiting for a person", "content": content("application/json", schema_ref(w)) },
            }),
        };
        let mut responses = ok.as_object().cloned().unwrap_or_default();
        if !e.params.iter().all(|p| p.place != In::Path) {
            responses.insert("400".into(), error.clone());
            responses.insert("404".into(), error.clone());
        }
        let mut op = json!({
            "operationId": e.id,
            "summary": e.summary,
            "parameters": params,
            "responses": responses,
        });
        let method = match e.method {
            Method::Get => "get",
            Method::Post => {
                if let Some(r) = op["responses"].as_object_mut() {
                    for code in ["400", "403", "404", "409", "415"] {
                        r.insert(code.into(), error.clone());
                    }
                }
                "post"
            }
        };
        if let Some(body) = e.body {
            op["requestBody"] = json!({
                "required": true,
                "content": content("application/json", schema_ref(body)),
            });
        }
        let entry = paths.entry(e.path.to_owned()).or_insert_with(|| json!({}));
        entry[method] = op;
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "elrio",
            "version": "1",
            "description": "elrio's interface for programs (ARCHITECTURE.md §15). Every endpoint is a GET except those that start runs or answer agents' requests, which need `elrio serve --allow-launch`, and the one that adds pipelines, which needs `--allow-catalogue`; anything else is answered 405.",
        },
        "paths": paths,
        "components": { "schemas": schemas },
    })
}

/// `(file name, pretty JSON)` of the OpenAPI document, for `schema/`.
pub fn openapi_file() -> (&'static str, String) {
    let mut out = serde_json::to_string_pretty(&openapi()).unwrap_or_default();
    out.push('\n');
    ("openapi.json", out)
}

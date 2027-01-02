//! `elrio` command-line interface. See ARCHITECTURE.md.
//!
//! Exit codes: 0 success, 1 run failed, 2 usage or engine error, 130 cancelled.

/// `println!` that returns the write's error instead of panicking, so that
/// output cut short (`elrio status | head`) ends quietly in `main`.
macro_rules! outln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        writeln!(std::io::stdout(), $($arg)*)
    }};
}

mod cloud;
mod cognito;
mod commands;
mod db;
mod export;
mod launch;
mod live;
mod local;
mod login;
mod machine;
mod mcp;
mod pool;
mod serve;
mod serve_ui;
mod sign_in;
mod store;
mod this_machine;
mod through;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Debug, Clone, Parser)]
#[command(
    name = "elrio",
    version = core_types::VERSION,
    about = "Pipeline engine for biotech: every run runs as designed, and reuse is chosen"
)]
struct Cli {
    /// Store root (blobs and scratch): `.elrio` in your home folder,
    /// whichever folder you are in, unless you name another.
    #[arg(long, global = true, env = "ELRIO_STORE", default_value_os_t = default_store(), hide_default_value = true)]
    store: PathBuf,
    /// Print machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Where blobs live: local under --store (default) or
    /// `s3://bucket[/prefix]` (credentials and endpoint from `AWS_*` variables).
    #[arg(long, global = true, env = "ELRIO_CAS")]
    cas: Option<String>,
    /// Local cache limit in GB when blobs live in S3 (default: half the free
    /// disk space at startup). Least recently used blobs are evicted.
    #[arg(long, global = true, env = "ELRIO_CACHE_MAX_GB")]
    cache_max_gb: Option<f64>,
    /// Postgres database for the event log and work queue
    /// (default: a local one, which elrio starts in Docker when needed).
    #[arg(long, global = true, env = "ELRIO_DB", default_value = DEFAULT_DB, hide_default_value = true)]
    db: String,
    /// Queue name, to share one database between independent pools.
    #[arg(
        long,
        global = true,
        env = "ELRIO_QUEUE_NAME",
        default_value = "default"
    )]
    queue_name: String,
    /// Container runtime for container steps: auto (docker, then podman), docker, podman or none.
    #[arg(long, global = true, env = "ELRIO_RUNTIME", default_value = "auto")]
    runtime: String,
    /// Look at the runs of this `elrio serve`, such as
    /// https://elrio.example.com, instead of this computer's, signed in as
    /// `elrio login` left it. `ELRIO_API` sets it for every such command.
    #[arg(long, global = true, value_name = "ADDRESS")]
    api: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Subcommand)]
enum Command {
    /// Resolve a pipeline or spec into a pinned lockfile and print its plan
    /// hash. With --resume or --reuse-from, show which steps a run would
    /// reuse and why each other step would run, without running anything.
    /// It takes a pipeline's options as `elrio run` does: `elrio plan <name>
    /// --help` lists them.
    Plan {
        /// A pipeline in the catalogue, a git source, a pipeline folder or a
        /// spec file, as for `elrio run`.
        #[arg(value_name = "PIPELINE|FILE")]
        spec: PathBuf,
        /// Write the lockfile here.
        #[arg(short, long)]
        out: Option<PathBuf>,
        #[command(flatten)]
        reuse: ReuseArgs,
    },
    /// Run a supported pipeline by name, a spec (resolving it first) or a
    /// lockfile. A pipeline's samplesheet and inputs each have an option,
    /// such as --samplesheet and --genome: `elrio run <name> --help` lists
    /// them.
    Run {
        /// A pipeline in the catalogue (`rnaseq`, or `rnaseq@1.1` for a
        /// version; see `elrio pipelines`), a git source
        /// (`<repository>//<folder>@<revision>`), a pipeline folder, a spec
        /// file, or a lockfile with --lockfile.
        #[arg(value_name = "PIPELINE|FILE")]
        file: PathBuf,
        /// Treat FILE as a lockfile produced by `elrio plan`.
        #[arg(long)]
        lockfile: bool,
        /// Maximum tasks in flight (default 4 locally, 256 with --workers).
        #[arg(short = 'j', long)]
        jobs: Option<usize>,
        /// Send tasks to `elrio worker`s through the database's work queue
        /// instead of running them here.
        #[arg(long)]
        workers: bool,
        /// With --workers: a shell command run while tasks wait, to grow the
        /// worker pool. It gets ELRIO_OUTSTANDING (jobs queued or running, of
        /// every run) and ELRIO_OUTSTANDING_CPUS (CPUs they request), and
        /// runs again when this run's jobs grow and every minute while work
        /// waits, so it must be idempotent and never shrink the pool. Ignored without
        /// --workers.
        #[arg(long, env = "ELRIO_SCALE_CMD")]
        scale_cmd: Option<String>,
        #[command(flatten)]
        reuse: ReuseArgs,
        /// The project to file the run in, by its key (default: none).
        /// `elrio projects` lists them.
        #[arg(long, conflicts_with = "analysis")]
        project: Option<core_types::project::ProjectKey>,
        /// The analysis to put the run in, by its number, such as 12; the run
        /// is then in the analysis's project. `elrio analyses` lists them.
        #[arg(long)]
        analysis: Option<core_types::project::AnalysisNumber>,
        /// The project that the analysis was in when the run's files were
        /// checked for it, or `-` for none (used by `elrio serve`).
        #[arg(long, hide = true, requires = "analysis")]
        checked_for: Option<String>,
        /// A title saying what the run is for, such as "Batch 3, GENCODE 46".
        #[arg(long)]
        title: Option<String>,
        /// The run's id, chosen in advance (used by `elrio serve`).
        #[arg(long, hide = true)]
        run_id: Option<String>,
        /// Record that this agent started the run (used by `elrio serve`).
        #[arg(long, hide = true)]
        started_by_agent: Option<String>,
        /// Record that the run was started from the launch form, by a
        /// person elrio cannot name (used by `elrio serve`).
        #[arg(long, hide = true, conflicts_with = "started_by_agent")]
        started_from_web: bool,
        /// Record that this logged-in account started the run, by its
        /// number, or, with --started-by-agent, the account whose key the
        /// agent used (used by `elrio serve`).
        #[arg(long, hide = true, conflicts_with = "started_from_web")]
        started_by_account: Option<core_types::account::AccountNumber>,
        /// Who agreed to the agent's run: `operator`, `prompt:<app>` for a
        /// prompt in the agent's app, or `account:<n>` for a logged-in
        /// person (used by `elrio serve`).
        #[arg(long, hide = true, requires = "started_by_agent")]
        approved_by: Option<String>,
    },
    /// List the pipeline catalogue: each pipeline's code, its versions and
    /// the inputs each needs. Its subcommands add pipelines, and add, change
    /// and retire versions.
    Pipelines {
        #[command(subcommand)]
        action: Option<PipelinesAction>,
    },
    /// List image builds, newest first: what each built, who asked, and
    /// how it went. Its subcommands show one with its whole log, and build
    /// a pipeline's images ahead of its runs.
    Builds {
        #[command(subcommand)]
        action: Option<BuildsAction>,
    },
    /// Serve the work queue: claim tasks, run them, commit results.
    Worker {
        /// Worker id (default: <hostname>-<pid>-<ulid>).
        #[arg(long)]
        id: Option<String>,
        /// Seconds a claim survives without a heartbeat.
        #[arg(long, default_value_t = 60)]
        lease: u64,
        /// Lost workers before a task fails instead of being retried.
        #[arg(long, default_value_t = 3)]
        max_claims: u32,
        /// At most this many jobs at once (default: as many as fit).
        #[arg(short = 'j', long)]
        jobs: Option<usize>,
        /// CPUs to fill with jobs' requested CPUs (default: all of this
        /// machine's). A job asking for more than this runs alone.
        #[arg(long)]
        cpus: Option<u32>,
        /// Memory to fill with jobs' requested memory, in GB (default: not
        /// tracked).
        #[arg(long)]
        memory_gb: Option<f64>,
        /// Leave a step that asks for more CPUs or memory than that to a
        /// larger worker. Without this, such a step gets all of this one.
        #[arg(long)]
        only_what_fits: bool,
        /// With --only-what-fits: what the next smaller workers have, as
        /// CPUS:MB. A step that asks for more than that comes first here.
        #[arg(long, requires = "only_what_fits", value_parser = commands::smaller_size)]
        smaller_size: Option<(u32, u64)>,
        /// Exit after this many seconds with nothing to do.
        #[arg(long)]
        idle_exit: Option<u64>,
        /// How to choose among waiting tasks: `affinity` (prefer tasks whose
        /// inputs this machine holds) or `fifo`.
        #[arg(long, default_value = "affinity")]
        placement: String,
        /// Seconds a task waits for the worker holding most of its inputs
        /// before any worker may take it.
        #[arg(long, default_value_t = 5.0)]
        affinity_delay: f64,
        /// The cloud this machine runs in, so that a task killed because the
        /// cloud took the machine back says so: `aws`.
        #[arg(long)]
        cloud: Option<String>,
    },
    /// Show the state of each step in a run (default: the latest).
    Status {
        #[arg(long)]
        run: Option<String>,
    },
    /// Show a run live: each step's state and, while it runs, its memory,
    /// CPU and disk. Ends when the run ends (exit 0 if it succeeded, 1 if it
    /// failed or was cancelled, 2 if its orchestrator was lost).
    Watch {
        /// The run (default: the latest).
        run: Option<String>,
    },
    /// Print a step's log (its latest attempt in the latest run by default).
    Logs {
        /// The step, e.g. `star[WT_REP1]`.
        step: String,
        #[arg(long)]
        run: Option<String>,
        /// An earlier attempt of the step.
        #[arg(long)]
        attempt: Option<String>,
        /// Only the output stream.
        #[arg(long, conflicts_with = "stderr")]
        stdout: bool,
        /// Only the error stream.
        #[arg(long)]
        stderr: bool,
        /// Keep printing as the step writes, until its attempt ends.
        #[arg(short, long)]
        follow: bool,
    },
    /// Show which task produced a blob, with its inputs and params.
    Provenance {
        blob: String,
        /// Follow inputs back to their producers.
        #[arg(long)]
        recursive: bool,
    },
    /// Compare two runs step by step, and say why each step differs. Exit 0
    /// if every step in both runs is the same, 1 if any differs, 2 if a run
    /// cannot be found.
    Compare { a: String, b: String },
    /// List runs, newest first, with what each reused. Its subcommands title
    /// a run, file it in a project or an analysis, and sign it off within
    /// its analysis.
    Runs {
        #[command(subcommand)]
        action: Option<RunsAction>,
        /// How many runs to list.
        #[arg(long, default_value_t = 20)]
        limit: i64,
        /// Only the runs in this project, by its key.
        #[arg(long)]
        project: Option<core_types::project::ProjectKey>,
        /// Only the runs in this analysis, by its number.
        #[arg(long)]
        analysis: Option<core_types::project::AnalysisNumber>,
    },
    /// List analyses, each with its project and how many runs it holds. Its
    /// subcommands add, rename and file analyses.
    Analyses {
        #[command(subcommand)]
        action: Option<AnalysesAction>,
    },
    /// List the accounts that may log in to a server with logins, and add one,
    /// change its role or remove it.
    Accounts {
        #[command(subcommand)]
        action: Option<AccountsAction>,
    },
    /// List projects, each with its key and how many runs it holds. Its
    /// subcommands add and rename projects, and list, add and remove their
    /// members.
    Projects {
        #[command(subcommand)]
        action: Option<ProjectsAction>,
    },
    /// List what projects may use of the team's own S3 buckets, or connect a
    /// bucket to one, for a server with logins that was given them
    /// (`elrio serve --data-buckets`).
    Buckets {
        #[command(subcommand)]
        action: Option<BucketsAction>,
    },
    /// Save a run's end results as a folder: `<step>/<sample>/<file>`. The
    /// folder appears once every file in it is complete and checked, or not
    /// at all. Only for a run that succeeded.
    Export {
        /// The run, such as RNASEQ-14.
        run: String,
        /// The folder to make. Without it, one named after the run, here.
        folder: Option<PathBuf>,
        /// Also save the files that steps made for later steps, such as
        /// trimmed reads.
        #[arg(long)]
        all: bool,
    },
    /// Write a blob's bytes to stdout.
    Cat { blob: String },
    /// Show which install the store, and this machine's cache, belong to,
    /// without claiming them. Its subcommands list when they were claimed
    /// or taken over, copy a local one to S3, and take over a store whose
    /// database was lost.
    Store {
        #[command(subcommand)]
        action: Option<StoreAction>,
    },
    /// Manage a local Postgres (Docker) for the event log and queue.
    Db {
        #[command(subcommand)]
        action: DbAction,
    },
    /// Serve the user interface and its read-only API (ARCHITECTURE.md §15).
    /// Listens only on this machine unless told otherwise.
    Serve {
        /// The address to listen on (default: 127.0.0.1:8080, or the port
        /// in ELRIO_PORT).
        #[arg(long)]
        listen: Option<String>,
        /// Stop the web server that elrio started by itself for an agent.
        /// Runs it started carry on.
        #[arg(long)]
        stop: bool,
        /// Started by `elrio mcp`, not by a person.
        #[arg(long, hide = true)]
        background: bool,
        /// Serve the interface from this folder (a build of `ui/`) instead
        /// of the one built into elrio.
        #[arg(long)]
        ui: Option<PathBuf>,
        /// Let programs and agents start runs of supported pipelines, after
        /// a preview, add projects, and title and file runs. Only from this
        /// machine; off by default.
        #[arg(long)]
        allow_launch: bool,
        /// Run launched runs on workers (`elrio run --workers`).
        #[arg(long, requires = "allow_launch")]
        launch_workers: bool,
        /// Let `elrio pipelines add --api` ask this server to fetch new
        /// pipeline versions from git, with its own git sign-in, and add
        /// them to the catalogue. Only from this machine; off by default.
        #[arg(long)]
        allow_catalogue: bool,
        /// Require a login, through this sign-in service: `google`,
        /// `microsoft:<domain or tenant ID>` for the company's own Microsoft
        /// directory, or any OpenID Connect issuer URL, such as
        /// https://example.okta.com. Its client secret, if any, comes from
        /// ELRIO_SIGN_IN_SECRET.
        #[arg(long, requires_all = ["sign_in_client", "address"])]
        sign_in: Option<String>,
        /// The client identifier the sign-in service gave for elrio.
        #[arg(long, requires = "sign_in")]
        sign_in_client: Option<String>,
        /// The address people use to reach this server, such as
        /// https://elrio.example.com.
        #[arg(long, requires = "sign_in")]
        address: Option<String>,
        /// A load balancer in front of elrio lets in only people who signed in
        /// at the sign-in service. This is the command line's own client
        /// identifier there, without a secret: `elrio login` then signs in with
        /// it too, and the load balancer checks its access tokens.
        #[arg(long, requires = "sign_in")]
        sign_in_front: Option<String>,
        /// Let launched pipelines run steps without a container on a server
        /// with logins. Such a step can read what the server can, its
        /// passwords included, so use it only if you trust everyone who
        /// writes its pipelines; off by default.
        #[arg(long, requires = "allow_launch")]
        allow_process_steps: bool,
        /// The sign-in service is this Amazon Cognito user pool, such as
        /// eu-west-1_AbCdEf123: adding an account on the Accounts page makes
        /// its Cognito user, which emails an invite.
        #[arg(long, requires = "sign_in")]
        cognito_user_pool: Option<String>,
        /// The team's own S3 buckets, such as lab-data,lab-archive. Nobody can
        /// use them for a run until an admin connects them to projects, in the
        /// web UI or with `elrio buckets connect`.
        #[arg(
            long,
            requires = "sign_in",
            value_delimiter = ',',
            value_name = "NAMES"
        )]
        data_buckets: Vec<String>,
    },
    /// Let Claude or another agent drive elrio: an MCP server on standard
    /// input and output, talking to an `elrio serve`. Agents start it
    /// themselves; see docs/ai-agent.md.
    ///
    /// On a server with logins, the agent's own key comes from `ELRIO_KEY`.
    Mcp {
        /// The `elrio serve` to talk to, such as
        /// https://elrio.example.com. Without it, and without a key, elrio
        /// uses this computer's, and starts it if none is running.
        #[arg(long)]
        api: Option<String>,
        /// Which agent this is, such as claude-code: uses the key that
        /// `elrio login --agent` got for it. Without it, the key of the
        /// first agent connected on this computer.
        #[arg(long, requires = "api")]
        agent: Option<String>,
    },
    /// Sign this command line in to a server with logins, through your
    /// browser, or connect an agent with `--agent`. The key is kept in the
    /// Keychain (or a file only you can read). The command line then looks at
    /// the server as you, with `--api`, and adds a pipeline version after your
    /// click in the browser; an agent acts for you, through `elrio mcp`.
    Login {
        /// The server's address, such as https://elrio.example.com.
        address: String,
        /// Connect this agent, such as claude-code, instead of signing the
        /// command line in.
        #[arg(long)]
        agent: Option<String>,
        /// Print the page to open instead of opening a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Set up, upgrade or take down an install on AWS, or change who can
    /// reach it, through a role made for elrio in your AWS account. Its data is never deleted, and runs in
    /// progress finish on the version they started with.
    Cloud {
        #[command(subcommand)]
        action: CloudAction,
    },
    /// The install's worker machines, on its server machine: what starts and
    /// ends them (ARCHITECTURE.md §14.3). elrio runs it by itself.
    #[command(hide = true)]
    Pool {
        #[command(subcommand)]
        action: pool::PoolAction,
    },
    /// List the requests from agents that wait for a person, or answer one:
    /// yes starts its run, `--no` starts nothing.
    Approve {
        /// The request, as the agent or the list gives it.
        request: Option<String>,
        /// Answer no.
        #[arg(long, requires = "request")]
        no: bool,
        /// The `elrio serve` the agent asked through (default: this
        /// computer's).
        #[arg(long)]
        api: Option<String>,
    },
    /// Write the JSON Schemas for specs, lockfiles and events.
    Schema {
        #[arg(long, default_value = "schema")]
        out: PathBuf,
    },
}

/// Reuse from a named run (ARCHITECTURE.md §16.5). Without these, every
/// step runs.
#[derive(Debug, Clone, Default, clap::Args)]
struct ReuseArgs {
    /// Carry on from this run, which failed, was cancelled or was lost:
    /// reuse every step it finished that nothing has changed.
    #[arg(long, value_name = "RUN")]
    resume: Option<String>,
    /// Reuse every step this run finished that nothing has changed,
    /// whatever its outcome.
    #[arg(long, value_name = "RUN")]
    reuse_from: Option<String>,
    /// Run this step even though it could be reused: a step name, which
    /// covers every sample, or one step, as `quant[S7]`. Repeatable.
    #[arg(long, value_name = "STEP")]
    rerun: Vec<String>,
    /// Reuse only this step, and run every other: a step name or one step.
    /// Repeatable.
    #[arg(long, value_name = "STEP")]
    reuse_only: Vec<String>,
}

/// Changes to the pipeline catalogue (ARCHITECTURE.md §17).
#[derive(Debug, Clone, Subcommand)]
enum PipelinesAction {
    /// Add a pipeline by name, with no versions yet, so that drafts of it
    /// can run (ARCHITECTURE.md §18). Its code numbers its runs.
    New {
        /// The pipeline's name, such as `vcf2maf`.
        name: String,
        /// Its code, 2 to 10 capital letters or digits, such as V2M. It
        /// never changes. Suggested from the name when not given.
        #[arg(long)]
        code: Option<core_types::project::PipelineCode>,
    },
    /// Add a version: a snapshot of a git source
    /// (`<repository>//<folder>@<tag, branch or commit>`) or a local folder.
    Add {
        /// The pipeline's name, such as `rnaseq`.
        name: String,
        /// Where it comes from, such as
        /// `github.com/your-lab/pipelines//rnaseq@rnaseq-v1.0` or `./rnaseq`.
        source: String,
        /// The version's label, such as `1.0`.
        #[arg(long)]
        version: String,
        /// Ask this `elrio serve` to fetch and add it (it needs
        /// `--allow-catalogue`), instead of adding it here.
        #[arg(long)]
        api: Option<String>,
        /// With `--api`, on a server with logins: print the page where you
        /// approve it instead of opening a browser.
        #[arg(long)]
        no_browser: bool,
        /// The pipeline's code, if this is its first version and it is not
        /// in the catalogue yet. Suggested from the name when not given.
        #[arg(long, conflicts_with = "api")]
        code: Option<core_types::project::PipelineCode>,
        /// Do not build its steps' images now: they are built when it is
        /// first launched, or with `elrio builds start`.
        #[arg(long, conflicts_with = "api")]
        no_build: bool,
    },
    /// Make a version the one `elrio run <name>` runs.
    Default { name: String, version: String },
    /// Stop a version being launched. It is kept, because runs refer to it.
    Retire { name: String, version: String },
    /// Every change to a pipeline's versions, oldest first.
    History { name: String },
}

/// Image builds (ARCHITECTURE.md §6.7).
#[derive(Debug, Clone, Subcommand)]
enum BuildsAction {
    /// One build, with its whole log.
    Show { build: core_types::ids::BuildId },
    /// Build the images a pipeline's pixi steps need, unless they are built:
    /// a pipeline's name, folder or spec, as `elrio run` takes.
    Start { pipeline: PathBuf },
}

#[derive(Debug, Clone, Subcommand)]
enum RunsAction {
    /// Carry on an interrupted run, whose steps run on workers and whose
    /// orchestrator has said nothing for a minute, as when its machine
    /// restarted. `elrio serve` does this by itself; do it by hand where
    /// none runs. The run goes on here, in this command, as `elrio run` does.
    TakeOver {
        run: String,
        /// Maximum tasks in flight.
        #[arg(short = 'j', long, default_value_t = 256)]
        jobs: usize,
        /// A shell command run while tasks wait, to grow the worker pool, as
        /// for `elrio run`.
        #[arg(long, env = "ELRIO_SCALE_CMD")]
        scale_cmd: Option<String>,
    },
    /// Give a run a title, such as "Batch 3, GENCODE 46", or clear it with "".
    Title { run: String, title: String },
    /// File a run in a project or an analysis, move it, or take it out,
    /// while it runs or after. Its number stays, and the run's history keeps
    /// each change. A run in an analysis is in the analysis's project.
    #[command(group(clap::ArgGroup::new("where").required(true).multiple(true)
        .args(["project", "no_project", "analysis", "no_analysis"])))]
    File {
        run: String,
        /// The project to file it in, by its key, such as ATLAS.
        #[arg(long, conflicts_with_all = ["no_project", "analysis"])]
        project: Option<core_types::project::ProjectKey>,
        /// Take it out of its project.
        #[arg(long, conflicts_with = "analysis")]
        no_project: bool,
        /// The analysis to put it in, by its number, such as 12.
        #[arg(long, conflicts_with = "no_analysis")]
        analysis: Option<core_types::project::AnalysisNumber>,
        /// Take it out of its analysis; it keeps the analysis's project.
        #[arg(long)]
        no_analysis: bool,
    },
    /// Sign a run off within its analysis: accept it, reject it with a
    /// reason, mark it superseded by another run, or clear its verdict.
    /// Recorded as the operator.
    #[command(name = "sign-off", group(clap::ArgGroup::new("verdict").required(true)
        .args(["accept", "reject", "superseded_by", "clear"])))]
    SignOff {
        run: String,
        /// These are the results to use. Only a run that succeeded.
        #[arg(long)]
        accept: bool,
        /// Not to be used, with a reason if you like, such as "wrong
        /// annotation".
        #[arg(long, value_name = "REASON", num_args = 0..=1)]
        reject: Option<Option<String>>,
        /// Replaced by this run, in the same analysis.
        #[arg(long, value_name = "RUN")]
        superseded_by: Option<String>,
        /// Back to no verdict.
        #[arg(long)]
        clear: bool,
    },
    /// Delete the files that a run's steps made for each other, to save
    /// space. Its results, history and logs stay. Says first what it deletes,
    /// and asks. Only a run that succeeded.
    CleanUp {
        run: String,
        /// Delete them without asking.
        #[arg(long)]
        yes: bool,
    },
}

/// Analyses (ARCHITECTURE.md §18).
#[derive(Debug, Clone, Subcommand)]
enum AnalysesAction {
    /// Add an analysis, such as "Batch 3 quantification". It gets the next
    /// number.
    Add {
        name: String,
        /// The project to put it in, by its key.
        #[arg(long)]
        project: Option<core_types::project::ProjectKey>,
    },
    /// Rename an analysis. Its number stays the same.
    Rename {
        analysis: core_types::project::AnalysisNumber,
        name: String,
    },
    /// File an analysis, and so all its runs, in a project, move it, or take
    /// it out of one.
    #[command(group(clap::ArgGroup::new("where").required(true).args(["project", "no_project"])))]
    File {
        analysis: core_types::project::AnalysisNumber,
        /// The project to file it in, by its key.
        #[arg(long)]
        project: Option<core_types::project::ProjectKey>,
        /// Take it out of its project.
        #[arg(long)]
        no_project: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum AccountsAction {
    /// Add an account that may log in, by the email address its sign-in
    /// service gives. The first account must be an admin.
    Add {
        email: String,
        /// Their name, as the pages and the history show it.
        #[arg(long)]
        name: String,
        /// What they may do: member (look only), launch (also start runs
        /// and organise analyses) or admin (everything).
        #[arg(long, default_value = "member")]
        role: core_types::account::Role,
        /// Add nobody if there is an admin already. For setting up a server
        /// machine, which may be an install's second.
        #[arg(long)]
        if_no_admin: bool,
    },
    /// Give an account another role. The last admin stays an admin.
    Role {
        /// Their account number or email address.
        account: String,
        role: core_types::account::Role,
    },
    /// Remove an account: it can no longer log in, and its logins end.
    /// The history still names it.
    Remove {
        /// Their account number or email address.
        account: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum ProjectsAction {
    /// Add a project, such as "Tumour atlas".
    Add {
        name: String,
        /// Its key, 2 to 10 capital letters or digits, such as ATLAS. It
        /// never changes. Suggested from the name when not given.
        #[arg(long)]
        key: Option<core_types::project::ProjectKey>,
    },
    /// Rename a project. Its key stays the same.
    Rename {
        key: core_types::project::ProjectKey,
        name: String,
    },
    /// List a project's members, who see its runs on a server with logins,
    /// or add or remove one, by account number or email. Admins see every
    /// project.
    Members {
        key: core_types::project::ProjectKey,
        #[command(subcommand)]
        action: Option<MembersAction>,
    },
    /// List a project's S3 folders, or add or remove one, such as
    /// s3://lab-data/client-a/. On a server with logins, only the project's
    /// members and admins can browse them or start runs on their files.
    Folders {
        key: core_types::project::ProjectKey,
        #[command(subcommand)]
        action: Option<FoldersAction>,
    },
    /// Say whether a project's runs are cleaned up by themselves, as with
    /// `elrio runs clean-up`, or change that. `elrio serve` does the
    /// cleaning up. Runs that were accepted stay as they are, and so do
    /// those of a pipeline that marks no output as a result.
    CleanUp {
        key: core_types::project::ProjectKey,
        /// Clean up each run this many days after it succeeds.
        #[arg(long, value_name = "DAYS", conflicts_with = "never")]
        after_days: Option<u32>,
        /// Clean up runs only by hand, as it is unless you change it.
        #[arg(long)]
        never: bool,
    },
}

/// The team's own buckets (ARCHITECTURE.md §18).
#[derive(Debug, Clone, Subcommand)]
enum BucketsAction {
    /// Let a project's runs use a bucket, or a folder in one, such as
    /// s3://lab-data/batch-3/.
    Connect {
        /// The bucket, or the folder in it.
        place: String,
        #[command(flatten)]
        to: BucketsTo,
    },
    /// Stop them using it. Runs that have started go on.
    Disconnect {
        /// The bucket, or the folder in it.
        place: String,
        #[command(flatten)]
        to: BucketsTo,
    },
}

/// Whose runs may use it.
#[derive(Debug, Clone, clap::Args)]
#[group(required = true, multiple = false)]
struct BucketsTo {
    /// Runs in this project. Give it again for another.
    #[arg(long, value_name = "KEY")]
    project: Vec<core_types::project::ProjectKey>,
    /// Runs in every project, and in none.
    #[arg(long)]
    everyone: bool,
}

/// A project's S3 folders (ARCHITECTURE.md §18).
#[derive(Debug, Clone, Subcommand)]
enum FoldersAction {
    /// Close an S3 folder to everyone but the project's members.
    Add { folder: String },
    /// Open it again to anyone who may start runs.
    Remove { folder: String },
}

/// A project's members (ARCHITECTURE.md §18).
#[derive(Debug, Clone, Subcommand)]
enum MembersAction {
    /// Let an account see the project's runs.
    Add { account: String },
    /// Stop an account seeing the project's runs.
    Remove { account: String },
}

/// An install on AWS (ARCHITECTURE.md §14.7), through the
/// elrio-install role in your AWS account (deploy/aws/install-role.json).
#[derive(Debug, Clone, Subcommand)]
enum CloudAction {
    /// Set up an install, in any region, or bring back one that is down: it
    /// shows what it makes and what that costs, and asks first.
    Up(cloud::UpArgs),
    /// Move the install to a release of elrio, the newest unless one is
    /// named, or change a setting: it shows what will change and asks
    /// first. Its data is never touched.
    Upgrade(cloud::UpgradeArgs),
    /// Let the internet address you are at reach the install, such as after
    /// it changed, or change which addresses may: it goes by your rights in
    /// AWS, shows what will change and asks first.
    Allow(cloud::AllowArgs),
    /// Take down the install's machines, for an admin of the install: its
    /// bucket, database and accounts stay, and `up` brings it back.
    Down(cloud::DownArgs),
}

/// One store per install (ARCHITECTURE.md §5.3).
#[derive(Debug, Clone, Subcommand)]
enum StoreAction {
    /// When this install claimed or took over each store, oldest first,
    /// with times in seconds since 1970.
    History,
    /// Copy to S3 the files of runs made without it, before turning it on
    /// with `--cas`. Deletes nothing, copies only what S3 does not have, and
    /// can be run again if it is interrupted.
    #[command(name = "copy-to-s3")]
    CopyToS3,
    /// Make the store, and this machine's cache, belong to this install,
    /// after the database they belonged to was lost. It is recorded in this
    /// install's history, and the old install's runs cannot be reached any
    /// more.
    TakeOver {
        /// The install the store belongs to now, as the refusal names it, or
        /// `none` for a store from before install IDs. If the store belongs
        /// to any other install, nothing changes.
        #[arg(long, value_name = "INSTALL_ID|none")]
        from: store::From,
    },
}

/// One store per person, because there is one history: a store in each folder
/// would hide the files of runs made in the others (ARCHITECTURE.md §5.4).
fn default_store() -> PathBuf {
    std::env::home_dir().unwrap_or_default().join(".elrio")
}

/// What `elrio db up` creates.
const DEFAULT_DB: &str = "postgres://elrio:elrio@localhost:5433/elrio";

#[derive(Debug, Clone, Subcommand)]
enum DbAction {
    /// Start (or reuse) a local Postgres container and print its URL.
    Up {
        /// Host port; 5433 avoids clashing with a Postgres already on 5432.
        #[arg(long, default_value_t = 5433)]
        port: u16,
        #[arg(long, env = "ELRIO_DB_CONTAINER", default_value = crate::db::CONTAINER)]
        name: String,
    },
    /// Connect to --db (creating the tables in an empty one) and report whether TLS is used.
    Ping,
    /// Update --db for this version of elrio, keeping everything in it. Needed only for a database of your own, after installing a new version.
    Migrate,
    /// Stop the local Postgres container (its data volume is kept).
    Down {
        #[arg(long, env = "ELRIO_DB_CONTAINER", default_value = crate::db::CONTAINER)]
        name: String,
    },
}

/// What is shown when `ELRIO_LOG` is not set: elrio's own warnings, and only
/// errors from its libraries.
const OWN_WARNINGS: &str =
    "error,elrio=warn,engine=warn,cas=warn,executor_local=warn,core_types=warn";

fn main() -> ExitCode {
    let filter = match std::env::var("ELRIO_LOG") {
        Ok(asked) if !asked.trim().is_empty() => tracing_subscriber::EnvFilter::new(asked),
        _ => tracing_subscriber::EnvFilter::new(OWN_WARNINGS),
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        // Else a closed stderr, as after `2>&1 | head`, makes a warning panic.
        .log_internal_errors(false)
        .init();
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let (cli, launch) = match launch::parse(std::env::args_os().collect(), &rt) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let ended = rt.block_on(commands::dispatch(cli, launch));
    // Dropping the runtime would wait for ever for work that cannot be
    // aborted, such as reading from a drive that no longer answers.
    rt.shutdown_timeout(std::time::Duration::from_secs(10));
    match ended {
        Ok(code) => code,
        // The reader went away, as `| head` does once it has enough.
        Err(e) if broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

/// Whether writing the output failed because its reader went away.
fn broken_pipe(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

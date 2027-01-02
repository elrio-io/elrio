//! `elrio mcp` (ARCHITECTURE.md §15): an MCP server on standard input and
//! output whose tools each call one endpoint of an `elrio serve`. It opens
//! no database or store and holds no AWS credentials, so an agent can do
//! nothing through it that the API does not allow.

use std::process::ExitCode;

use anyhow::Result;
use std::collections::BTreeMap;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::{InputResponses, RequestState};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResponse, CallToolResult, ContentBlock, ElicitRequest, ElicitRequestParams,
    ElicitationAction, ElicitationSchema, Implementation, InputRequest, InputRequiredResult,
    ProtocolVersion, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// The most of a file `read_file` returns.
const MAX_FILE_BYTES: usize = 1 << 20;

const INSTRUCTIONS: &str = "elrio runs biotech pipelines, such as RNA-seq. Use these tools to see \
which pipelines there are and what each needs, to follow runs, and to explain failures from \
their logs. To start a run, call preview_launch, show the person what it would do (samples, \
files and steps) and any warnings, and call start_launch only after they agree. elrio then asks the person \
to confirm in a prompt from this app, or, if the app cannot show one, waits until they run \
the `elrio approve` command it names. On a server with logins, a person approves on its \
Requests page instead, and elrio gives you the link to pass on. If a run turns out to be a mistake, \
such as one on the wrong samplesheet, call stop_run at once; elrio asks the person to confirm that too.";

/// The key of the one prompt in an `InputRequiredResult` (MCP 2026-07-28).
const PROMPT: &str = "approve";

#[derive(Debug, Clone)]
pub struct Elrio {
    api: String,
    http: reqwest::Client,
    /// The agent's sign-in at what stands in front of the server, if
    /// something does.
    front: Option<crate::login::FrontLogin>,
    tool_router: ToolRouter<Self>,
    /// When the server last said this agent's key ends, and its name: in a
    /// key's last 5 days, each answer to the agent says so.
    key_ends: std::sync::Arc<std::sync::Mutex<Option<(i64, String)>>>,
    /// Set when the server is this computer's own, for elrio to start.
    local: Option<std::sync::Arc<Local>>,
}

/// This computer's own server, which elrio starts when an agent needs it.
#[derive(Debug)]
struct Local {
    cli: crate::Cli,
    /// Whether it has been made sure of in this session. Held while it
    /// starts, so that tool calls made together start one.
    up: tokio::sync::Mutex<bool>,
}

/// What to tell the person about a run that was asked to stop.
fn stopping_words(v: &Value, number: Option<&str>) -> String {
    let page = v["page"].as_str().unwrap_or_default();
    match number {
        Some(n) => format!(
            "{n} is stopping: its running steps end within moments, or on worker machines within about 20 seconds, and what it finished is kept. Check with get_run that it is cancelled; its page is {page}."
        ),
        None => format!("The run had not started, and now never does; its page is {page}."),
    }
}

/// What to tell the person about a run that is being cleaned up.
fn cleaning_words(name: &str, page: &str) -> String {
    format!(
        "{name} is being cleaned up: the files its steps made for each other are being deleted, and its results, history and logs stay. Its page is {page}."
    )
}

/// What to tell the person about a launch that waits for its images.
fn waiting_words(v: &Value) -> String {
    let steps: Vec<String> = v["waiting_for"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| {
            w["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .collect();
    format!(
        "The run waits for the images of {} to be built, and starts by itself once they are; nothing runs before then. Its page, {}, shows the builds meanwhile; list_builds and read_build follow them.",
        steps.join("; "),
        v["page"].as_str().unwrap_or_default()
    )
}

/// What to tell the person about a run that has not started yet.
fn starting_words(v: &Value) -> String {
    format!(
        "Run {} is starting, but has not started yet: its images may have to be built or copied first, which can take minutes. Until it has started, get_run does not find it. Do not start it again; its page, {}, says how it goes, and says so if it could not start.",
        v["run_id"].as_str().unwrap_or_default(),
        v["page"].as_str().unwrap_or_default()
    )
}

/// A tool's answer: its JSON, or an error in plain words.
type Answer = Result<CallToolResult, ErrorData>;

/// Its JSON, with a sentence for the agent before it.
fn said(value: Value, words: String) -> Answer {
    let mut r = CallToolResult::structured(value);
    r.content.insert(0, ContentBlock::text(words));
    Ok(r)
}

fn failed(message: String) -> Answer {
    Ok(CallToolResult::error(vec![ContentBlock::text(message)]))
}

/// Refuses to list a folder on this machine. The launch form lists them for
/// the person at the computer, who hasn't said that an agent may look too.
fn only_s3(location: &str) -> Option<Answer> {
    (!location.starts_with("s3://")).then(|| {
        failed(format!(
            "only s3:// folders can be listed, not {location}; ask the person for the paths of files on their computer"
        ))
    })
}

/// Where a run's page is: its number in lowercase, or its run id if it has
/// none.
fn run_address(v: &Value) -> String {
    match v["number"].as_str() {
        Some(n) => n.to_ascii_lowercase(),
        None => v["run_id"].as_str().unwrap_or_default().to_owned(),
    }
}

/// Splits `salmon[S4]` into the step and its row's key.
fn step_path(step: &str, key: Option<&str>) -> String {
    match (step.split_once('['), key) {
        (Some((name, rest)), _) => format!("{name}/{}", rest.trim_end_matches(']')),
        (None, Some(s)) => format!("{step}/{s}"),
        (None, None) => step.to_owned(),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListRuns {
    /// At most this many runs (default 20).
    pub limit: Option<u32>,
    /// Only runs that started before this run (its number or run id).
    pub before: Option<String>,
    /// Only runs in this project, by its key from list_projects, such as ATLAS.
    pub project: Option<String>,
    /// Only runs in this analysis, by its number from list_analyses.
    pub analysis: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RunArg {
    /// A run: its number, such as RNASEQ-14, or its run id, as list_runs gives them.
    pub run: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StepArg {
    /// A run id.
    pub run: String,
    /// The step, such as `salmon`, or one task of it, such as `salmon[S4]`.
    pub step: String,
    /// The row's key, for a step that runs once per row, if not in `step`.
    pub key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LogArgs {
    /// A run id.
    pub run: String,
    /// The step, such as `salmon`, or one task of it, such as `salmon[S4]`.
    pub step: String,
    /// The row's key, for a step that runs once per row, if not in `step`.
    pub key: Option<String>,
    /// An earlier attempt's id; the latest when absent.
    pub attempt: Option<String>,
    /// `stdout` or `stderr`; both when absent.
    pub stream: Option<String>,
    /// How many of the last lines to return (default 200).
    pub lines: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileArg {
    /// A file's fingerprint, as a run's outputs give it.
    pub file: String,
    /// For trace_file: follow inputs back to the files elrio was given.
    pub recursive: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FolderArg {
    /// An `s3://` folder, such as `s3://lab-data/2026-11-02/`.
    pub location: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PreviewArgs {
    /// A supported pipeline's name, from list_pipelines.
    pub pipeline: String,
    /// A local path or `s3://` URL for each of the pipeline's options, keyed
    /// by the option's name, such as `samplesheet`, `genome` or `gtf`.
    pub options: std::collections::BTreeMap<String, String>,
    /// The settings to choose, by name, such as `{"peaks": "broad"}`, from
    /// list_pipelines' settings; the others have their defaults.
    pub settings: Option<std::collections::BTreeMap<String, Value>>,
    /// Reuse from a named run: `resume` or `reuse_from` (a run id), and
    /// optionally `rerun` or `reuse_only` (step names).
    pub reuse: Option<Value>,
    /// A samplesheet's CSV text instead of its location, keyed by its
    /// option, such as one made from samples_from_folder's rows. elrio keeps
    /// it with the run.
    pub tables: Option<std::collections::BTreeMap<String, String>>,
    /// The project to file the run in, by its key from list_projects; no
    /// project when absent.
    pub project: Option<String>,
    /// The analysis to put the run in, by its number from list_analyses; the
    /// run is then in the analysis's project, so not with `project`.
    pub analysis: Option<u64>,
    /// A title saying what the run is for, such as "Batch 3, GENCODE 46".
    pub title: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FromFolderArgs {
    /// A supported pipeline's name, from list_pipelines.
    pub pipeline: String,
    /// An `s3://` folder of FASTQ files.
    pub location: String,
    /// The samplesheet's option, needed only when the pipeline has several.
    pub option: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PipelineArg {
    /// A pipeline's name, from list_pipelines.
    pub pipeline: String,
    /// One of its versions; the default version when absent.
    pub version: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NewProjectArgs {
    /// The project's name, such as "Tumour atlas".
    pub name: String,
    /// Its key, 2 to 10 capital letters or digits, such as ATLAS; suggested
    /// from the name when absent. It never changes.
    pub key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TitleArgs {
    /// A run: its number, such as RNASEQ-14, or its run id.
    pub run: String,
    /// What the run is for, such as "Batch 3, GENCODE 46"; empty clears it.
    pub title: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StopArgs {
    /// The run to stop: its number, such as RNASEQ-14, or its run id.
    pub run: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CleanUpArgs {
    /// The run to clean up: its number, such as RNASEQ-14, or its run id.
    pub run: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BuildArg {
    /// A build's id, from list_builds.
    pub build: String,
    /// How many of the log's last lines to return (200 by default).
    #[serde(default)]
    pub lines: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AnalysisArg {
    /// An analysis, by its number from list_analyses, such as 12.
    pub analysis: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NewAnalysisArgs {
    /// What the runs in it try to answer, such as "Batch 3 quantification".
    pub name: String,
    /// The project to put it in, by its key from list_projects.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RenameAnalysisArgs {
    /// An analysis, by its number from list_analyses.
    pub analysis: u64,
    /// Its new name.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileAnalysisArgs {
    /// An analysis, by its number from list_analyses.
    pub analysis: u64,
    /// The project to file it in, by its key from list_projects; absent
    /// takes it out of its project.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RunInAnalysisArgs {
    /// A run: its number, such as RNASEQ-14, or its run id.
    pub run: String,
    /// The analysis to put it in, by its number from list_analyses; absent
    /// takes it out of its analysis.
    #[serde(default)]
    pub analysis: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileArgs {
    /// A run: its number, such as RNASEQ-14, or its run id.
    pub run: String,
    /// The project to file it in, by its key from list_projects; absent
    /// takes the run out of its project.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StartArgs {
    /// The `preview` id that preview_launch returned.
    pub preview: String,
}

impl Elrio {
    /// `key` is the agent's own key, for a server with logins
    /// (ARCHITECTURE.md §19): sent with every request.
    pub fn new(api: &str, key: Option<&str>, front: Option<crate::login::FrontLogin>) -> Self {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(v) = key.filter(|k| !k.trim().is_empty()).and_then(|k| {
            let key = k.trim();
            let value = match front {
                Some(_) => key.to_owned(),
                None => format!("Bearer {key}"),
            };
            reqwest::header::HeaderValue::from_str(&value).ok()
        }) {
            let mut v = v;
            v.set_sensitive(true);
            let name = match front {
                Some(_) => reqwest::header::HeaderName::from_static(crate::login::KEY_HEADER),
                None => reqwest::header::AUTHORIZATION,
            };
            headers.insert(name, v);
        }
        Self {
            api: api.trim_end_matches('/').to_owned(),
            // A client that cannot be built with these headers keeps none,
            // and the server then refuses with its own message.
            http: reqwest::Client::builder()
                .default_headers(headers)
                .build()
                .unwrap_or_default(),
            front,
            tool_router: Self::tool_router(),
            key_ends: Default::default(),
            local: None,
        }
    }

    /// Notes when the agent's key ends, if the server said.
    fn note_key(&self, res: &reqwest::Response) {
        let h = |name| {
            res.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        if let (Some(ends), Some(agent)) = (h("elrio-key-ends"), h("elrio-key-agent"))
            && let Ok(ends) = ends.parse::<i64>()
            && let Ok(mut k) = self.key_ends.lock()
        {
            *k = Some((ends, agent));
        }
    }

    /// The sentence to add to an answer when the key ends within 5 days.
    fn key_note(&self) -> Option<String> {
        let (ends, agent) = self.key_ends.lock().ok()?.clone()?;
        Some(format!(
            "Tell the person: this agent's key ends on {} (UTC). To get a new one, {}.",
            engine::accounts::day(ends),
            engine::accounts::renew_with(&self.api, &agent),
        ))
    }

    fn unreachable(&self, e: &reqwest::Error) -> String {
        format!(
            "cannot reach elrio serve at {}: {e}. Is `elrio serve` running? On AWS, open the tunnel with scripts/ui.sh first.",
            self.api
        )
    }

    /// Sends a request, first starting this computer's own server if that is
    /// where it goes and nothing answers.
    async fn reach(
        &self,
        req: reqwest::RequestBuilder,
    ) -> std::result::Result<reqwest::Response, String> {
        // Its token lasts minutes, and this server runs for days.
        let req = match &self.front {
            Some(f) => f.pass(req).await,
            None => req,
        };
        let Some(local) = &self.local else {
            return req.send().await.map_err(|e| self.unreachable(&e));
        };
        let start = async || {
            let mut up = local.up.lock().await;
            if !*up {
                crate::local::ensure(&local.cli)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                *up = true;
            }
            Ok::<(), String>(())
        };
        start().await?;
        let again = req.try_clone();
        match (req.send().await, again) {
            // Stopped since, as by an upgrade or `elrio serve --stop`.
            (Err(e), Some(again)) if e.is_connect() => {
                *local.up.lock().await = false;
                start().await?;
                again.send().await.map_err(|e| self.unreachable(&e))
            }
            (sent, _) => sent.map_err(|e| self.unreachable(&e)),
        }
    }

    /// Sends a request and returns its JSON, or the error to give the agent.
    async fn send(&self, req: reqwest::RequestBuilder) -> std::result::Result<Value, String> {
        let res = self.reach(req).await?;
        self.note_key(&res);
        let status = res.status();
        let body = res.text().await.map_err(|e| self.unreachable(&e))?;
        let value: Value = serde_json::from_str(&body).unwrap_or(Value::String(body));
        if status.is_success() {
            Ok(value)
        } else {
            let message = value["error"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            Err(format!("elrio answered {status}: {message}"))
        }
    }

    async fn get(&self, path: &str) -> std::result::Result<Value, String> {
        self.send(self.http.get(format!("{}{path}", self.api)))
            .await
    }

    /// The address of a page in the browser, at the address this server
    /// reaches `elrio serve` at, which is the person's too.
    fn page(&self, path: &str) -> Value {
        Value::String(format!("{}{path}", self.api))
    }

    /// A run's view with links to its page and each step's, at its number
    /// where it has one (ARCHITECTURE.md §18).
    fn run_pages(&self, mut v: Value) -> Value {
        let run = run_address(&v);
        if let Some(steps) = v["steps"].as_object_mut() {
            for (name, step) in steps.iter_mut() {
                step["page"] = self.page(&format!("/runs/{run}/steps/{}", step_path(name, None)));
            }
        }
        if !run.is_empty() {
            v["page"] = self.page(&format!("/runs/{run}"));
        }
        v
    }

    /// An analysis with a link to its page, and each of its runs to theirs.
    fn analysis_pages(&self, mut v: Value) -> Value {
        let n = v["number"].clone();
        if !n.is_null() {
            v["page"] = self.page(&format!("/analyses/{n}"));
        }
        if let Some(runs) = v["runs"].as_array_mut() {
            for r in runs {
                let run = run_address(r);
                r["page"] = self.page(&format!("/runs/{run}"));
            }
        }
        v
    }

    /// The answer as a tool result; an array is wrapped in `{key: …}`.
    fn answer(value: std::result::Result<Value, String>, key: &str) -> Answer {
        match value {
            Ok(v @ Value::Object(_)) => Ok(CallToolResult::structured(v)),
            Ok(v) => Ok(CallToolResult::structured(json!({ key: v }))),
            Err(m) => failed(m),
        }
    }
}

#[tool_router]
impl Elrio {
    /// The supported pipelines, and the options each takes.
    #[tool(
        description = "List the supported pipelines and the options each takes (a samplesheet and input files), and which must be given; and the settings that a person may choose for a run, with their defaults. Ask the person about a setting without a default.",
        annotations(read_only_hint = true)
    )]
    async fn list_pipelines(&self) -> Answer {
        Self::answer(self.get("/api/v1/pipelines").await, "pipelines")
    }

    #[tool(
        description = "Read one version of a pipeline: its options, and its graph of steps, with what each step reads and whether once, once per row of a table, or every row's result gathered. Use it to explain what a pipeline does or to check the order of its steps; `page` is where the person sees the graph in the browser.",
        annotations(read_only_hint = true)
    )]
    async fn get_pipeline(&self, Parameters(a): Parameters<PipelineArg>) -> Answer {
        let path = format!(
            "/api/v1/pipelines/{}/{}",
            a.pipeline,
            a.version.as_deref().unwrap_or("default")
        );
        let v = self.get(&path).await.map(|mut v| {
            let page = format!(
                "/pipelines/{}/{}",
                v["name"].as_str().unwrap_or_default(),
                v["version"].as_str().unwrap_or_default()
            );
            v["page"] = self.page(&page);
            v
        });
        Self::answer(v, "pipeline")
    }

    #[tool(
        description = "List the projects runs are filed in, each with its key (such as ATLAS), name and how many runs it holds. A run need not be in a project.",
        annotations(read_only_hint = true)
    )]
    async fn list_projects(&self) -> Answer {
        Self::answer(self.get("/api/v1/projects").await, "projects")
    }

    #[tool(
        description = "List the analyses, each with its number (such as 12), name, project and how many runs it holds. An analysis holds the runs that tried to answer one question, such as \"Batch 3 quantification\"; a run in one is in its project.",
        annotations(read_only_hint = true)
    )]
    async fn list_analyses(&self) -> Answer {
        let v = self.get("/api/v1/analyses").await.map(|mut v| {
            if let Some(all) = v.as_array_mut() {
                for a in all {
                    let n = a["number"].clone();
                    a["page"] = self.page(&format!("/analyses/{n}"));
                }
            }
            v
        });
        Self::answer(v, "analyses")
    }

    #[tool(
        description = "List image builds, newest first. A build turns a step's pixi package list into a container image, apart from any run. Each says what it built (pipeline and steps), who asked, the machine it ran on, its state (waiting, building, succeeded, failed or lost), the image it made or why it failed, and `page`, the address of its page in the browser.",
        annotations(read_only_hint = true)
    )]
    async fn list_builds(&self) -> Answer {
        let v = self.get("/api/v1/builds").await.map(|mut v| {
            if let Some(builds) = v.as_array_mut() {
                for b in builds {
                    let id = b["build"].as_str().unwrap_or_default().to_owned();
                    b["page"] = self.page(&format!("/builds/{id}"));
                }
            }
            v
        });
        Self::answer(v, "builds")
    }

    #[tool(
        description = "Read one image build with the last lines of its log (200 by default): the whole log once it ended, or what it has written so far while it runs. Use it to explain why a build failed, such as a package with no version for the platform in pixi.lock.",
        annotations(read_only_hint = true)
    )]
    async fn read_build(&self, Parameters(a): Parameters<BuildArg>) -> Answer {
        let lines = a.lines.unwrap_or(200);
        let v = self
            .get(&format!("/api/v1/builds/{}", a.build))
            .await
            .map(|mut v| {
                if let Some(log) = v["log"].as_str() {
                    let all: Vec<&str> = log.lines().collect();
                    let start = all.len().saturating_sub(lines);
                    v["log"] = Value::String(all[start..].join("\n"));
                    v["log_lines_left_out"] = json!(start);
                }
                v["page"] = self.page(&format!("/builds/{}", a.build));
                v
            });
        Self::answer(v, "build")
    }

    #[tool(
        description = "Read one analysis by its number: its name, project and runs, newest first, each with its number, pipeline, status and title. It carries `page`, the address of its page in the browser.",
        annotations(read_only_hint = true)
    )]
    async fn get_analysis(&self, Parameters(a): Parameters<AnalysisArg>) -> Answer {
        let v = self
            .get(&format!("/api/v1/analyses/{}", a.analysis))
            .await
            .map(|v| self.analysis_pages(v));
        Self::answer(v, "analysis")
    }

    #[tool(
        description = "List runs, newest first, with each run's number (such as RNASEQ-14, or RNASEQ-DRAFT-7 for a draft run), title, project, status, pipeline, who started it and how many steps are done; or only one project's runs.",
        annotations(read_only_hint = true)
    )]
    async fn list_runs(&self, Parameters(a): Parameters<ListRuns>) -> Answer {
        let mut path = format!("/api/v1/runs?limit={}", a.limit.unwrap_or(20));
        if let Some(b) = a.before {
            path.push_str(&format!("&before={b}"));
        }
        if let Some(p) = a.project {
            path.push_str(&format!("&project={p}"));
        }
        if let Some(n) = a.analysis {
            path.push_str(&format!("&analysis={n}"));
        }
        let v = self.get(&path).await.map(|mut v| {
            if let Some(runs) = v.as_array_mut() {
                for r in runs {
                    let run = run_address(r);
                    r["page"] = self.page(&format!("/runs/{run}"));
                }
            }
            v
        });
        Self::answer(v, "runs")
    }

    #[tool(
        description = "Read one run: its status, why it failed if it did, the progress of copying its inputs, and every step with its state, attempts, failure reason and outputs. The run and each step carry `page`, the address of their page in the browser, to give the person.",
        annotations(read_only_hint = true)
    )]
    async fn get_run(&self, Parameters(a): Parameters<RunArg>) -> Answer {
        let v = self.get(&format!("/api/v1/runs/{}", a.run)).await;
        // A launch may still wait for its images: it has no run yet.
        if v.is_err()
            && let Ok(mut launch) = self.get(&format!("/api/v1/launches/{}", a.run)).await
        {
            launch["page"] = self.page(&format!("/runs/{}", a.run));
            let words = match launch["state"].as_str() {
                Some("failed") => format!(
                    "This launch never started a run: {}",
                    launch["message"].as_str().unwrap_or_default()
                ),
                _ => waiting_words(&launch),
            };
            return said(launch, words);
        }
        Self::answer(v.map(|v| self.run_pages(v)), "run")
    }

    #[tool(
        description = "Read the last lines of a step's log (200 by default), from its latest attempt or a given one, for one stream or both. Use it to explain why a step failed.",
        annotations(read_only_hint = true)
    )]
    async fn read_step_log(&self, Parameters(a): Parameters<LogArgs>) -> Answer {
        let mut path = format!(
            "/api/v1/runs/{}/steps/{}/log?",
            a.run,
            step_path(&a.step, a.key.as_deref())
        );
        if let Some(at) = &a.attempt {
            path.push_str(&format!("attempt={at}&"));
        }
        if let Some(s) = &a.stream {
            path.push_str(&format!("stream={s}&"));
        }
        let req = self.http.get(format!("{}{path}", self.api));
        let res = match self.reach(req).await {
            Ok(r) => r,
            Err(m) => return failed(m),
        };
        self.note_key(&res);
        let status = res.status();
        let body = match res.text().await {
            Ok(b) => b,
            Err(e) => return failed(self.unreachable(&e)),
        };
        if !status.is_success() {
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            return failed(format!(
                "elrio answered {status}: {}",
                v["error"].as_str().unwrap_or(&body)
            ));
        }
        let mut lines = Vec::new();
        let mut other = Vec::new();
        for l in body.lines() {
            let mut v: Value = serde_json::from_str(l).unwrap_or(Value::Null);
            if v["type"] == "output" {
                // One line each, without its line ending.
                if let Some(text) = v["text"].as_str() {
                    v["text"] = Value::String(text.trim_end_matches(['\n', '\r']).to_owned());
                }
                lines.push(v);
            } else if !v.is_null() {
                other.push(v);
            }
        }
        let total = lines.len();
        let keep = a.lines.unwrap_or(200);
        let lines = lines.split_off(total.saturating_sub(keep));
        Ok(CallToolResult::structured(json!({
            "lines": lines,
            "total_lines": total,
            "notes": other,
            "page": self.page(&format!("/runs/{}/steps/{}", a.run, step_path(&a.step, a.key.as_deref()))),
        })))
    }

    #[tool(
        description = "Read a step's memory, CPU and disk over time, with what it asked for, from its latest attempt.",
        annotations(read_only_hint = true)
    )]
    async fn read_step_usage(&self, Parameters(a): Parameters<StepArg>) -> Answer {
        let path = format!(
            "/api/v1/runs/{}/steps/{}/readings",
            a.run,
            step_path(&a.step, a.key.as_deref())
        );
        let page = self.page(&format!(
            "/runs/{}/steps/{}",
            a.run,
            step_path(&a.step, a.key.as_deref())
        ));
        let v = self.get(&path).await.map(|mut v| {
            v["page"] = page;
            v
        });
        Self::answer(v, "readings")
    }

    #[tool(
        description = "Read a result file by its fingerprint: its text, up to 1 MB, or a folder's entries. Says when a file is cut short or is not text.",
        annotations(read_only_hint = true)
    )]
    async fn read_file(&self, Parameters(a): Parameters<FileArg>) -> Answer {
        let url = format!("{}/api/v1/files/{}", self.api, a.file);
        let mut res = match self.reach(self.http.get(url)).await {
            Ok(r) => r,
            Err(m) => return failed(m),
        };
        self.note_key(&res);
        if !res.status().is_success() {
            let status = res.status();
            let v: Value = res.json().await.unwrap_or(Value::Null);
            return failed(format!(
                "elrio answered {status}: {}",
                v["error"].as_str().unwrap_or_default()
            ));
        }
        let is_folder = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with("application/json"));
        let mut bytes = Vec::new();
        let mut cut = false;
        loop {
            match res.chunk().await {
                Ok(Some(chunk)) => {
                    bytes.extend_from_slice(&chunk);
                    if bytes.len() > MAX_FILE_BYTES {
                        bytes.truncate(MAX_FILE_BYTES);
                        cut = true;
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => return failed(self.unreachable(&e)),
            }
        }
        let page = self.page(&format!("/files/{}", a.file));
        if is_folder {
            let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            return Ok(CallToolResult::structured(
                json!({ "folder": v, "page": page }),
            ));
        }
        Ok(CallToolResult::structured(match String::from_utf8(bytes) {
            Ok(text) => json!({ "text": text, "cut_short": cut, "page": page }),
            Err(e) => json!({
                "text": null,
                "not_text": true,
                "bytes_read": e.as_bytes().len(),
                "cut_short": cut,
                "page": page,
            }),
        }))
    }

    #[tool(
        description = "Trace a result file by its fingerprint: which step made it, in which run, from which inputs and settings; with recursive, back to the files elrio was given.",
        annotations(read_only_hint = true)
    )]
    async fn trace_file(&self, Parameters(a): Parameters<FileArg>) -> Answer {
        let mut path = format!("/api/v1/files/{}/provenance", a.file);
        if a.recursive == Some(true) {
            path.push_str("?recursive=true");
        }
        let page = self.page(&format!("/files/{}", a.file));
        let v = self.get(&path).await.map(|mut v| {
            v["page"] = page;
            v
        });
        Self::answer(v, "provenance")
    }

    #[tool(
        description = "List the places in the team's own S3 buckets that this person's projects may use, and which projects each is connected to. Start here to find files on a server with logins, then look inside with list_folder. A run must go in a project that its files' place is connected to. Connecting a bucket is for an admin, in the web UI.",
        annotations(read_only_hint = true)
    )]
    async fn list_buckets(&self) -> Answer {
        Self::answer(self.get("/api/v1/buckets").await, "buckets")
    }

    #[tool(
        description = "List an s3:// folder's files (names and sizes, never contents) and sub-folders, at most 1,000 of each. Use it to find a batch's samplesheet.",
        annotations(read_only_hint = true)
    )]
    async fn list_folder(&self, Parameters(a): Parameters<FolderArg>) -> Answer {
        if let Some(refused) = only_s3(&a.location) {
            return refused;
        }
        let mut url = match reqwest::Url::parse(&format!("{}/api/v1/folders", self.api)) {
            Ok(u) => u,
            Err(e) => return failed(format!("bad elrio serve address {}: {e}", self.api)),
        };
        url.query_pairs_mut().append_pair("location", &a.location);
        let req = self.http.get(url);
        Self::answer(self.send(req).await, "folder")
    }

    #[tool(
        description = "Build a table's rows from an s3:// folder, for a table whose pipeline allows it (from_folder in list_pipelines' options): FASTQ files are paired by name (`_R1`/`_R2` or `_1`/`_2`; lanes become rows with the same key). Returns the table's columns, the values a column may take, the value the pipeline suggests to start it with (prefill), the rows and the files that made no row. Write the CSV from it, filling the other columns with the person and telling them which values came from prefill, and pass it to preview_launch as tables.",
        annotations(read_only_hint = true)
    )]
    async fn table_from_folder(&self, Parameters(a): Parameters<FromFolderArgs>) -> Answer {
        if let Some(refused) = only_s3(&a.location) {
            return refused;
        }
        let mut url = match reqwest::Url::parse(&format!("{}/api/v1/tables/from-folder", self.api))
        {
            Ok(u) => u,
            Err(e) => return failed(format!("bad elrio serve address {}: {e}", self.api)),
        };
        url.query_pairs_mut()
            .append_pair("pipeline", &a.pipeline)
            .append_pair("location", &a.location);
        if let Some(o) = &a.option {
            url.query_pairs_mut().append_pair("option", o);
        }
        Self::answer(self.send(self.http.get(url)).await, "table")
    }

    #[tool(
        description = "Preview a run of a supported pipeline: each table's keys, every file it would read with its size, how many tasks each step would run, every setting, the steps that the settings leave out and why, with reuse options what it would reuse, and the project it would be filed in with its title; or, when its inputs fail a check (a missing or empty file, a missing column, a file listed twice, a row without a file a step needs), every problem instead. Starts nothing. Show the preview to the person before calling start_launch.",
        annotations(read_only_hint = true)
    )]
    async fn preview_launch(&self, Parameters(a): Parameters<PreviewArgs>) -> Answer {
        let mut body = json!({ "pipeline": a.pipeline, "options": a.options });
        if let Some(r) = a.reuse {
            body["reuse"] = r;
        }
        if let Some(s) = a.settings {
            body["settings"] = json!(s);
        }
        if let Some(s) = a.tables {
            body["tables"] = json!(s);
        }
        if let Some(p) = a.project {
            body["project"] = json!(p);
        }
        if let Some(n) = a.analysis {
            body["analysis"] = json!(n);
        }
        if let Some(t) = a.title {
            body["title"] = json!(t);
        }
        let req = self
            .http
            .post(format!("{}/api/v1/launches/preview", self.api))
            .json(&body);
        let res = match self.reach(req).await {
            Ok(r) => r,
            Err(m) => return failed(m),
        };
        self.note_key(&res);
        // Problems with the inputs are an answer for the person, not a
        // failure of the tool.
        if res.status() == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            let v: Value = match res.json().await {
                Ok(v) => v,
                Err(e) => return failed(self.unreachable(&e)),
            };
            let words = format!(
                "{} Tell the person each problem; nothing can be started until they are fixed.",
                v["error"].as_str().unwrap_or_default()
            );
            return said(v, words);
        }
        let status = res.status();
        let text = match res.text().await {
            Ok(t) => t,
            Err(e) => return failed(self.unreachable(&e)),
        };
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        if status.is_success() {
            Self::answer(Ok(value), "preview")
        } else {
            let message = value["error"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            failed(format!("elrio answered {status}: {message}"))
        }
    }

    #[tool(
        description = "Ask to start a previewed run, by the preview id from preview_launch, once the person has agreed. elrio asks the person to confirm in a prompt from this app; an app that cannot show one gets the command the person runs to approve it. elrio refuses if any file changed since the preview. Returns the run id once started; follow it with get_run.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn start_launch(
        &self,
        Parameters(a): Parameters<StartArgs>,
        context: RequestContext<RoleServer>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
    ) -> Result<CallToolResponse, ErrorData> {
        // Sent with this request (MCP 2026-07-28), or when the client
        // connected (earlier versions).
        let agent = context
            .client_info()
            .map(|i| i.name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "an unnamed MCP client".to_owned());
        // A retry with the app's answer to the prompt (MCP 2026-07-28).
        if let (Some(request), Some(responses)) = (state, responses) {
            let yes = responses
                .get(PROMPT)
                .is_some_and(|r| r["action"] == "accept");
            return self
                .reply(&request, yes, &agent, Kind::Start)
                .await
                .map(Into::into);
        }
        let body = json!({
            "preview": a.preview,
            "started_by": { "type": "agent", "name": agent },
        });
        let req = self
            .http
            .post(format!("{}/api/v1/runs", self.api))
            .json(&body);
        let waiting = match self.send(req).await.map(|v| self.run_pages(v)) {
            Ok(v) if v.get("request").is_some() => v,
            Ok(v) if v["waiting_for"].as_array().is_some_and(|w| !w.is_empty()) => {
                let words = waiting_words(&v);
                return said(v, words).map(Into::into);
            }
            Ok(v) if v["waiting_for_upgrade"] == true => {
                let words = format!(
                    "elrio is being upgraded, so the run waits, and starts by itself once that is done; nothing runs before then. Its page is {}.",
                    v["page"].as_str().unwrap_or_default()
                );
                return said(v, words).map(Into::into);
            }
            Ok(v) if v["starting"] == true => {
                let words = starting_words(&v);
                return said(v, words).map(Into::into);
            }
            other => return Self::answer(other, "started").map(Into::into),
        };
        self.ask_person(waiting, context, &agent, Kind::Start).await
    }

    #[tool(
        description = "Add a project to file runs in, such as \"Tumour atlas\" with the key ATLAS. The rules let an agent do this without asking; the history names the agent.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn add_project(
        &self,
        Parameters(a): Parameters<NewProjectArgs>,
        context: RequestContext<RoleServer>,
    ) -> Answer {
        let mut body =
            json!({ "name": a.name, "by": { "type": "agent", "name": agent_name(&context) } });
        if let Some(k) = a.key {
            body["key"] = json!(k);
        }
        let req = self
            .http
            .post(format!("{}/api/v1/projects", self.api))
            .json(&body);
        Self::answer(self.send(req).await, "project")
    }

    #[tool(
        description = "Give a run a title saying what it is for, such as \"Batch 3, GENCODE 46\", or clear it with an empty title. The rules let an agent do this without asking; the history names the agent.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn title_run(
        &self,
        Parameters(a): Parameters<TitleArgs>,
        context: RequestContext<RoleServer>,
    ) -> Answer {
        let body =
            json!({ "title": a.title, "by": { "type": "agent", "name": agent_name(&context) } });
        let req = self
            .http
            .post(format!("{}/api/v1/runs/{}/title", self.api, a.run))
            .json(&body);
        Self::answer(self.send(req).await.map(|v| self.run_pages(v)), "run")
    }

    #[tool(
        description = "Ask to stop a run that is going, or one that has yet to start, such as one started on the wrong samplesheet. What it has finished is kept, the steps it is running are cut short, and it can be resumed later. elrio asks the person to confirm in a prompt from this app; an app that cannot show one gets the command the person runs to approve it.",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn stop_run(
        &self,
        Parameters(a): Parameters<StopArgs>,
        context: RequestContext<RoleServer>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
    ) -> Result<CallToolResponse, ErrorData> {
        let agent = agent_name(&context);
        if let (Some(request), Some(responses)) = (state, responses) {
            let yes = responses
                .get(PROMPT)
                .is_some_and(|r| r["action"] == "accept");
            return self
                .reply(&request, yes, &agent, Kind::Stop)
                .await
                .map(Into::into);
        }
        let body = json!({ "by": { "type": "agent", "name": agent } });
        let req = self
            .http
            .post(format!("{}/api/v1/runs/{}/stop", self.api, a.run))
            .json(&body);
        let waiting = match self.send(req).await {
            Ok(v) if v.get("request").is_some() => v,
            Ok(v) => {
                // Someone asked already, or the rules let the agent.
                let v = self.run_pages(v);
                let words = stopping_words(&v, v["number"].as_str());
                return said(v, words).map(Into::into);
            }
            Err(m) => return failed(m).map(Into::into),
        };
        self.ask_person(waiting, context, &agent, Kind::Stop).await
    }

    #[tool(
        description = "Ask to clean up a run that succeeded, to save storage: this deletes the files that its steps made for each other, such as alignments that a later step has read. Its results, history and logs stay, but a later run can't reuse the steps whose files are gone. Suggest it only when the person wants to free space. elrio asks the person to confirm, and says how many files go, in a prompt from this app; an app that cannot show one gets the command the person runs to approve it.",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn clean_up_run(
        &self,
        Parameters(a): Parameters<CleanUpArgs>,
        context: RequestContext<RoleServer>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
    ) -> Result<CallToolResponse, ErrorData> {
        let agent = agent_name(&context);
        if let (Some(request), Some(responses)) = (state, responses) {
            let yes = responses
                .get(PROMPT)
                .is_some_and(|r| r["action"] == "accept");
            return self
                .reply(&request, yes, &agent, Kind::CleanUp)
                .await
                .map(Into::into);
        }
        let body = json!({ "by": { "type": "agent", "name": agent } });
        let req = self
            .http
            .post(format!("{}/api/v1/runs/{}/clean-up", self.api, a.run))
            .json(&body);
        let waiting = match self.send(req).await {
            Ok(v) if v.get("request").is_some() => v,
            Ok(v) => {
                let v = self.run_pages(v);
                let name = v["number"].as_str().unwrap_or(&a.run);
                let words = cleaning_words(name, v["page"].as_str().unwrap_or_default());
                return said(v, words).map(Into::into);
            }
            Err(m) => return failed(m).map(Into::into),
        };
        self.ask_person(waiting, context, &agent, Kind::CleanUp)
            .await
    }

    #[tool(
        description = "Ask to file a run in a project, by the project's key from list_projects, to move it to another project, or, with no project, to take it out of one. Its number never changes. elrio asks the person to confirm in a prompt from this app, because a project will decide who can see the run; an app that cannot show one gets the command the person runs to approve it. Filing a run where it already is asks nobody.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn file_run(
        &self,
        Parameters(a): Parameters<FileArgs>,
        context: RequestContext<RoleServer>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
    ) -> Result<CallToolResponse, ErrorData> {
        let agent = agent_name(&context);
        if let (Some(request), Some(responses)) = (state, responses) {
            let yes = responses
                .get(PROMPT)
                .is_some_and(|r| r["action"] == "accept");
            return self
                .reply(&request, yes, &agent, Kind::File)
                .await
                .map(Into::into);
        }
        let mut body = json!({ "by": { "type": "agent", "name": agent } });
        if let Some(p) = &a.project {
            body["project"] = json!(p);
        }
        let req = self
            .http
            .post(format!("{}/api/v1/runs/{}/project", self.api, a.run))
            .json(&body);
        let waiting = match self.send(req).await {
            Ok(v) if v.get("request").is_some() => v,
            Ok(v) => {
                // Nobody was asked, so nothing changed.
                let v = self.run_pages(v);
                let name = v["number"].as_str().unwrap_or(&a.run).to_owned();
                let words = match v["project"].as_str() {
                    Some(p) => format!("{name} is already in project {p}; nothing changed."),
                    None => format!("{name} is already in no project; nothing changed."),
                };
                return said(v, words).map(Into::into);
            }
            Err(m) => return failed(m).map(Into::into),
        };
        self.ask_person(waiting, context, &agent, Kind::File).await
    }

    #[tool(
        description = "Add an analysis, such as \"Batch 3 quantification\", optionally in a project by its key. It gets the next number. The rules let an agent do this without asking; the history names the agent.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn add_analysis(
        &self,
        Parameters(a): Parameters<NewAnalysisArgs>,
        context: RequestContext<RoleServer>,
    ) -> Answer {
        let mut body =
            json!({ "name": a.name, "by": { "type": "agent", "name": agent_name(&context) } });
        if let Some(p) = a.project {
            body["project"] = json!(p);
        }
        let req = self
            .http
            .post(format!("{}/api/v1/analyses", self.api))
            .json(&body);
        Self::answer(
            self.send(req).await.map(|v| self.analysis_pages(v)),
            "analysis",
        )
    }

    #[tool(
        description = "Rename an analysis; its number stays. The rules let an agent do this without asking; the history names the agent.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn rename_analysis(
        &self,
        Parameters(a): Parameters<RenameAnalysisArgs>,
        context: RequestContext<RoleServer>,
    ) -> Answer {
        let body =
            json!({ "name": a.name, "by": { "type": "agent", "name": agent_name(&context) } });
        let req = self
            .http
            .post(format!("{}/api/v1/analyses/{}/name", self.api, a.analysis))
            .json(&body);
        Self::answer(
            self.send(req).await.map(|v| self.analysis_pages(v)),
            "analysis",
        )
    }

    #[tool(
        description = "Put a run in an analysis by its number, move it to another, or, with no analysis, take it out; its number never changes, and a run in an analysis is in the analysis's project. Allowed without asking while the run's project stays the same; otherwise elrio asks the person in a prompt from this app, or gives the command they run to approve it.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn file_run_in_analysis(
        &self,
        Parameters(a): Parameters<RunInAnalysisArgs>,
        context: RequestContext<RoleServer>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
    ) -> Result<CallToolResponse, ErrorData> {
        let agent = agent_name(&context);
        if let (Some(request), Some(responses)) = (state, responses) {
            let yes = responses
                .get(PROMPT)
                .is_some_and(|r| r["action"] == "accept");
            return self
                .reply(&request, yes, &agent, Kind::FileInAnalysis)
                .await
                .map(Into::into);
        }
        let mut body = json!({ "by": { "type": "agent", "name": agent } });
        if let Some(n) = a.analysis {
            body["analysis"] = json!(n);
        }
        let req = self
            .http
            .post(format!("{}/api/v1/runs/{}/analysis", self.api, a.run))
            .json(&body);
        let waiting = match self.send(req).await {
            Ok(v) if v.get("request").is_some() => v,
            other => return Self::answer(other.map(|v| self.run_pages(v)), "run").map(Into::into),
        };
        self.ask_person(waiting, context, &agent, Kind::FileInAnalysis)
            .await
    }

    #[tool(
        description = "Ask to file an analysis, and so all its runs, in a project by its key, to move it to another, or, with no project, to take it out. elrio asks the person to confirm in a prompt from this app, because a project will decide who can see the runs; an app that cannot show one gets the command the person runs to approve it.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn file_analysis(
        &self,
        Parameters(a): Parameters<FileAnalysisArgs>,
        context: RequestContext<RoleServer>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
    ) -> Result<CallToolResponse, ErrorData> {
        let agent = agent_name(&context);
        if let (Some(request), Some(responses)) = (state, responses) {
            let yes = responses
                .get(PROMPT)
                .is_some_and(|r| r["action"] == "accept");
            return self
                .reply(&request, yes, &agent, Kind::FileAnalysis)
                .await
                .map(Into::into);
        }
        let mut body = json!({ "by": { "type": "agent", "name": agent } });
        if let Some(p) = &a.project {
            body["project"] = json!(p);
        }
        let req = self
            .http
            .post(format!(
                "{}/api/v1/analyses/{}/project",
                self.api, a.analysis
            ))
            .json(&body);
        let waiting = match self.send(req).await {
            Ok(v) if v.get("request").is_some() => v,
            other => {
                return Self::answer(other.map(|v| self.analysis_pages(v)), "analysis")
                    .map(Into::into);
            }
        };
        self.ask_person(waiting, context, &agent, Kind::FileAnalysis)
            .await
    }
}

/// What a waiting request does on yes, for the words the agent is given.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Start,
    Stop,
    CleanUp,
    File,
    FileInAnalysis,
    FileAnalysis,
}

/// The agent's app's name, as it introduced itself.
fn agent_name(context: &RequestContext<RoleServer>) -> String {
    context
        .client_info()
        .map(|i| i.name)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "an unnamed MCP client".to_owned())
}

impl Elrio {
    /// Asks the person, in a prompt from the agent's app, to agree to a
    /// waiting request; an app that cannot show one gets the command to run.
    async fn ask_person(
        &self,
        waiting: Value,
        context: RequestContext<RoleServer>,
        agent: &str,
        kind: Kind,
    ) -> Result<CallToolResponse, ErrorData> {
        let request = waiting["request"].as_str().unwrap_or_default().to_owned();
        // A server with logins takes approval only from a logged-in person,
        // on its Requests page, never from this app's prompt.
        if let Some(at) = waiting["approve_at"].as_str() {
            let page = self.page(at);
            let words = match kind {
                Kind::Start => format!(
                    "This run waits for a person. Ask them to approve it on elrio's Requests page, {}, then follow run {} with get_run.",
                    page.as_str().unwrap_or_default(),
                    waiting["run_id"].as_str().unwrap_or_default(),
                ),
                Kind::Stop => format!(
                    "The run goes on until a person agrees to stop it. Ask them to approve that now on elrio's Requests page, {}.",
                    page.as_str().unwrap_or_default(),
                ),
                Kind::CleanUp => format!(
                    "Nothing is deleted until a person agrees. Ask them to approve it on elrio's Requests page, {}.",
                    page.as_str().unwrap_or_default(),
                ),
                Kind::File | Kind::FileInAnalysis | Kind::FileAnalysis => format!(
                    "This filing waits for a person. Ask them to approve it on elrio's Requests page, {}.",
                    page.as_str().unwrap_or_default(),
                ),
            };
            let mut waiting = waiting;
            waiting["page"] = page;
            return said(waiting, words).map(Into::into);
        }
        let can_prompt = context
            .client_capabilities()
            .and_then(|c| c.elicitation)
            .is_some_and(|e| e.form.is_some() || e.url.is_none());
        if !can_prompt {
            let words = match kind {
                Kind::Start => format!(
                    "This run waits for a person, and this app cannot show elrio's prompt. Ask the person to run `{}` in their terminal, then follow run {} with get_run.",
                    waiting["approve_with"].as_str().unwrap_or_default(),
                    waiting["run_id"].as_str().unwrap_or_default(),
                ),
                Kind::Stop => format!(
                    "The run goes on until a person agrees to stop it, and this app cannot show elrio's prompt. Ask the person to run `{}` in their terminal now.",
                    waiting["approve_with"].as_str().unwrap_or_default(),
                ),
                Kind::CleanUp => format!(
                    "Nothing is deleted until a person agrees, and this app cannot show elrio's prompt. Ask the person to run `{}` in their terminal.",
                    waiting["approve_with"].as_str().unwrap_or_default(),
                ),
                Kind::File | Kind::FileInAnalysis | Kind::FileAnalysis => format!(
                    "This filing waits for a person, and this app cannot show elrio's prompt. Ask the person to run `{}` in their terminal.",
                    waiting["approve_with"].as_str().unwrap_or_default(),
                ),
            };
            return said(waiting, words).map(Into::into);
        }
        let prompt = ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: waiting["summary"].as_str().unwrap_or_default().to_owned(),
            requested_schema: ElicitationSchema::new(BTreeMap::new()),
        };
        let newest = context
            .protocol_version()
            .is_some_and(|v| v >= ProtocolVersion::V_2026_07_28);
        if newest {
            let asks = BTreeMap::from([(
                PROMPT.to_owned(),
                InputRequest::Elicitation(ElicitRequest::new(prompt)),
            )]);
            return Ok(InputRequiredResult::new(Some(asks), Some(request)).into());
        }
        let yes = match context.peer.create_elicitation(prompt).await {
            Ok(r) => r.action == ElicitationAction::Accept,
            Err(e) => {
                return failed(format!(
                    "the app could not show elrio's prompt ({e}). Ask the person to run `elrio approve {request}` in their terminal."
                ))
                .map(Into::into);
            }
        };
        self.reply(&request, yes, agent, kind).await.map(Into::into)
    }

    /// Sends the app's answer to a waiting request.
    async fn reply(&self, request: &str, yes: bool, app: &str, kind: Kind) -> Answer {
        let body = json!({ "approved": yes, "by": { "type": "prompt", "app": app } });
        let req = self
            .http
            .post(format!("{}/api/v1/requests/{request}/answer", self.api))
            .json(&body);
        match (self.send(req).await, kind) {
            (Ok(v), Kind::Start) if yes => {
                let v = self.run_pages(v);
                let words = match v["starting"] == true {
                    true => format!("The person agreed in the prompt. {}", starting_words(&v)),
                    false => format!(
                        "The person agreed in the prompt. Run {} has started; follow it with get_run, or give the person its page, {}.",
                        v["run_id"].as_str().unwrap_or_default(),
                        v["page"].as_str().unwrap_or_default()
                    ),
                };
                said(v, words)
            }
            (Ok(v), Kind::Stop) if yes => {
                let run = v["run_id"].as_str().unwrap_or_default();
                // One that had not started has no view, and never will.
                let view = self.get(&format!("/api/v1/runs/{run}")).await;
                let number = view
                    .ok()
                    .and_then(|v| v["number"].as_str().map(str::to_owned));
                let v = self.run_pages(v);
                let words = stopping_words(&v, number.as_deref());
                said(v, format!("The person agreed in the prompt. {words}"))
            }
            (Ok(v), Kind::CleanUp) if yes => {
                let run = v["run_id"].as_str().unwrap_or_default();
                let view = match self.get(&format!("/api/v1/runs/{run}")).await {
                    Ok(view) => self.run_pages(view),
                    Err(m) => return failed(m),
                };
                let name = view["number"].as_str().unwrap_or(run);
                let words = cleaning_words(name, view["page"].as_str().unwrap_or_default());
                said(v, format!("The person agreed in the prompt. {words}"))
            }
            (Ok(v), Kind::File) if yes => {
                let run = v["run_id"].as_str().unwrap_or_default();
                let view = match self.get(&format!("/api/v1/runs/{run}")).await {
                    Ok(view) => self.run_pages(view),
                    Err(m) => return failed(m),
                };
                let name = view["number"].as_str().unwrap_or(run);
                let words = match v["project"].as_str() {
                    Some(p) => format!(
                        "The person agreed in the prompt. {name} is now in project {p}; its page is {}.",
                        view["page"].as_str().unwrap_or_default()
                    ),
                    None => format!(
                        "The person agreed in the prompt. {name} is now in no project; its page is {}.",
                        view["page"].as_str().unwrap_or_default()
                    ),
                };
                said(v, words)
            }
            (Ok(v), Kind::FileInAnalysis) if yes => {
                let run = v["run_id"].as_str().unwrap_or_default();
                let view = match self.get(&format!("/api/v1/runs/{run}")).await {
                    Ok(view) => self.run_pages(view),
                    Err(m) => return failed(m),
                };
                let name = view["number"].as_str().unwrap_or(run);
                let project = v["project"]
                    .as_str()
                    .map_or_else(|| "no project".to_owned(), |p| format!("project {p}"));
                let words = match v["analysis"].as_u64() {
                    Some(a) => format!(
                        "The person agreed in the prompt. {name} is now in analysis {a}, and so in {project}; its page is {}.",
                        view["page"].as_str().unwrap_or_default()
                    ),
                    None => format!(
                        "The person agreed in the prompt. {name} is now in no analysis; its page is {}.",
                        view["page"].as_str().unwrap_or_default()
                    ),
                };
                said(v, words)
            }
            (Ok(v), Kind::FileAnalysis) if yes => {
                let n = v["analysis"].as_u64().unwrap_or_default();
                let project = v["project"]
                    .as_str()
                    .map_or_else(|| "no project".to_owned(), |p| format!("project {p}"));
                let words = format!(
                    "The person agreed in the prompt. Analysis {n} is now in {project}, with its runs; its page is {}.",
                    self.page(&format!("/analyses/{n}"))
                        .as_str()
                        .unwrap_or_default()
                );
                said(v, words)
            }
            (Ok(v), kind) => {
                let what = match kind {
                    Kind::Start => "started",
                    Kind::Stop => "stopped",
                    Kind::CleanUp => "deleted",
                    Kind::File | Kind::FileInAnalysis | Kind::FileAnalysis => "filed",
                };
                said(
                    v,
                    format!("The person said no in the prompt, so nothing was {what}."),
                )
            }
            (Err(m), _) => failed(m),
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Elrio {
    /// Each tool, with a note for the person in its key's last 5 days.
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, ErrorData> {
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let mut answer = self.tool_router.call(tcc).await?;
        if let (rmcp::model::CallToolResponse::Complete(r), Some(note)) =
            (&mut answer, self.key_note())
        {
            r.content.push(ContentBlock::text(note));
        }
        Ok(answer)
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("elrio", core_types::VERSION))
            .with_instructions(INSTRUCTIONS)
    }
}

/// Serves MCP on standard input and output until the client closes them.
/// On a server with logins, the agent's key comes from `ELRIO_KEY`, never
/// the command line, where other users of the machine could read it.
pub async fn serve(cli: &crate::Cli, api: Option<&str>, agent: Option<&str>) -> Result<ExitCode> {
    let address = api.map_or_else(crate::local::address, str::to_owned);
    // ELRIO_KEY first; otherwise the key `elrio login --agent` saved.
    let given = std::env::var("ELRIO_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty());
    let (key, front) = match given {
        Some(k) => (Some(k), None),
        None => {
            crate::login::saved(&address, agent).map_or((None, None), |s| (Some(s.key), s.front))
        }
    };
    // Never another agent's key, which would put its name in the history.
    if let (Some(a), None) = (agent, &key) {
        anyhow::bail!(
            "{a} has no key for {address} on this computer: run elrio login {address} --agent {a}"
        );
    }
    let mut elrio = Elrio::new(&address, key.as_deref(), front);
    if api.is_none() && key.is_none() {
        elrio.local = Some(std::sync::Arc::new(Local {
            cli: cli.clone(),
            up: tokio::sync::Mutex::new(false),
        }));
    }
    let running = elrio
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| anyhow::anyhow!("MCP start: {e}"))?;
    running
        .waiting()
        .await
        .map_err(|e| anyhow::anyhow!("MCP: {e}"))?;
    Ok(ExitCode::SUCCESS)
}

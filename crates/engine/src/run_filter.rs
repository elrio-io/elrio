//! Which runs to list, and in what order, as SQL over the history
//! (ARCHITECTURE.md §15). A page holds only some of the runs, so what it
//! shows is chosen here, and never in the page.

use std::collections::BTreeMap;

use core_types::ids::RunId;
use core_types::project::{AnalysisNumber, ProjectKey, RunNumber};
use core_types::reuse::Actor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_postgres::types::ToSql;

use crate::view::RunState;

/// Which runs to list, and in what order. Everything given must hold; of a
/// list of values, one must, and an empty list asks for nothing.
#[derive(Debug, Clone, Default)]
pub struct RunFilter {
    /// Only these runs, such as those ticked on a page.
    pub runs: Vec<RunId>,
    pub projects: Vec<ProjectKey>,
    /// Runs in no project, besides those in `projects`.
    pub no_project: bool,
    pub analysis: Option<AnalysisNumber>,
    /// On a server with logins, the only projects whose runs the caller
    /// sees, besides runs in no project; `None` sees every project.
    pub seen: Option<Vec<ProjectKey>>,
    /// Only runs that stand at one of these now.
    pub states: Vec<RunState>,
    /// Only runs of the pipelines with these names.
    pub pipelines: Vec<String>,
    /// Only runs of these versions of a pipeline; [`DRAFT`] for files that
    /// were no version.
    pub versions: Vec<String>,
    pub sign_offs: Vec<SignOff>,
    /// Only runs that one of these started: a [`RunStarter::key`].
    pub started_by: Vec<String>,
    /// Only runs that started at this time or later, in milliseconds since
    /// the Unix epoch.
    pub started_from: Option<i64>,
    /// Only runs that started before this time.
    pub started_until: Option<i64>,
    /// Only runs with this in their name, title or run id, in any case.
    pub search: Option<String>,
    pub order: RunOrder,
    /// How many of the first runs to leave out, for a page further on.
    pub skip: i64,
}

/// The version that a run of files outside the catalogue is listed under.
pub const DRAFT: &str = "draft";

/// What a person said of a run's results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignOff {
    Accepted,
    Rejected,
    Superseded,
    /// Nobody signed it off, or its verdict was cleared.
    None,
}

impl SignOff {
    fn name(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Superseded => "superseded",
            Self::None => "none",
        }
    }
}

/// What a list of runs is ordered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunColumn {
    /// Its number, such as `RNASEQ-14`: by pipeline, and then by number.
    Name,
    Title,
    Pipeline,
    Project,
    Analysis,
    State,
    /// The name of whoever started it.
    StartedBy,
    Started,
    Ended,
    /// How long it took, or has taken so far. How long a lost run took is
    /// not known.
    Took,
}

/// The order of a list of runs. Runs that have nothing in the column, such as
/// no title, come last either way, and of runs that have the same, the newest
/// comes first. As a word it is the column, with a `-` before it for the
/// largest or newest first, such as `-took`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunOrder {
    pub by: RunColumn,
    pub down: bool,
}

impl Default for RunOrder {
    fn default() -> Self {
        Self {
            by: RunColumn::Started,
            down: true,
        }
    }
}

/// What a list of runs can be narrowed to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunChoices {
    /// The pipelines that were run, by name.
    pub pipelines: Vec<RunPipeline>,
    pub started_by: Vec<RunStarter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunPipeline {
    pub name: String,
    /// The versions that were run, the one run last first; `draft` for files
    /// that were not a version in the catalogue.
    pub versions: Vec<RunVersion>,
}

/// A version that was run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunVersion {
    pub version: String,
    /// How many runs it has had.
    pub runs: i64,
    /// When the last of them started, in milliseconds since the Unix epoch.
    pub last_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunStarter {
    /// What to ask the list of runs for, such as `account:2`.
    pub key: String,
    /// Who it is. An agent stands for whoever it acted for.
    pub actor: Actor,
}

/// Where runs are filed: how many are in each analysis, in each project
/// outside its analyses, and in neither, and which were accepted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunPlaces {
    /// Only places with a run in them, the one a run started in last first.
    pub places: Vec<RunPlace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunPlace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<AnalysisNumber>,
    pub runs: i64,
    /// How many of them are running now.
    pub running: i64,
    /// When the last of them started, in milliseconds since the Unix epoch.
    pub last_ms: i64,
    /// Those accepted now, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepted: Vec<NamedRun>,
}

/// A run, by its number where it has one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NamedRun {
    pub run_id: RunId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<RunNumber>,
}

/// How many runs a filter names, by each thing that they can be narrowed by.
/// Each is counted as if nothing were asked of that thing itself, so that it
/// says how many runs another choice would give.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunTally {
    pub states: BTreeMap<String, i64>,
    pub sign_offs: BTreeMap<String, i64>,
    /// By project key, and `-` for runs in none.
    pub projects: BTreeMap<String, i64>,
    /// Whatever version is asked for too: a version is of a pipeline.
    pub pipelines: BTreeMap<String, i64>,
    /// Empty when no pipeline is asked for.
    pub versions: BTreeMap<String, i64>,
    pub started_by: BTreeMap<String, i64>,
}

impl RunTally {
    /// Adds a row of [`RunFilter::count`].
    pub(crate) fn add(&mut self, of: &str, value: String, runs: i64) {
        let counts = match of {
            "state" => &mut self.states,
            "sign_off" => &mut self.sign_offs,
            "project" => &mut self.projects,
            "pipeline" => &mut self.pipelines,
            "version" => &mut self.versions,
            _ => &mut self.started_by,
        };
        counts.insert(value, runs);
    }
}

/// What was said last of each run that was signed off.
const SIGNED: &str = "\
    (SELECT DISTINCT ON (run_id) run_id, payload->'verdict'->>'type' AS said \
      FROM elrio_events WHERE kind = 'run_signed_off' ORDER BY run_id, seq DESC)";

/// What people said of a run, as a [`SignOff`]'s name; reads the join `v`.
const SAID: &str = "COALESCE(NULLIF(v.said, 'cleared'), 'none')";

/// Each run's title now.
const TITLES: &str = " LEFT JOIN (SELECT DISTINCT ON (run_id) run_id, payload->>'title' AS title \
    FROM elrio_events WHERE kind = 'run_titled' ORDER BY run_id, seq DESC) t ON t.run_id = s.run_id";

/// Each run's number now, as people read it (`name`), and as text that sorts
/// by number (`place`).
const NAMES: &str = " LEFT JOIN (SELECT DISTINCT ON (run_id) run_id, \
      pipeline || '-' || CASE kind WHEN 'run' THEN '' ELSE upper(kind) || '-' END || number AS name, \
      pipeline || ' ' || CASE kind WHEN 'run' THEN '' ELSE kind END || ' ' || lpad(number::text, 19, '0') AS place \
    FROM elrio_run_numbers ORDER BY run_id, seq DESC) n ON n.run_id = s.run_id";

/// How each run ended, whether it was recorded as lost, and when its
/// orchestrator was last seen: what [`state`] reads.
const STATE_JOINS: &str = "\
    LEFT JOIN (SELECT DISTINCT ON (run_id) run_id, ts_ms, payload->>'status' AS status \
      FROM elrio_events WHERE kind = 'run_finished' ORDER BY run_id, seq DESC) f \
      ON f.run_id = s.run_id \
    LEFT JOIN (SELECT DISTINCT run_id FROM elrio_events WHERE kind = 'run_lost') l \
      ON l.run_id = s.run_id \
    LEFT JOIN elrio_runs r ON r.run_id = s.run_id";

/// Where the run that started with entry `s` stands, as `RunFold::settle`
/// says it in Rust. `lost_after` is the parameter for how many seconds of
/// silence mean that its orchestrator is gone.
fn state(lost_after: &str) -> String {
    format!(
        "CASE WHEN f.status IS NOT NULL THEN f.status \
         WHEN l.run_id IS NOT NULL OR r.last_seen IS NULL THEN 'lost' \
         WHEN extract(epoch FROM now() - r.last_seen)::float8 > {lost_after}::float8 THEN \
           CASE WHEN extract(epoch FROM now() - r.last_seen)::float8 <= r.held_for_s \
           THEN 'interrupted' ELSE 'lost' END \
         ELSE 'running' END"
    )
}

/// The pipeline's name and version, as a run's row shows them.
const PIPELINE: &str = "COALESCE(s.payload->'pipeline_version'->>'name', s.payload->>'pipeline')";
const VERSION: &str = "CASE WHEN s.payload->'pipeline_version'->>'name' IS NULL THEN 'draft' \
     ELSE COALESCE(s.payload->'pipeline_version'->>'version', 'draft') END";

/// Who started the run, as one word that an address can hold.
const STARTER: &str = "CASE s.payload->'started_by'->>'type' \
     WHEN 'agent' THEN 'agent:' || (s.payload->'started_by'->>'name') \
     WHEN 'account' THEN 'account:' || (s.payload->'started_by'->>'account') \
     WHEN 'prompt' THEN 'prompt:' || (s.payload->'started_by'->>'app') \
     ELSE s.payload->'started_by'->>'type' END";

/// Stands for no project, where a project's key would.
pub const NO_PROJECT: &str = "-";

/// A run's value of one of the [`FACETS`].
fn value_of(facet: &str, state: &str) -> String {
    match facet {
        "state" => state.to_owned(),
        "sign_off" => SAID.to_owned(),
        "project" => format!("COALESCE(p.project, '{NO_PROJECT}')"),
        "pipeline" => PIPELINE.to_owned(),
        "version" => format!("({VERSION})"),
        _ => format!("({STARTER})"),
    }
}

/// What a run is ordered by in a column; nothing where it has nothing there.
fn ordered_by(column: RunColumn, state: &str) -> String {
    match column {
        // By the characters' codes, so that the padding of the number counts
        // whatever language the database sorts in.
        RunColumn::Name => "n.place COLLATE \"C\"".to_owned(),
        RunColumn::Title => "NULLIF(lower(t.title), '')".to_owned(),
        RunColumn::Pipeline => format!("lower({PIPELINE})"),
        RunColumn::Project => "lower(project.name)".to_owned(),
        RunColumn::Analysis => "lower(analysis.name)".to_owned(),
        RunColumn::State => state.to_owned(),
        RunColumn::StartedBy => "lower(COALESCE(account.name, s.payload->'started_by'->>'name', \
             s.payload->'started_by'->>'app', s.payload->'started_by'->>'type'))"
            .to_owned(),
        RunColumn::Started => "s.ts_ms".to_owned(),
        RunColumn::Ended => "f.ts_ms".to_owned(),
        RunColumn::Took => format!(
            "CASE {state} WHEN 'lost' THEN NULL \
               WHEN 'running' THEN {now} WHEN 'interrupted' THEN {now} \
               ELSE f.ts_ms END - s.ts_ms",
            now = "(extract(epoch FROM now()) * 1000)::bigint"
        ),
    }
}

/// The starts of runs, for a query that asks each of them several things. The
/// parts are taken out in one go, because PostgreSQL would otherwise unpack
/// the whole event for each: with 200 files a run, that is most of the time.
const STARTS: &str = "(SELECT e.seq, e.run_id, e.ts_ms, e.kind, jsonb_build_object( \
     'pipeline_version', x.pipeline_version, 'pipeline', x.pipeline, 'started_by', x.started_by) AS payload \
     FROM elrio_events e, jsonb_to_record(e.payload) \
     AS x(pipeline_version jsonb, pipeline text, started_by jsonb) WHERE e.kind = 'run_started') s";

type Value = Box<dyn ToSql + Sync + Send>;

/// A query with its parameters, numbered as they are added.
#[derive(Default)]
pub(crate) struct Query {
    pub sql: String,
    values: Vec<Value>,
}

impl Query {
    pub fn values(&self) -> Vec<&(dyn ToSql + Sync)> {
        self.values
            .iter()
            .map(|v| v.as_ref() as &(dyn ToSql + Sync))
            .collect()
    }

    /// The name of a parameter with this value, such as `$2`.
    fn value(&mut self, v: impl ToSql + Sync + Send + 'static) -> String {
        self.values.push(Box::new(v));
        format!("${}", self.values.len())
    }
}

/// The tables that a query reads besides the starts of runs. Each costs a
/// look at every run, so only those that the query needs are joined.
#[derive(Default)]
struct Joins {
    states: bool,
    signed: bool,
    titles: bool,
    names: bool,
    /// The names of projects, of analyses and of accounts.
    called: bool,
}

impl Joins {
    fn sql(&self) -> String {
        let mut sql = String::from("LEFT JOIN elrio_run_places p ON p.run_id = s.run_id");
        if self.states {
            sql.push(' ');
            sql.push_str(STATE_JOINS);
        }
        if self.signed {
            sql.push_str(&format!(" LEFT JOIN {SIGNED} v ON v.run_id = s.run_id"));
        }
        if self.titles {
            sql.push_str(TITLES);
        }
        if self.names {
            sql.push_str(NAMES);
        }
        if self.called {
            sql.push_str(
                " LEFT JOIN elrio_projects project ON project.key = p.project \
                 LEFT JOIN elrio_analyses analysis ON analysis.number = p.analysis \
                 LEFT JOIN elrio_accounts account ON s.payload->'started_by'->>'type' = 'account' \
                   AND account.number = (s.payload->'started_by'->>'account')::bigint",
            );
        }
        sql
    }
}

/// The things a list of runs is narrowed by with a list of values.
const FACETS: [&str; 6] = [
    "state", "sign_off", "project", "pipeline", "version", "starter",
];

impl RunFilter {
    /// What must hold but for the [`FACETS`].
    fn conditions(&self, q: &mut Query, joins: &mut Joins) -> String {
        let mut all = vec!["s.kind = 'run_started'".to_owned()];
        if !self.runs.is_empty() {
            let runs: Vec<String> = self.runs.iter().map(ToString::to_string).collect();
            all.push(format!("s.run_id = ANY({})", q.value(runs)));
        }
        if let Some(n) = self.analysis {
            let n = q.value(crate::analyses::number_i64(n));
            all.push(format!("p.analysis = {n}"));
        }
        if let Some(seen) = &self.seen {
            let seen: Vec<String> = seen.iter().map(|k| k.as_str().to_owned()).collect();
            let seen = q.value(seen);
            all.push(format!("(p.project IS NULL OR p.project = ANY({seen}))"));
        }
        if let Some(from) = self.started_from {
            all.push(format!("s.ts_ms >= {}", q.value(from)));
        }
        if let Some(until) = self.started_until {
            all.push(format!("s.ts_ms < {}", q.value(until)));
        }
        if let Some(text) = self.search.as_deref().map(str::trim)
            && !text.is_empty()
        {
            joins.titles = true;
            joins.names = true;
            let text = q.value(text.to_owned());
            // `strpos` and not LIKE: a `_` in a title is only a `_`.
            all.push(format!(
                "strpos(lower(concat_ws(E'\\n', n.name, t.title, s.run_id)), lower({text}::text)) > 0"
            ));
        }
        all.join(" AND ")
    }

    /// The values asked for of one of the [`FACETS`]; none for any.
    fn asked(&self, facet: &str) -> Vec<String> {
        match facet {
            "state" => self.states.iter().map(|s| s.name().to_owned()).collect(),
            "sign_off" => self.sign_offs.iter().map(|s| s.name().to_owned()).collect(),
            "project" => {
                let none = self.no_project.then(|| NO_PROJECT.to_owned());
                let keys = self.projects.iter().map(|k| k.as_str().to_owned());
                keys.chain(none).collect()
            }
            "pipeline" => self.pipelines.clone(),
            "version" => self.versions.clone(),
            _ => self.started_by.clone(),
        }
    }

    /// Everything that must hold, after `FROM elrio_events s`.
    fn all_conditions(&self, q: &mut Query, mut joins: Joins, state: &str) -> String {
        let mut all = self.conditions(q, &mut joins);
        for facet in FACETS {
            let asked = self.asked(facet);
            if asked.is_empty() {
                continue;
            }
            joins.states |= facet == "state";
            joins.signed |= facet == "sign_off";
            let asked = q.value(asked);
            all.push_str(&format!(" AND {} = ANY({asked})", value_of(facet, state)));
        }
        format!("{} WHERE {all}", joins.sql())
    }

    /// The ids of at most `limit` runs, in order, after `before` when it is
    /// given.
    pub(crate) fn list(&self, before: Option<RunId>, limit: i64, lost_after: Option<f64>) -> Query {
        let mut q = Query::default();
        // How long a silence means that a run is lost; used only by some.
        let state = match self.states.is_empty()
            && !matches!(self.order.by, RunColumn::State | RunColumn::Took)
        {
            true => String::new(),
            false => state(&q.value(lost_after)),
        };
        let RunOrder { by, down } = self.order;
        let joins = || Joins {
            states: matches!(by, RunColumn::State | RunColumn::Took | RunColumn::Ended),
            titles: by == RunColumn::Title,
            names: by == RunColumn::Name,
            called: matches!(
                by,
                RunColumn::Project | RunColumn::Analysis | RunColumn::StartedBy
            ),
            signed: false,
        };
        let from = self.all_conditions(&mut q, joins(), &state);
        let (way, beyond) = if down { ("DESC", "<") } else { ("ASC", ">") };
        let page = |q: &mut Query| {
            let skip = q.value(self.skip.max(0));
            format!("LIMIT {} OFFSET {skip}", q.value(limit))
        };
        if by == RunColumn::Started {
            // The history is in this order already, so nothing is sorted.
            let mut more = String::new();
            if let Some(before) = before {
                let run = q.value(before.to_string());
                more = format!(
                    " AND s.seq {beyond} (SELECT seq FROM elrio_events \
                       WHERE run_id = {run} AND kind = 'run_started' ORDER BY seq LIMIT 1)"
                );
            }
            let page = page(&mut q);
            q.sql = format!(
                "SELECT s.run_id FROM elrio_events s {from}{more} ORDER BY s.seq {way} {page}"
            );
            return q;
        }
        let value = ordered_by(by, &state);
        let mut sql = format!(
            "SELECT x.run_id FROM (SELECT s.run_id, s.seq, {value} AS v FROM elrio_events s {from}) x"
        );
        if let Some(before) = before {
            // `now()` is one moment for the whole statement, so runs under
            // way keep their places beside the one the page ended at.
            let run = q.value(before.to_string());
            sql.push_str(&format!(
                ", (SELECT s.seq, {value} AS v FROM elrio_events s {} \
                   WHERE s.run_id = {run} AND s.kind = 'run_started' ORDER BY s.seq LIMIT 1) last \
                 WHERE (x.v IS NULL AND last.v IS NOT NULL) OR ((x.v IS NULL) = (last.v IS NULL) \
                   AND (x.v {beyond} last.v OR (x.v IS NOT DISTINCT FROM last.v AND x.seq < last.seq)))",
                joins().sql()
            ));
        }
        let page = page(&mut q);
        q.sql = format!("{sql} ORDER BY (x.v IS NULL), x.v {way}, x.seq DESC {page}");
        q
    }

    /// How many runs there are, as rows of a [`RunTally`]: what is counted,
    /// its value, and how many runs have it.
    pub(crate) fn count(&self, lost_after: Option<f64>) -> Query {
        let mut q = Query::default();
        let state = state(&q.value(lost_after));
        let mut joins = Joins {
            states: true,
            signed: true,
            ..Joins::default()
        };
        let all = self.conditions(&mut q, &mut joins);
        let mut columns = Vec::new();
        for facet in FACETS {
            let value = value_of(facet, &state);
            let asked = self.asked(facet);
            let is = match asked.is_empty() {
                true => "true".to_owned(),
                false => format!("{value} = ANY({})", q.value(asked)),
            };
            columns.push(format!("{value} AS {facet}, {is} AS is_{facet}"));
        }
        let counts: Vec<String> = FACETS
            .into_iter()
            .filter(|f| *f != "version" || !self.pipelines.is_empty())
            .map(|facet| {
                let others: Vec<String> = FACETS
                    .into_iter()
                    .filter(|f| *f != facet && (facet, *f) != ("pipeline", "version"))
                    .map(|f| format!("is_{f}"))
                    .collect();
                format!(
                    "SELECT '{facet}', {facet}, count(*) FROM runs \
                     WHERE {facet} IS NOT NULL AND {} GROUP BY 2",
                    others.join(" AND ")
                )
            })
            .collect();
        q.sql = format!(
            "WITH runs AS MATERIALIZED (SELECT {} FROM {STARTS} {} WHERE {all}) {}",
            columns.join(", "),
            joins.sql(),
            counts.join(" UNION ALL ")
        );
        q
    }

    /// [`Self::all_conditions`] for a query that needs no state itself.
    fn narrowed(&self, q: &mut Query, lost_after: Option<f64>) -> String {
        let state = match self.states.is_empty() {
            true => String::new(),
            false => state(&q.value(lost_after)),
        };
        self.all_conditions(q, Joins::default(), &state)
    }

    /// The pipelines and versions that were run: name, version, how many
    /// times, and when last.
    pub(crate) fn pipelines(&self, lost_after: Option<f64>) -> Query {
        let mut q = Query::default();
        let from = self.narrowed(&mut q, lost_after);
        q.sql = format!(
            "SELECT {PIPELINE}, {VERSION}, count(*), max(s.ts_ms) FROM {STARTS} {from} AND {PIPELINE} IS NOT NULL \
             GROUP BY 1, 2 ORDER BY 1, max(s.seq) DESC"
        );
        q
    }

    /// Where the runs are filed: project, analysis, how many, how many are
    /// running, when the last started, and which are accepted.
    pub(crate) fn places(&self, lost_after: Option<f64>) -> Query {
        let mut q = Query::default();
        let state = state(&q.value(lost_after));
        let joins = Joins {
            states: true,
            ..Joins::default()
        };
        let from = self.all_conditions(&mut q, joins, &state);
        q.sql = format!(
            "SELECT p.project, p.analysis, count(*), count(*) FILTER (WHERE {state} = 'running'), max(s.ts_ms), \
               COALESCE(array_agg(s.run_id ORDER BY s.seq DESC) FILTER (WHERE g.said = 'accepted'), '{{}}') \
             FROM elrio_events s LEFT JOIN {SIGNED} g ON g.run_id = s.run_id {from} \
             GROUP BY 1, 2 ORDER BY max(s.seq) DESC"
        );
        q
    }

    /// Who started runs: key and actor.
    pub(crate) fn starters(&self, lost_after: Option<f64>) -> Query {
        let mut q = Query::default();
        let from = self.narrowed(&mut q, lost_after);
        q.sql = format!(
            "SELECT DISTINCT {STARTER}, (s.payload->'started_by') - 'for_account' \
             FROM {STARTS} {from} AND {STARTER} IS NOT NULL ORDER BY 1"
        );
        q
    }
}

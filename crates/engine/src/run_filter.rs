//! Which runs to list, and in what order, as SQL over the history
//! (ARCHITECTURE.md §15). A page holds only some of the runs, so what it
//! shows is chosen here, and never in the page.

use core_types::ids::RunId;
use core_types::project::{AnalysisNumber, ProjectKey, RunNumber};
use core_types::reuse::Actor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_postgres::types::ToSql;

use crate::view::RunState;

/// Which runs to list, and in what order. Everything given must hold.
#[derive(Debug, Clone, Default)]
pub struct RunFilter {
    pub project: Option<ProjectKey>,
    /// Only runs in no project.
    pub no_project: bool,
    pub analysis: Option<AnalysisNumber>,
    /// On a server with logins, the only projects whose runs the caller
    /// sees, besides runs in no project; `None` sees every project.
    pub seen: Option<Vec<ProjectKey>>,
    /// Only runs that stand here now.
    pub state: Option<RunState>,
    /// Only runs of the pipeline with this name.
    pub pipeline: Option<String>,
    /// Only runs of this version of a pipeline; [`DRAFT`] for files that
    /// were no version.
    pub version: Option<String>,
    pub sign_off: Option<SignOff>,
    /// Only runs that this one started: a [`RunStarter::key`].
    pub started_by: Option<String>,
    /// Only runs that started at this time or later, in milliseconds since
    /// the Unix epoch.
    pub started_from: Option<i64>,
    /// Only runs that started before this time.
    pub started_until: Option<i64>,
    /// Only runs with this in their name, title or run id, in any case.
    pub search: Option<String>,
    pub order: RunOrder,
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOrder {
    #[default]
    Newest,
    Oldest,
    /// By how long each took, or has taken so far. How long a lost run took
    /// is not known: those come last.
    Longest,
    Shortest,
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

/// What was said last of each run that was signed off.
const SIGNED: &str = "\
    (SELECT DISTINCT ON (run_id) run_id, payload->'verdict'->>'type' AS said \
      FROM elrio_events WHERE kind = 'run_signed_off' ORDER BY run_id, seq DESC)";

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
/// silence mean that it is lost.
fn state(lost_after: &str) -> String {
    format!(
        "CASE WHEN f.status IS NOT NULL THEN f.status \
         WHEN l.run_id IS NOT NULL OR r.last_seen IS NULL \
           OR extract(epoch FROM now() - r.last_seen)::float8 > {lost_after}::float8 THEN 'lost' \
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

impl RunFilter {
    /// The joins and conditions after `FROM elrio_events s`, but for the
    /// state. The states are joined only when `states` says so, because
    /// working them out reads every run's end.
    fn conditions(&self, q: &mut Query, states: bool) -> String {
        let mut joins = String::from("LEFT JOIN elrio_run_places p ON p.run_id = s.run_id");
        if states {
            joins.push(' ');
            joins.push_str(STATE_JOINS);
        }
        let mut all = vec!["s.kind = 'run_started'".to_owned()];
        if let Some(key) = &self.project {
            all.push(format!("p.project = {}", q.value(key.as_str().to_owned())));
        }
        if self.no_project {
            all.push("p.project IS NULL".into());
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
        for (of, is) in [
            (PIPELINE, &self.pipeline),
            (VERSION, &self.version),
            (STARTER, &self.started_by),
        ] {
            if let Some(is) = is {
                all.push(format!("{of} = {}", q.value(is.clone())));
            }
        }
        if let Some(from) = self.started_from {
            all.push(format!("s.ts_ms >= {}", q.value(from)));
        }
        if let Some(until) = self.started_until {
            all.push(format!("s.ts_ms < {}", q.value(until)));
        }
        if let Some(said) = self.sign_off {
            joins.push_str(&format!(" LEFT JOIN {SIGNED} v ON v.run_id = s.run_id"));
            all.push(match said {
                SignOff::Accepted => "v.said = 'accepted'".into(),
                SignOff::Rejected => "v.said = 'rejected'".into(),
                SignOff::Superseded => "v.said = 'superseded'".into(),
                SignOff::None => "COALESCE(v.said, 'cleared') = 'cleared'".into(),
            });
        }
        if let Some(text) = self.search.as_deref().map(str::trim)
            && !text.is_empty()
        {
            joins.push_str(
                " LEFT JOIN (SELECT DISTINCT ON (run_id) run_id, payload->>'title' AS title \
                 FROM elrio_events WHERE kind = 'run_titled' ORDER BY run_id, seq DESC) t \
                 ON t.run_id = s.run_id \
                 LEFT JOIN (SELECT DISTINCT ON (run_id) run_id, pipeline || '-' || \
                   CASE kind WHEN 'run' THEN '' ELSE upper(kind) || '-' END || number AS name \
                   FROM elrio_run_numbers ORDER BY run_id, seq DESC) n \
                 ON n.run_id = s.run_id",
            );
            let text = q.value(text.to_owned());
            // `strpos` and not LIKE: a `_` in a title is only a `_`.
            all.push(format!(
                "strpos(lower(concat_ws(E'\\n', n.name, t.title, s.run_id)), lower({text}::text)) > 0"
            ));
        }
        format!("{joins} WHERE {}", all.join(" AND "))
    }

    /// The ids of at most `limit` runs, in order, after `before` when it is
    /// given.
    pub(crate) fn list(&self, before: Option<RunId>, limit: i64, lost_after: Option<f64>) -> Query {
        let mut q = Query::default();
        let by_time = matches!(self.order, RunOrder::Longest | RunOrder::Shortest);
        let down = matches!(self.order, RunOrder::Newest | RunOrder::Longest);
        let states = by_time || self.state.is_some();
        let from = self.conditions(&mut q, states);
        let state = match states {
            true => state(&q.value(lost_after)),
            false => String::new(),
        };
        let mut more = String::new();
        if let Some(at) = self.state {
            more.push_str(&format!(" AND {state} = {}", q.value(at.name())));
        }
        // What is not known comes last, whichever way the list goes.
        let took = match (by_time, down) {
            (false, _) => "0::bigint".to_owned(),
            (true, _) => format!(
                "COALESCE(CASE {state} WHEN 'lost' THEN NULL \
                   WHEN 'running' THEN (extract(epoch FROM now()) * 1000)::bigint \
                   ELSE f.ts_ms END - s.ts_ms, '{}'::bigint)",
                if down { i64::MIN } else { i64::MAX }
            ),
        };
        if let Some(before) = before {
            // `now()` is one moment for the whole statement, so runs under
            // way keep their places beside the one the page ended at.
            let joins = if by_time { STATE_JOINS } else { "" };
            let run = q.value(before.to_string());
            more.push_str(&format!(
                " AND ({took}, s.seq) {} (SELECT {took}, s.seq FROM elrio_events s {joins} \
                 WHERE s.run_id = {run} AND s.kind = 'run_started' ORDER BY s.seq LIMIT 1)",
                if down { "<" } else { ">" }
            ));
        }
        let limit = q.value(limit);
        let way = if down { "DESC" } else { "ASC" };
        let by = match by_time {
            true => format!("{took} {way}, s.seq {way}"),
            false => format!("s.seq {way}"),
        };
        q.sql =
            format!("SELECT s.run_id FROM elrio_events s {from}{more} ORDER BY {by} LIMIT {limit}");
        q
    }

    /// How many runs stand at each state, whatever `self.state` says.
    pub(crate) fn count(&self, lost_after: Option<f64>) -> Query {
        let mut q = Query::default();
        let from = self.conditions(&mut q, true);
        let state = state(&q.value(lost_after));
        q.sql = format!("SELECT {state}, count(*) FROM elrio_events s {from} GROUP BY 1");
        q
    }

    /// The pipelines and versions that were run: name, version, how many
    /// times, and when last.
    pub(crate) fn pipelines(&self) -> Query {
        let mut q = Query::default();
        let from = self.conditions(&mut q, false);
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
        let from = self.conditions(&mut q, true);
        let state = state(&q.value(lost_after));
        q.sql = format!(
            "SELECT p.project, p.analysis, count(*), count(*) FILTER (WHERE {state} = 'running'), max(s.ts_ms), \
               COALESCE(array_agg(s.run_id ORDER BY s.seq DESC) FILTER (WHERE g.said = 'accepted'), '{{}}') \
             FROM elrio_events s LEFT JOIN {SIGNED} g ON g.run_id = s.run_id {from} \
             GROUP BY 1, 2 ORDER BY max(s.seq) DESC"
        );
        q
    }

    /// Who started runs: key and actor.
    pub(crate) fn starters(&self) -> Query {
        let mut q = Query::default();
        let from = self.conditions(&mut q, false);
        q.sql = format!(
            "SELECT DISTINCT {STARTER}, (s.payload->'started_by') - 'for_account' \
             FROM {STARTS} {from} AND {STARTER} IS NOT NULL ORDER BY 1"
        );
        q
    }
}

//! Commands that look at an `elrio serve` over its API, and open no database
//! or store (ARCHITECTURE.md §19): `--api`, or `ELRIO_API` for all of them.
//! On a shared install people then need only a login. They look and change
//! nothing, because an agent on the same computer could use the same login.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use core_types::ids::RunId;
use reqwest::{Response, StatusCode};
use serde::de::DeserializeOwned;

use crate::{
    AccountsAction, AnalysesAction, BucketsAction, BuildsAction, Cli, Command, FoldersAction,
    MembersAction, PipelinesAction, ProjectsAction, RunsAction,
};

/// The setting that names the server for every command that looks at one.
pub const ADDRESS: &str = "ELRIO_API";

/// The most runs that the API lists at a time.
const PAGE: usize = 200;

/// The server that a command goes to, if any: the one it names, or else
/// `ELRIO_API`'s. An empty one is this computer.
pub fn address(named: Option<&str>) -> Option<String> {
    named
        .map(str::to_owned)
        .or_else(|| std::env::var(ADDRESS).ok())
        .map(|a| a.trim().trim_end_matches('/').to_owned())
        .filter(|a| !a.is_empty())
}

/// Why a command that would change something is refused.
pub fn only_looks(server: &str, command: &str) -> String {
    format!(
        "`{command}` can't go through a server: from a terminal you can only look at one, because an agent on this computer could use your login too. Do it in the browser, at {server}. To work on this computer instead, leave out --api and {ADDRESS}"
    )
}

/// What a command does with a server.
enum Does {
    /// Only looks, so it can go through one.
    Looks,
    /// Changes something, or starts it.
    Changes(&'static str),
    /// Works on this machine, whatever `ELRIO_API` says.
    Here(&'static str),
    /// Has its own use of `--api`.
    ItsOwn,
}

fn does(command: &Command) -> Does {
    use Does::{Changes, Here, ItsOwn, Looks};
    match command {
        Command::Status { .. }
        | Command::Watch { .. }
        | Command::Logs { .. }
        | Command::Provenance { .. }
        | Command::Compare { .. }
        | Command::Export { .. }
        | Command::Cat { .. } => Looks,
        Command::Runs { action, .. } => match action {
            None => Looks,
            Some(RunsAction::TakeOver { .. }) => Changes("elrio runs take-over"),
            Some(RunsAction::Title { .. }) => Changes("elrio runs title"),
            Some(RunsAction::File { .. }) => Changes("elrio runs file"),
            Some(RunsAction::SignOff { .. }) => Changes("elrio runs sign-off"),
            Some(RunsAction::CleanUp { .. }) => Changes("elrio runs clean-up"),
        },
        Command::Analyses { action } => match action {
            None => Looks,
            Some(AnalysesAction::Add { .. }) => Changes("elrio analyses add"),
            Some(AnalysesAction::Rename { .. }) => Changes("elrio analyses rename"),
            Some(AnalysesAction::File { .. }) => Changes("elrio analyses file"),
        },
        Command::Accounts { action } => match action {
            None => Looks,
            Some(AccountsAction::Add { .. }) => Changes("elrio accounts add"),
            Some(AccountsAction::Role { .. }) => Changes("elrio accounts role"),
            Some(AccountsAction::Remove { .. }) => Changes("elrio accounts remove"),
        },
        Command::Projects { action } => match action {
            None
            | Some(ProjectsAction::Members { action: None, .. })
            | Some(ProjectsAction::Folders { action: None, .. })
            | Some(ProjectsAction::CleanUp {
                after_days: None,
                never: false,
                ..
            }) => Looks,
            Some(ProjectsAction::Add { .. }) => Changes("elrio projects add"),
            Some(ProjectsAction::Rename { .. }) => Changes("elrio projects rename"),
            Some(ProjectsAction::Members {
                action: Some(MembersAction::Add { .. } | MembersAction::Remove { .. }),
                ..
            }) => Changes("elrio projects members"),
            Some(ProjectsAction::Folders {
                action: Some(FoldersAction::Add { .. } | FoldersAction::Remove { .. }),
                ..
            }) => Changes("elrio projects folders"),
            Some(ProjectsAction::CleanUp { .. }) => Changes("elrio projects clean-up"),
        },
        Command::Buckets { action } => match action {
            None => Looks,
            Some(BucketsAction::Connect { .. }) => Changes("elrio buckets connect"),
            Some(BucketsAction::Disconnect { .. }) => Changes("elrio buckets disconnect"),
        },
        Command::Builds { action } => match action {
            None | Some(BuildsAction::Show { .. }) => Looks,
            Some(BuildsAction::Start { .. }) => Changes("elrio builds start"),
        },
        Command::Pipelines { action } => match action {
            // `history` is refused where it is read: the API has no answer for it.
            None | Some(PipelinesAction::History { .. }) => Looks,
            Some(PipelinesAction::Add { .. }) => ItsOwn,
            Some(PipelinesAction::New { .. }) => Changes("elrio pipelines new"),
            Some(PipelinesAction::Default { .. }) => Changes("elrio pipelines default"),
            Some(PipelinesAction::Retire { .. }) => Changes("elrio pipelines retire"),
        },
        Command::Run { .. } => Changes("elrio run"),
        Command::Plan { .. } => Changes("elrio plan"),
        Command::Approve { .. } | Command::Mcp { .. } | Command::Cloud { .. } => ItsOwn,
        Command::Worker { .. } => Here("elrio worker"),
        Command::Store { .. } => Here("elrio store"),
        Command::Db { .. } => Here("elrio db"),
        Command::Serve { .. } => Here("elrio serve"),
        Command::Login { .. } => Here("elrio login"),
        Command::Pool { .. } => Here("elrio pool"),
        Command::Schema { .. } => Here("elrio schema"),
    }
}

/// The server that this command looks at, or `None` to work on this
/// computer. Refuses a command that cannot go through the server it was
/// given: running it here instead would put its work in another history.
pub fn server_for(cli: &mut Cli) -> Result<Option<Server>> {
    let named = address(cli.api.as_deref());
    // `--api` itself, without the setting.
    let given = cli.api.is_some() && named.is_some();
    match does(&cli.command) {
        Does::Looks => named.map(|a| Server::new(&a)).transpose(),
        Does::Changes(command) => match named {
            Some(a) => bail!(only_looks(&a, command)),
            None => Ok(None),
        },
        Does::Here(command) if given => {
            bail!("`{command}` works on this computer, so it takes no --api")
        }
        Does::Here(_) => Ok(None),
        Does::ItsOwn => {
            let own = |api: &Option<String>| address(api.as_deref().or(cli.api.as_deref()));
            match &mut cli.command {
                Command::Approve { api, .. } => *api = own(api),
                Command::Pipelines {
                    action:
                        Some(PipelinesAction::Add {
                            api,
                            code,
                            no_build,
                            no_browser,
                            ..
                        }),
                } => {
                    *api = own(api);
                    if api.is_none() && *no_browser {
                        bail!("--no-browser needs --api, or {ADDRESS}, to name a server");
                    }
                    if api.is_some() && (code.is_some() || *no_build) {
                        bail!(
                            "--code and --no-build are for adding a pipeline on this computer, and {ADDRESS} names a server"
                        );
                    }
                }
                _ => {}
            }
            Ok(None)
        }
    }
}

/// A file's bytes as they arrive. `elrio export` checks them, and asks again
/// for a file that breaks off.
#[async_trait::async_trait]
impl engine::results::Files for Server {
    async fn open(
        &self,
        digest: &core_types::Digest,
    ) -> std::result::Result<engine::results::Reader, engine::results::Unread> {
        use engine::results::Unread;
        let digest = digest.to_hex();
        let res = match self.ask(&["files", &digest, "download"], &[], None).await {
            Ok(Ok(res)) => res,
            Ok(Err(why)) => {
                return Err(Unread {
                    may_pass: true,
                    why: self.away(&why).into(),
                });
            }
            Err(e) => {
                return Err(Unread {
                    may_pass: false,
                    why: e.into(),
                });
            }
        };
        let pieces = futures::stream::try_unfold(res, async |mut res| {
            let piece = res.chunk().await.map_err(std::io::Error::other)?;
            Ok::<_, std::io::Error>(piece.map(|p| (p, res)))
        });
        Ok(Box::new(tokio_util::io::StreamReader::new(Box::pin(
            pieces,
        ))))
    }
}

/// An `elrio serve`, asked with the login that `elrio login` saved for it.
pub struct Server {
    base: reqwest::Url,
    /// As the person gave it.
    address: String,
    http: reqwest::Client,
    warned: AtomicBool,
}

impl Server {
    fn new(address: &str) -> Result<Self> {
        let base = reqwest::Url::parse(address)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .with_context(|| {
                format!("{address} is not an address, such as https://elrio.example.com")
            })?;
        Ok(Self {
            base,
            address: address.to_owned(),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(20))
                .build()?,
            warned: AtomicBool::new(false),
        })
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    /// The address of `/api/v1/<path>`, whatever characters a step's or
    /// sample's name has.
    fn url(&self, path: &[&str], query: &[(&str, &str)]) -> Result<reqwest::Url> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| anyhow!("{} is not an address", self.address))?
            .pop_if_empty()
            .extend(["api", "v1"])
            .extend(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    /// Asks for `path`, with no limit on how long the answer takes to arrive.
    /// The inner error is why the server, or its database, is away for now, as
    /// while either restarts.
    async fn ask(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
        after: Option<i64>,
    ) -> Result<std::result::Result<Response, String>> {
        let mut req =
            crate::login::signed_in(self.http.get(self.url(path, query)?), &self.address).await;
        if let Some(seq) = after {
            req = req.header("last-event-id", seq.to_string());
        }
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) => return Ok(Err(format!("{:#}", anyhow::Error::from(e)))),
        };
        self.warn_of_the_end(&res);
        let status = res.status();
        if status.is_success() {
            return Ok(Ok(res));
        }
        let body: serde_json::Value = res.json().await.unwrap_or_default();
        let why = body["error"].as_str().unwrap_or("no reason given");
        if matches!(status.as_u16(), 502..=504) {
            return Ok(Err(format!("it answered {status}: {why}")));
        }
        if status == StatusCode::UNAUTHORIZED {
            bail!(
                "{} needs a login: run `elrio login {}`, then try again ({why})",
                self.address,
                self.address
            );
        }
        bail!("{} answered {status}: {why}", self.address)
    }

    pub async fn open(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Response> {
        self.ask(path, query, None)
            .await?
            .map_err(|why| self.away(&why))
    }

    fn away(&self, why: &str) -> anyhow::Error {
        anyhow!("cannot reach elrio serve at {}: {why}", self.address)
    }

    /// In a login's last days the server says when it ends.
    fn warn_of_the_end(&self, res: &Response) {
        let ends = res
            .headers()
            .get("elrio-key-ends")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        if let Some(ends) = ends
            && !self.warned.swap(true, Ordering::Relaxed)
        {
            eprintln!(
                "warning: this command line's login ends on {} (UTC). For a new one, run: elrio login {}",
                engine::accounts::day(ends),
                self.address
            );
        }
    }

    pub async fn get<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T> {
        let body = self
            .open(path, query)
            .await?
            .bytes()
            .await
            .map_err(|e| self.away(&format!("{:#}", anyhow::Error::from(e))))?;
        serde_json::from_slice(&body).with_context(|| self.other_version())
    }

    /// Why an answer cannot be read.
    pub fn other_version(&self) -> String {
        format!(
            "this elrio ({}) does not understand the answer of {}, which may run another version: update the older one",
            core_types::VERSION,
            self.address
        )
    }

    /// The run a person names, or the latest that they may see.
    pub async fn run_named(&self, run: Option<&str>) -> Result<String> {
        if let Some(r) = run {
            let _: core_types::project::RunRef = r.parse()?;
            return Ok(r.to_owned());
        }
        let latest: Vec<engine::view::RunSummary> = self.get(&["runs"], &[("limit", "1")]).await?;
        let latest = latest
            .first()
            .with_context(|| format!("no runs recorded at {}", self.address))?;
        Ok(latest.run_id.to_string())
    }

    pub async fn run(&self, run: &str) -> Result<engine::view::RunView> {
        self.get(&["runs", run], &[]).await
    }

    /// The newest `limit` runs, a page at a time.
    pub async fn runs(
        &self,
        limit: usize,
        filter: &engine::view::RunFilter,
    ) -> Result<Vec<engine::view::RunSummary>> {
        let mut query: Vec<(&str, String)> = Vec::new();
        for p in &filter.projects {
            query.push(("project", p.to_string()));
        }
        if let Some(a) = filter.analysis {
            query.push(("analysis", a.to_string()));
        }
        let mut all: Vec<engine::view::RunSummary> = Vec::new();
        while all.len() < limit {
            let want = (limit - all.len()).min(PAGE);
            let mut query = query.clone();
            query.push(("limit", want.to_string()));
            if let Some(last) = all.last() {
                query.push(("before", last.run_id.to_string()));
            }
            let query: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let page: Vec<engine::view::RunSummary> = self.get(&["runs"], &query).await?;
            let last = page.len() < want;
            all.extend(page);
            if last {
                break;
            }
        }
        Ok(all)
    }

    /// The numbers of `runs`, of those that the person may see.
    pub async fn numbers(
        &self,
        runs: &[RunId],
        known: &[engine::view::RunSummary],
    ) -> Result<BTreeMap<RunId, core_types::project::RunNumber>> {
        let mut numbers = BTreeMap::new();
        for run in runs {
            if numbers.contains_key(run) {
                continue;
            }
            let id = run.to_string();
            let found = match known.iter().find(|r| r.run_id == *run) {
                Some(r) => Some(r.clone()),
                None => self
                    .get::<Vec<engine::view::RunSummary>>(
                        &["runs"],
                        &[("search", &id), ("limit", "1")],
                    )
                    .await?
                    .into_iter()
                    .find(|r| r.run_id == *run),
            };
            if let Some(n) = found.and_then(|r| r.number) {
                numbers.insert(*run, n);
            }
        }
        Ok(numbers)
    }

    /// The run, or `None` while the server cannot be reached.
    pub async fn run_if_there(&self, run: &str) -> Result<Option<engine::view::RunView>> {
        match self.ask(&["runs", run], &[], None).await? {
            Ok(res) => Ok(res.json().await.ok()),
            Err(_) => Ok(None),
        }
    }

    /// A step's log, a line of JSON at a time.
    pub async fn log(&self, run: &str, step: &str, query: &[(&str, &str)]) -> Result<Lines<'_>> {
        let path = step_path(run, step, "log");
        Ok(Lines {
            server: self,
            res: self.open(&path, query).await?,
            buf: Vec::new(),
        })
    }

    pub async fn readings(
        &self,
        run: &str,
        step: &str,
        attempt: &str,
    ) -> Result<engine::view::Readings> {
        let path = step_path(run, step, "readings");
        self.get(&path, &[("attempt", attempt)]).await
    }

    /// A run's stream from after the entry `after`; `None` while the server
    /// cannot be reached.
    pub async fn events(&self, run: &str, after: i64) -> Result<Option<Messages>> {
        let res = self.ask(&["runs", run, "events"], &[], Some(after)).await?;
        Ok(match res {
            Ok(res) => Some(Messages {
                res,
                buf: Vec::new(),
            }),
            Err(why) => {
                tracing::debug!(why, "could not open a run's stream");
                None
            }
        })
    }
}

/// Where the API keeps what a step, such as `count` or `count[S4]`, wrote.
fn step_path<'a>(run: &'a str, step: &'a str, what: &'a str) -> Vec<&'a str> {
    let (name, key) = match step.strip_suffix(']').and_then(|s| s.split_once('[')) {
        Some((name, key)) => (name, Some(key)),
        None => (step, None),
    };
    let mut path = vec!["runs", run, "steps", name];
    path.extend(key);
    path.push(what);
    path
}

/// Takes the whole lines out of `buf`.
fn whole_lines(buf: &mut Vec<u8>) -> Vec<u8> {
    match buf.iter().rposition(|b| *b == b'\n') {
        Some(at) => {
            let rest = buf.split_off(at + 1);
            std::mem::replace(buf, rest)
        }
        None => Vec::new(),
    }
}

/// A log on its way.
pub struct Lines<'a> {
    server: &'a Server,
    res: Response,
    buf: Vec<u8>,
}

impl Lines<'_> {
    /// The lines that have arrived since, or `None` at the end.
    pub async fn next(&mut self) -> Result<Option<Vec<engine::view::LogLine>>> {
        let chunk = self.res.chunk().await;
        let Some(chunk) =
            chunk.map_err(|e| self.server.away(&format!("{:#}", anyhow::Error::from(e))))?
        else {
            return Ok(None);
        };
        self.buf.extend_from_slice(&chunk);
        whole_lines(&mut self.buf)
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_slice(l).with_context(|| self.server.other_version()))
            .collect::<Result<_>>()
            .map(Some)
    }
}

/// One message of a run's stream: its name and its data.
#[derive(Debug, PartialEq, Eq)]
pub struct Message {
    pub name: String,
    pub data: String,
}

/// A run's stream (Server-Sent Events).
pub struct Messages {
    res: Response,
    buf: Vec<u8>,
}

impl Messages {
    /// The messages that have arrived since, or `None` once the stream has
    /// ended or broken off.
    pub async fn next(&mut self) -> Option<Vec<Message>> {
        match self.res.chunk().await {
            Ok(Some(chunk)) => {
                self.buf.extend_from_slice(&chunk);
                Some(messages(&mut self.buf))
            }
            Ok(None) => None,
            Err(e) => {
                tracing::debug!(error = %e, "a run's stream broke off");
                None
            }
        }
    }
}

/// Takes the whole messages out of `buf`. `elrio serve` writes each one's
/// data on one line, and ends each with an empty line.
fn messages(buf: &mut Vec<u8>) -> Vec<Message> {
    let mut out = Vec::new();
    while let Some(at) = buf.windows(2).position(|w| w == b"\n\n") {
        let rest = buf.split_off(at + 2);
        let text = std::mem::replace(buf, rest);
        let text = String::from_utf8_lossy(&text);
        let field = |name: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
                .map(|v| v.strip_prefix(' ').unwrap_or(v).to_owned())
        };
        // Without data it is only a sign of life.
        if let (Some(name), Some(data)) = (field("event"), field("data")) {
            out.push(Message { name, data });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_cut_in_two_is_read_once_it_is_whole() {
        let mut buf = b": \n\nevent: entry\nid: 4\ndata: {\"a\"".to_vec();
        assert_eq!(messages(&mut buf), []);
        buf.extend_from_slice(b":1}\n\nevent: rea");
        assert_eq!(
            messages(&mut buf),
            [Message {
                name: "entry".into(),
                data: "{\"a\":1}".into()
            }]
        );
        assert_eq!(buf, b"event: rea");
    }

    #[tokio::test]
    async fn a_server_that_is_restarting_is_away_and_not_an_error_for_a_stream() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let _ = s.read(&mut [0; 4096]).await;
                let _ = s
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        let s = Server::new(&address).unwrap();
        assert!(s.events("R", 0).await.unwrap().is_none());
        assert!(s.run_if_there("R").await.unwrap().is_none());
        let e = s.open(&["runs"], &[]).await.unwrap_err().to_string();
        assert!(e.contains("503"), "{e}");
    }

    /// Only parses: nothing here runs a command.
    #[test]
    fn a_server_named_before_a_command_with_its_own_option_is_not_lost() {
        use clap::Parser;
        let parse = |args: &[&str]| Cli::try_parse_from(args).unwrap().command;
        let api = "http://localhost:9";
        let Command::Mcp { api: got, .. } = parse(&["elrio", "--api", api, "mcp"]) else {
            panic!("not mcp");
        };
        assert_eq!(got.as_deref(), Some(api));
        let Command::Cloud {
            action: crate::CloudAction::Down(down),
        } = parse(&["elrio", "--api", api, "cloud", "down"])
        else {
            panic!("not cloud down");
        };
        assert_eq!(down.api.as_deref(), Some(api));
    }

    #[test]
    fn names_with_any_characters_stay_one_part_of_an_address() {
        let s = Server::new("https://elrio.example.com").unwrap();
        let url = s
            .url(&["runs", "R-1", "steps", "count", "a/b?c", "log"], &[])
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://elrio.example.com/api/v1/runs/R-1/steps/count/a%2Fb%3Fc/log"
        );
    }

    /// A server that gives each of `answers` once, and then is gone.
    fn answering(answers: &'static [&'static str]) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for status in answers {
                let (mut c, _) = listener.accept().unwrap();
                let _ = c.read(&mut [0; 4096]);
                let head = "connection: close\r\ncontent-length: 2";
                write!(c, "HTTP/1.1 {status}\r\n{head}\r\n\r\n{{}}").unwrap();
            }
        });
        at
    }

    #[tokio::test]
    async fn a_file_is_asked_for_again_when_the_server_is_away_and_not_when_it_says_no() {
        use engine::results::Files;
        let digest = core_types::Digest::of_blob(b"x");
        let at = answering(&["502 Bad Gateway", "404 Not Found"]);
        let server = Server::new(&at).unwrap();
        assert!(Files::open(&server, &digest).await.err().unwrap().may_pass);
        assert!(!Files::open(&server, &digest).await.err().unwrap().may_pass);
        let gone = Server::new("http://127.0.0.1:1").unwrap();
        assert!(Files::open(&gone, &digest).await.err().unwrap().may_pass);
    }
}

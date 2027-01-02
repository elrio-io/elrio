//! Logins and roles on `elrio serve` (ARCHITECTURE.md §19), against the
//! stand-in sign-in service in `testkit::sign_in`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use reqwest::header::{COOKIE, LOCATION, SET_COOKIE};
use serde_json::{Value, json};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The toy fixture with `count` in the catalogue, the project ATLAS, and
/// three people: Priya (admin), Sam (launch) and Lee (member).
struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        copy_dir(&repo_root().join("tests/fixtures/toy"), dir.path());
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
        };
        sb.bring_its_own_files();
        sb.ok(&[
            "pipelines",
            "add",
            "count",
            "./pipelines/count",
            "--version",
            "1.0",
        ]);
        sb.ok(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]);
        sb
    }

    /// Gives `count` its own samplesheet and header, inside its folder: a
    /// server with logins takes no files from its own disk, so a launch
    /// here gives none.
    fn bring_its_own_files(&self) {
        let folder = self.dir.path().join("pipelines/count");
        copy_dir(&self.dir.path().join("data"), &folder.join("data"));
        let file = folder.join("pipeline.json");
        let mut spec: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        spec["inputs"]["header"]["path"] = json!("data/words.txt");
        spec["tables"]["samples"]["path"] = json!("data/samples.csv");
        spec["tables"]["samples"]["from_folder"] = json!("fastq");
        std::fs::write(&file, spec.to_string()).unwrap();
    }

    fn with_accounts() -> Self {
        let sb = Self::new();
        for (email, name, role) in [
            ("priya@example.com", "Priya Shah", "admin"),
            ("sam@example.com", "Sam Okafor", "launch"),
            ("lee@example.com", "Lee Park", "member"),
        ] {
            sb.ok(&["accounts", "add", email, "--name", name, "--role", role]);
        }
        sb
    }

    /// A git repository holding `count` in its folder `count/`, tagged
    /// `count-v2`, as a source `elrio serve` can fetch.
    fn git_source(&self) -> String {
        let repo = self.dir.path().join("repo");
        copy_dir(
            &self.dir.path().join("pipelines/count"),
            &repo.join("count"),
        );
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "count"]);
        git(&repo, &["tag", "-a", "count-v2", "-m", "count 2"]);
        format!("{}//count@count-v2", repo.display())
    }

    fn abs(&self, rel: &str) -> String {
        self.dir.path().join(rel).to_str().unwrap().to_owned()
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args([
            "--store",
            self.dir.path().join("store").to_str().unwrap(),
            "--db",
            &self.db,
        ])
        .args(args)
        .current_dir(self.dir.path())
        .env(
            "PATH",
            format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
        );
        c
    }

    fn elrio(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Starts `elrio serve` with these arguments, or returns its error.
    fn try_serve(&self, args: &[&str]) -> Result<Server, String> {
        self.try_serve_env(args, &[])
    }

    fn try_serve_env(&self, args: &[&str], env: &[(&str, &str)]) -> Result<Server, String> {
        let mut child = self
            .cmd(args)
            .env("ELRIO_SIGN_IN_SECRET", testkit::sign_in::CLIENT_SECRET)
            .envs(env.iter().copied())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        stderr.read_line(&mut line).unwrap();
        match line
            .trim()
            .strip_prefix("elrio serve: listening on http://")
        {
            Some(addr) => {
                let said = Arc::new(Mutex::new(String::new()));
                let keep = Arc::clone(&said);
                std::thread::spawn(move || {
                    for line in stderr.lines().map_while(Result::ok) {
                        let mut said = keep.lock().unwrap();
                        said.push_str(&line);
                        said.push('\n');
                    }
                });
                Ok(Server {
                    child,
                    base: format!("http://{addr}"),
                    said,
                })
            }
            None => {
                let mut rest = String::new();
                std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
                let _ = child.wait();
                Err(format!("{line}{rest}"))
            }
        }
    }

    /// `elrio serve --allow-launch` with logins through the stand-in.
    fn serve_with_logins(&self, sign_in: &testkit::sign_in::SignIn) -> Server {
        self.serve_with_logins_and(sign_in, &[], &[])
    }

    /// The toy pipelines' steps run without a container, which such a server
    /// has to be told to allow.
    fn serve_with_logins_and(
        &self,
        sign_in: &testkit::sign_in::SignIn,
        extra: &[&str],
        env: &[(&str, &str)],
    ) -> Server {
        let extra = [&["--allow-process-steps"], extra].concat();
        self.serve_strictly(sign_in, &extra, env)
    }

    /// As people start it, without what the toy pipelines need.
    fn serve_strictly(
        &self,
        sign_in: &testkit::sign_in::SignIn,
        extra: &[&str],
        env: &[(&str, &str)],
    ) -> Server {
        // `--address` must name the port, so it is chosen before elrio serve
        // starts, and another test can take it in between: then try another.
        let mut last = String::new();
        for _ in 0..5 {
            let port = free_port();
            let address = format!("http://127.0.0.1:{port}");
            let listen = format!("127.0.0.1:{port}");
            let mut args = vec![
                "serve",
                "--listen",
                &listen,
                "--allow-launch",
                "--sign-in",
                &sign_in.issuer,
                "--sign-in-client",
                testkit::sign_in::CLIENT_ID,
                "--address",
                &address,
            ];
            args.extend_from_slice(extra);
            match self.try_serve_env(&args, env) {
                Ok(server) => return server,
                Err(e) if e.contains("Address already in use") => last = e,
                Err(e) => panic!("{e}"),
            }
        }
        panic!("no free port after 5 tries: {last}")
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A running `elrio serve`, stopped when dropped.
struct Server {
    child: Child,
    base: String,
    /// What it wrote to its terminal since it began to listen.
    said: Arc<Mutex<String>>,
}

impl Server {
    /// The permissions checked since this was last asked, each as the
    /// actions and where they take effect. Needs `ELRIO_LOG=elrio=debug`.
    async fn checked(&self) -> Vec<String> {
        // The log arrives through a pipe, just after the answer does.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let said = std::mem::take(&mut *self.said.lock().unwrap());
        said.lines()
            .filter_map(|l| l.split_once("checking permissions asks=\""))
            .map(|(_, asks)| asks.trim_end_matches('"').to_owned())
            .collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

/// The value a `Set-Cookie` header gives a cookie.
fn set_cookie(res: &reqwest::Response, name: &str) -> Option<String> {
    res.headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .filter_map(|c| c.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_owned())
}

fn location(res: &reqwest::Response) -> String {
    res.headers()
        .get(LOCATION)
        .unwrap_or_else(|| panic!("no Location in a {}", res.status()))
        .to_str()
        .unwrap()
        .to_owned()
}

/// The cookie of a browser that signed in at a load balancer in front of
/// elrio (`load_balancer`). Without one in front, nothing reads it.
const LET_IN: &str = "AWSELBAuthSessionCookie-0=in";

/// Signs in through the stand-in as `email`, and returns the last answer
/// from elrio: a redirect with the login cookie, or a refusal.
async fn sign_in_as(
    server: &Server,
    email: &str,
    verified: bool,
    back_to: &str,
) -> reqwest::Response {
    let c = http();
    let start = c
        .get(format!("{}/sign-in?return={back_to}", server.base))
        .header(COOKIE, LET_IN)
        .send()
        .await
        .unwrap();
    assert!(start.status().is_redirection(), "{}", start.status());
    let flow = set_cookie(&start, "elrio_sign_in").expect("the sign-in cookie");
    let at_service = location(&start);
    let mut approve = reqwest::Url::parse(&at_service.replace("/authorize?", "/approve?")).unwrap();
    approve.query_pairs_mut().append_pair("email", email);
    if verified {
        approve.query_pairs_mut().append_pair("verified", "on");
    }
    let back = c.get(approve).send().await.unwrap();
    let done = location(&back);
    assert!(
        done.starts_with(&format!("{}/sign-in/done?", server.base)),
        "{done}"
    );
    c.get(done)
        .header(COOKIE, format!("elrio_sign_in={flow}; {LET_IN}"))
        .send()
        .await
        .unwrap()
}

/// Logs in as `email`, whose email the service checked: the login cookie.
async fn log_in(server: &Server, email: &str) -> String {
    let res = sign_in_as(server, email, true, "/").await;
    assert!(
        res.status().is_redirection(),
        "{}: {}",
        res.status(),
        res.text().await.unwrap_or_default()
    );
    set_cookie(&res, "elrio_login").expect("the login cookie")
}

async fn get(server: &Server, login: Option<&str>, path: &str) -> (StatusCode, Value) {
    let (status, text) = get_text(server, login, path).await;
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn get_text(server: &Server, login: Option<&str>, path: &str) -> (StatusCode, String) {
    let mut req = http().get(format!("{}{path}", server.base));
    if let Some(l) = login {
        req = req.header(COOKIE, format!("elrio_login={l}; {LET_IN}"));
    }
    let res = req.send().await.unwrap();
    (res.status(), res.text().await.unwrap_or_default())
}

async fn post(
    server: &Server,
    login: Option<&str>,
    path: &str,
    body: &Value,
) -> (StatusCode, Value) {
    let mut req = http()
        .post(format!("{}{path}", server.base))
        .header("Content-Type", "application/json")
        .body(body.to_string());
    if let Some(l) = login {
        req = req.header(COOKIE, format!("elrio_login={l}; {LET_IN}"));
    }
    let res = req.send().await.unwrap();
    let status = res.status();
    (status, res.json().await.unwrap_or(Value::Null))
}

/// Previews and starts a run of `count`.
async fn start_run(server: &Server, login: &str) -> (StatusCode, Value) {
    let (status, preview) = post(
        server,
        Some(login),
        "/api/v1/launches/preview",
        &json!({ "pipeline": "count" }),
    )
    .await;
    if status != StatusCode::OK {
        return (status, preview);
    }
    post(
        server,
        Some(login),
        "/api/v1/runs",
        &json!({ "preview": preview["preview"], "started_by": { "type": "web_page" } }),
    )
    .await
}

#[test]
fn a_laptop_only_server_needs_no_login() {
    let sb = Sandbox::new();
    let server = sb.try_serve(&["serve", "--listen", "127.0.0.1:0"]).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, _) = get(&server, None, "/api/v1/runs").await;
        assert_eq!(status, StatusCode::OK);
        let (_, p) = get(&server, None, "/api/v1/permissions").await;
        assert!(p.get("account").is_none());
        assert_eq!(
            p["can"],
            json!([]),
            "nothing changes without --allow-launch"
        );
    });
}

#[test]
fn a_server_reachable_from_other_computers_refuses_to_start_without_a_sign_in() {
    let sb = Sandbox::new();
    let err = sb
        .try_serve(&["serve", "--listen", "0.0.0.0:0"])
        .err()
        .expect("it must refuse");
    assert!(err.contains("needs a sign-in service"), "{err}");
}

#[tokio::test]
async fn a_server_with_a_sign_in_refuses_to_start_without_an_admin() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::new();
    let err = sb
        .try_serve(&[
            "serve",
            "--listen",
            "127.0.0.1:0",
            "--sign-in",
            &sign_in.issuer,
            "--sign-in-client",
            testkit::sign_in::CLIENT_ID,
            "--address",
            "http://127.0.0.1:1",
        ])
        .err()
        .expect("it must refuse");
    assert!(err.contains("someone must be an admin first"), "{err}");
}

#[tokio::test]
async fn a_request_without_a_login_is_refused() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    for path in ["/api/v1/runs", "/api/v1/permissions", "/api/v1/accounts"] {
        let (status, body) = get(&server, None, path).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(body["sign_in"], "/sign-in");
    }
    let (status, _) = post(&server, None, "/api/v1/analyses", &json!({ "name": "X" })).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = get(&server, Some("not-a-login"), "/api/v1/runs").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_person_logs_in_through_the_sign_in_service() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    // Back to the page they asked for; never to another site.
    let res = sign_in_as(&server, "sam@example.com", true, "/runs/count-1").await;
    assert_eq!(location(&res), "/runs/count-1");
    let res = sign_in_as(&server, "sam@example.com", true, "//elsewhere.example").await;
    assert_eq!(location(&res), "/");
    let cookie = res
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .find(|c| c.starts_with("elrio_login="))
        .unwrap();
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("Max-Age=604800"), "7 days: {cookie}");
    let login = set_cookie(&res, "elrio_login").unwrap();

    let (status, p) = get(&server, Some(&login), "/api/v1/permissions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(p["account"]["name"], "Sam Okafor");
    assert_eq!(p["account"]["role"], "launch");
    let (_, accounts) = get(&server, Some(&login), "/api/v1/accounts").await;
    assert_eq!(accounts.as_array().unwrap().len(), 3);

    // Signing out ends the login.
    let (status, out) = post(&server, Some(&login), "/api/v1/sign-out", &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let (status, _) = get(&server, Some(&login), "/api/v1/runs").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_person_not_added_by_an_admin_is_refused() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let res = sign_in_as(&server, "stranger@example.com", true, "/").await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(set_cookie(&res, "elrio_login").is_none());
    let page = res.text().await.unwrap();
    assert!(
        page.contains("not on this elrio's list of accounts"),
        "{page}"
    );
}

#[tokio::test]
async fn an_unchecked_email_is_not_trusted() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let res = sign_in_as(&server, "priya@example.com", false, "/").await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(set_cookie(&res, "elrio_login").is_none());
}

#[tokio::test]
async fn a_removed_person_cannot_log_in_and_their_logins_end() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let login = log_in(&server, "sam@example.com").await;
    assert_eq!(
        get(&server, Some(&login), "/api/v1/runs").await.0,
        StatusCode::OK
    );
    sb.ok(&["accounts", "remove", "sam@example.com"]);
    assert_eq!(
        get(&server, Some(&login), "/api/v1/runs").await.0,
        StatusCode::UNAUTHORIZED
    );
    let res = sign_in_as(&server, "sam@example.com", true, "/").await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_member_can_look_but_not_change_anything() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let lee = log_in(&server, "lee@example.com").await;
    assert_eq!(
        get(&server, Some(&lee), "/api/v1/runs").await.0,
        StatusCode::OK
    );
    assert_eq!(
        get(&server, Some(&lee), "/api/v1/pipelines").await.0,
        StatusCode::OK
    );
    let (_, p) = get(&server, Some(&lee), "/api/v1/permissions").await;
    assert_eq!(p["can"], json!([]));
    let (status, body) = post(
        &server,
        Some(&lee),
        "/api/v1/analyses",
        &json!({ "name": "Batch 3" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        "Lee Park has the role member: only someone with the role launch or admin may add an analysis"
    );
    let (status, _) = start_run(&server, &lee).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn launch_can_start_runs_and_organise_analyses_but_not_change_projects() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let (_, p) = get(&server, Some(&sam), "/api/v1/permissions").await;
    let can: Vec<&str> = p["can"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert!(
        can.contains(&"start-run") && can.contains(&"add-analysis"),
        "{can:?}"
    );
    assert!(
        !can.contains(&"file-run") && !can.contains(&"add-project"),
        "{can:?}"
    );

    let (status, started) = start_run(&server, &sam).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let run = started["run_id"].as_str().unwrap().to_owned();
    let (status, a) = post(
        &server,
        Some(&sam),
        "/api/v1/analyses",
        &json!({ "name": "Batch 3" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{a}");
    let (status, filed) = post(
        &server,
        Some(&sam),
        &format!("/api/v1/runs/{run}/analysis"),
        &json!({ "analysis": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filed}");
    let (status, body) = post(
        &server,
        Some(&sam),
        "/api/v1/analyses/1/project",
        &json!({ "project": "ATLAS" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("only an admin may"),
        "{body}"
    );
    let (status, _) = post(
        &server,
        Some(&sam),
        "/api/v1/projects",
        &json!({ "name": "Other" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// Roles are the same in every project so far, so a check that names the
/// wrong one gives the right answer today. This is what would notice.
#[tokio::test]
async fn every_permission_check_names_the_projects_it_is_about() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    run_in(&sb, Some("ATLAS"));
    sb.ok(&["projects", "add", "Beacon", "--key", "BEACON"]);
    sb.ok(&["analyses", "add", "Batch 3", "--project", "ATLAS"]);
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let env = [("ELRIO_LOG", "elrio=debug")];
    let server = sb.serve_with_logins_and(&sign_in, &[], &env);
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let agent = make_key(&server, &sam, "claude-code").await;
    server.checked().await;
    let run = "/api/v1/runs/COUNT-1";
    for (path, body, asks) in [
        (
            format!("{run}/title"),
            json!({ "title": "A" }),
            "title-run in ATLAS",
        ),
        (
            "/api/v1/runs/COUNT-2/clean-up".into(),
            json!({}),
            "clean-up-run in ATLAS",
        ),
        (format!("{run}/stop"), json!({}), "stop-run in ATLAS"),
        (
            format!("{run}/project"),
            json!({ "project": "BEACON" }),
            "file-run in ATLAS, file-run in BEACON",
        ),
        (
            format!("{run}/project"),
            json!({}),
            "file-run in BEACON, file-run in no project",
        ),
        (
            format!("{run}/analysis"),
            json!({ "analysis": 1 }),
            "file-run-in-analysis in no project, file-run-in-analysis in ATLAS, \
             file-run in no project, file-run in ATLAS",
        ),
        (
            format!("{run}/sign-off"),
            json!({ "verdict": { "type": "accepted" } }),
            "sign-off in ATLAS",
        ),
        (
            "/api/v1/analyses/1/name".into(),
            json!({ "name": "Batch 4" }),
            "rename-analysis in ATLAS",
        ),
        (
            "/api/v1/analyses/1/project".into(),
            json!({ "project": "BEACON" }),
            "file-analysis in ATLAS, file-analysis in BEACON",
        ),
        (
            "/api/v1/analyses".into(),
            json!({ "name": "New", "project": "ATLAS" }),
            "add-analysis in ATLAS",
        ),
        (
            "/api/v1/projects/ATLAS/members".into(),
            json!({ "account": 3 }),
            "manage-project in ATLAS",
        ),
        (
            "/api/v1/projects/ATLAS/members/3/remove".into(),
            json!({}),
            "manage-project in ATLAS",
        ),
        (
            "/api/v1/projects/ATLAS/folders".into(),
            json!({ "folder": "s3://lab/atlas/" }),
            "manage-project in ATLAS",
        ),
        (
            "/api/v1/projects/ATLAS/folders/remove".into(),
            json!({ "folder": "s3://lab/atlas/" }),
            "manage-project in ATLAS",
        ),
        (
            "/api/v1/projects/ATLAS/clean-up".into(),
            json!({ "after_days": 30 }),
            "manage-project in ATLAS",
        ),
        (
            "/api/v1/projects".into(),
            json!({ "name": "Comet" }),
            "add-project on the server",
        ),
        (
            "/api/v1/accounts/3/role".into(),
            json!({ "role": "member" }),
            "manage-accounts on the server",
        ),
        (
            "/api/v1/buckets/connect".into(),
            json!({ "place": "s3://lab/", "to": { "type": "everyone" } }),
            "connect-data on the server",
        ),
        (
            "/api/v1/buckets/disconnect".into(),
            json!({ "place": "s3://lab/", "to": { "type": "everyone" } }),
            "connect-data on the server",
        ),
    ] {
        let (status, answer) = post(&server, Some(&priya), &path, &body).await;
        assert!(!status.is_server_error(), "{path}: {status} {answer}");
        assert_eq!(server.checked().await, [asks], "{path} {body}: {answer}");
    }

    // A launch into an analysis is about the analysis's project.
    sb.ok(&["projects", "members", "BEACON", "add", "sam@example.com"]);
    let launch = json!({ "pipeline": "count", "analysis": 1 });
    agent_asks(&server, &agent, launch, json!({})).await;
    let there = "start-run in BEACON";
    assert_eq!(server.checked().await, [there, there], "preview and start");

    // COUNT-1 is now in BEACON, through its analysis. An agent's launch names
    // both projects when it is asked for, and again when it is answered.
    let launch = json!({
        "pipeline": "count", "project": "ATLAS", "reuse": { "reuse_from": "COUNT-1" },
    });
    let answer = agent_asks(&server, &agent, launch, json!({})).await;
    let both = "start-run in ATLAS, reuse-earlier-work in ATLAS, reuse-earlier-work in BEACON";
    assert_eq!(server.checked().await, ["start-run in ATLAS", both]);
    let no = json!({ "approved": false });
    let (status, body) = post(&server, Some(&sam), &answer, &no).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(server.checked().await, [both]);

    // So does an agent's request to move a run.
    let key = make_key(&server, &priya, "claude-code").await;
    sb.ok(&["runs", "sign-off", "COUNT-1", "--clear"]);
    server.checked().await;
    let path = "/api/v1/analyses/1/project";
    let (status, asked) = agent_post(&server, &key, path, &json!({ "project": "ATLAS" })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    let request = asked["request"].as_str().unwrap();
    let answer = format!("/api/v1/requests/{request}/answer");
    let (status, body) = post(&server, Some(&priya), &answer, &json!({ "approved": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let moves = "file-analysis in BEACON, file-analysis in ATLAS";
    assert_eq!(server.checked().await, [moves, moves]);
}

/// Looking after a project has a permission of its own, which stays an
/// admin's, and never an agent's.
#[tokio::test]
async fn only_an_admin_looks_after_a_project() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let agent = make_key(&server, &priya, "claude-code").await;
    let member = json!({ "account": 3 });
    let folder = json!({ "folder": "s3://lab/atlas/" });
    let can = |p: Value| {
        p["can"]
            .as_array()
            .unwrap()
            .contains(&json!("manage-project"))
    };
    assert!(can(get(&server, Some(&priya), "/api/v1/permissions")
        .await
        .1));
    assert!(!can(get(&server, Some(&sam), "/api/v1/permissions")
        .await
        .1));
    for (what, body) in [
        ("members", &member),
        ("members/3/remove", &json!({})),
        ("folders", &folder),
        ("folders/remove", &folder),
        ("clean-up", &json!({ "after_days": 30 })),
    ] {
        let path = format!("/api/v1/projects/ATLAS/{what}");
        let (status, answer) = post(&server, Some(&sam), &path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {answer}");
        assert_eq!(
            answer["error"],
            "Sam Okafor has the role launch: only an admin may change a project's members, S3 folders and when its runs are cleaned up"
        );
        let (status, answer) = agent_post(&server, &agent, &path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {answer}");
        let error = answer["error"].as_str().unwrap();
        assert!(error.contains("may never manage-project"), "{error}");
        let (status, answer) = post(&server, Some(&priya), &path, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {answer}");
    }
}

#[tokio::test]
async fn an_admin_can_move_an_analysis_between_projects() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    sb.ok(&["analyses", "add", "Batch 3"]);
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let (status, a) = post(
        &server,
        Some(&priya),
        "/api/v1/analyses/1/project",
        &json!({ "project": "ATLAS" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["project"], "ATLAS");
    let (status, _) = post(
        &server,
        Some(&priya),
        "/api/v1/projects",
        &json!({ "name": "Other" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn a_run_started_on_the_web_names_the_person() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let (status, started) = start_run(&server, &sam).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let run = started["run_id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (_, view) = get(&server, Some(&sam), &format!("/api/v1/runs/{run}")).await;
        if !view["started_by"].is_null() {
            assert_eq!(
                view["started_by"],
                json!({ "type": "account", "account": 2 })
            );
            break;
        }
        assert!(Instant::now() < deadline, "{view}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // A title, too, names Sam, whatever the request claims.
    let (status, _) = post(
        &server,
        Some(&sam),
        &format!("/api/v1/runs/{run}/title"),
        &json!({ "title": "Batch 3", "by": { "type": "operator" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn an_agent_cannot_act_on_a_server_with_logins_without_its_own_key() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    // Without a login, an agent is refused like anyone else.
    let agent = json!({ "name": "Batch 3", "by": { "type": "agent", "name": "claude-code" } });
    let (status, _) = post(&server, None, "/api/v1/analyses", &agent).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // With a person's login, it cannot claim to be an agent.
    let priya = log_in(&server, "priya@example.com").await;
    let (status, body) = post(&server, Some(&priya), "/api/v1/analyses", &agent).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        body["error"].as_str().unwrap().contains("their own key"),
        "{body}"
    );
}

#[tokio::test]
async fn only_an_admin_can_add_accounts() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let kim = json!({ "email": "kim@example.com", "name": "Kim Lee", "role": "member" });
    let sam = log_in(&server, "sam@example.com").await;
    let (status, body) = post(&server, Some(&sam), "/api/v1/accounts", &kim).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        "Sam Okafor has the role launch: only an admin may add accounts, remove them, or change their role"
    );
    let (status, _) = post(
        &server,
        Some(&sam),
        "/api/v1/accounts/2/role",
        &json!({ "role": "admin" }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "nobody makes themselves an admin"
    );

    let priya = log_in(&server, "priya@example.com").await;
    let (status, added) = post(&server, Some(&priya), "/api/v1/accounts", &kim).await;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    assert_eq!(added["number"], 4);
    let (status, changed) = post(
        &server,
        Some(&priya),
        "/api/v1/accounts/4/role",
        &json!({ "role": "launch" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["role"], "launch");
    let (status, removed) = post(
        &server,
        Some(&priya),
        "/api/v1/accounts/4/remove",
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed["removed"], true);
    // The last admin stays one, on the web too.
    let (status, body) = post(
        &server,
        Some(&priya),
        "/api/v1/accounts/1/role",
        &json!({ "role": "member" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("last admin"),
        "{body}"
    );
}

/// A stand-in for Cognito's API: it records each call's target,
/// `Authorization` header and body, and fails for `fail@example.com`.
struct FakeCognito {
    url: String,
    calls: std::sync::Arc<std::sync::Mutex<Vec<(String, String, Value)>>>,
}

fn fake_cognito() -> FakeCognito {
    use axum::http::HeaderMap;
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = calls.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            let app = axum::Router::new().route(
                "/",
                axum::routing::post(move |headers: HeaderMap, body: String| {
                    let kept = kept.clone();
                    async move {
                        let text = |n: &str| {
                            headers
                                .get(n)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default()
                                .to_owned()
                        };
                        let body: Value = serde_json::from_str(&body).unwrap();
                        let fail = body["Username"] == "fail@example.com";
                        // Sam has signed in and chosen a password.
                        let chosen = body["MessageAction"] == "RESEND"
                            && body["Username"] == "sam@example.com";
                        kept.lock().unwrap().push((
                            text("x-amz-target"),
                            text("authorization"),
                            body,
                        ));
                        if fail {
                            (
                                axum::http::StatusCode::BAD_REQUEST,
                                r#"{"__type":"InvalidParameterException","message":"no"}"#,
                            )
                        } else if chosen {
                            (
                                axum::http::StatusCode::BAD_REQUEST,
                                r#"{"__type":"UnsupportedUserStateException","message":"User is not in FORCE_CHANGE_PASSWORD state"}"#,
                            )
                        } else {
                            (axum::http::StatusCode::OK, "{}")
                        }
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });
    });
    FakeCognito {
        url: format!("http://{}", rx.recv().unwrap()),
        calls,
    }
}

fn serve_with_cognito(
    sb: &Sandbox,
    sign_in: &testkit::sign_in::SignIn,
    cognito: &FakeCognito,
) -> Server {
    sb.serve_with_logins_and(
        sign_in,
        &["--cognito-user-pool", "eu-west-1_TEST"],
        &[
            ("AWS_ENDPOINT_URL_COGNITO_IDENTITY_PROVIDER", &cognito.url),
            ("AWS_ACCESS_KEY_ID", "test"),
            ("AWS_SECRET_ACCESS_KEY", "test"),
            ("AWS_ALLOW_HTTP", "true"),
        ],
    )
}

#[tokio::test]
async fn adding_an_account_on_a_cognito_server_sends_an_invite() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let cognito = fake_cognito();
    let sb = Sandbox::with_accounts();
    let server = serve_with_cognito(&sb, &sign_in, &cognito);
    let priya = log_in(&server, "priya@example.com").await;
    let kim = json!({ "email": "Kim@Example.com", "name": "Kim Lee", "role": "launch" });
    let (status, added) = post(&server, Some(&priya), "/api/v1/accounts", &kim).await;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    let calls = cognito.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let (target, auth, body) = &calls[0];
    assert_eq!(target, "AWSCognitoIdentityProviderService.AdminCreateUser");
    assert!(auth.starts_with("AWS4-HMAC-SHA256 "), "signed: {auth}");
    assert!(
        auth.contains("/eu-west-1/cognito-idp/aws4_request"),
        "{auth}"
    );
    assert_eq!(body["UserPoolId"], "eu-west-1_TEST");
    assert_eq!(body["Username"], "kim@example.com");
    assert_eq!(body["DesiredDeliveryMediums"], json!(["EMAIL"]));
    let attrs = body["UserAttributes"].as_array().unwrap();
    assert!(
        attrs.contains(&json!({ "Name": "email", "Value": "kim@example.com" })),
        "{attrs:?}"
    );
    assert!(
        attrs.contains(&json!({ "Name": "email_verified", "Value": "true" })),
        "{attrs:?}"
    );

    // When Cognito refuses, nobody is added.
    let fail = json!({ "email": "fail@example.com", "name": "Fay Lin", "role": "member" });
    let (status, body) = post(&server, Some(&priya), "/api/v1/accounts", &fail).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("Cognito"),
        "{body}"
    );
    let (_, accounts) = get(&server, Some(&priya), "/api/v1/accounts").await;
    assert!(
        !accounts.to_string().contains("fail@example.com"),
        "{accounts}"
    );
}

#[tokio::test]
async fn an_admin_sends_an_invite_again_with_a_new_first_password() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let cognito = fake_cognito();
    let sb = Sandbox::with_accounts();
    let server = serve_with_cognito(&sb, &sign_in, &cognito);
    let priya = log_in(&server, "priya@example.com").await;
    let (_, permissions) = get(&server, Some(&priya), "/api/v1/permissions").await;
    assert_eq!(permissions["invites"], true, "{permissions}");
    let path = "/api/v1/accounts/lee@example.com/invite";
    let (status, sent) = post(&server, Some(&priya), path, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["email"], "lee@example.com", "{sent}");
    let calls = cognito.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let (target, _, body) = &calls[0];
    assert_eq!(target, "AWSCognitoIdentityProviderService.AdminCreateUser");
    assert_eq!(body["Username"], "lee@example.com");
    assert_eq!(body["MessageAction"], "RESEND");

    // Someone who has chosen a password is told how to reset it instead.
    let path = "/api/v1/accounts/sam@example.com/invite";
    let (status, body) = post(&server, Some(&priya), path, &json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(error.contains("has already chosen a password"), "{error}");
    assert!(error.contains("Forgot your password?"), "{error}");

    // Only an admin sends invites.
    let lee = log_in(&server, "lee@example.com").await;
    let (status, _) = post(&server, Some(&lee), path, &json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_server_without_cognito_sends_no_invites() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let (_, permissions) = get(&server, Some(&priya), "/api/v1/permissions").await;
    assert_eq!(permissions["invites"], false, "{permissions}");
    let path = "/api/v1/accounts/lee@example.com/invite";
    let (status, body) = post(&server, Some(&priya), path, &json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("sends no invites"),
        "{body}"
    );
}

#[tokio::test]
async fn removing_an_account_on_a_cognito_server_switches_off_its_cognito_user() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let cognito = fake_cognito();
    let sb = Sandbox::with_accounts();
    let server = serve_with_cognito(&sb, &sign_in, &cognito);
    let priya = log_in(&server, "priya@example.com").await;
    let (status, removed) = post(
        &server,
        Some(&priya),
        "/api/v1/accounts/3/remove",
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    let calls = cognito.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        calls[0].0,
        "AWSCognitoIdentityProviderService.AdminDisableUser"
    );
    assert_eq!(
        calls[0].2,
        json!({ "UserPoolId": "eu-west-1_TEST", "Username": "lee@example.com" })
    );
}

/// A request made with an agent's key.
async fn agent_post(server: &Server, key: &str, path: &str, body: &Value) -> (StatusCode, Value) {
    let res = http()
        .post(format!("{}{path}", server.base))
        .bearer_auth(key)
        .json(body)
        .send()
        .await
        .unwrap();
    let status = res.status();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn agent_get(server: &Server, key: &str, path: &str) -> (StatusCode, Value) {
    let res = http()
        .get(format!("{}{path}", server.base))
        .bearer_auth(key)
        .send()
        .await
        .unwrap();
    let status = res.status();
    (status, res.json().await.unwrap_or(Value::Null))
}

/// Makes a key for an agent called `agent`, as the person logged in.
async fn make_key(server: &Server, login: &str, agent: &str) -> String {
    let (status, made) = post(
        server,
        Some(login),
        "/api/v1/keys",
        &json!({ "agent": agent }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    made["token"].as_str().unwrap().to_owned()
}

/// Previews `count` and asks to start it, as the agent with this key.
async fn agent_starts_run(server: &Server, key: &str) -> (StatusCode, Value) {
    let (status, preview) = agent_post(
        server,
        key,
        "/api/v1/launches/preview",
        &json!({ "pipeline": "count" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    // Whatever name it claims, the key decides who it is.
    agent_post(
        server,
        key,
        "/api/v1/runs",
        &json!({ "preview": preview["preview"], "started_by": { "type": "agent", "name": "someone-else" } }),
    )
    .await
}

#[tokio::test]
async fn only_a_logged_in_person_makes_keys() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let (status, _) = post(
        &server,
        None,
        "/api/v1/keys",
        &json!({ "agent": "claude-code" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    assert!(key.starts_with("elrio_key_"), "{key}");
    let (_, mine) = get(&server, Some(&sam), "/api/v1/keys").await;
    assert_eq!(mine.as_array().unwrap().len(), 1, "{mine}");
    assert_eq!(mine[0]["agent"], "claude-code");
    assert!(mine[0].get("token").is_none(), "shown once only: {mine}");
    // An agent cannot make keys, even with its person's.
    let (status, body) = agent_post(
        &server,
        &key,
        "/api/v1/keys",
        &json!({ "agent": "another" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // Others' keys are not listed, and a person cancels their own.
    let priya = log_in(&server, "priya@example.com").await;
    let (_, theirs) = get(&server, Some(&priya), "/api/v1/keys").await;
    assert_eq!(theirs, json!([]));
    let id = mine[0]["id"].as_str().unwrap();
    let (status, _) = post(
        &server,
        Some(&priya),
        &format!("/api/v1/keys/{id}/cancel"),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = post(
        &server,
        Some(&sam),
        &format!("/api/v1/keys/{id}/cancel"),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = agent_get(&server, &key, "/api/v1/runs").await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a cancelled key stops at once"
    );
}

#[tokio::test]
async fn an_agents_request_names_the_agent_and_the_person_it_acts_for() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    // Allowed alone: the history names the agent and Sam.
    let (status, added) = agent_post(
        &server,
        &key,
        "/api/v1/analyses",
        &json!({ "name": "Batch 3", "by": { "type": "operator" } }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    // Starting a run waits, and is recorded the same way.
    let (status, waiting) = agent_starts_run(&server, &key).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{waiting}");
    assert_eq!(
        waiting["approve_at"],
        format!("/requests?request={}", waiting["request"].as_str().unwrap()).as_str(),
        "{waiting}"
    );
    let (_, requests) = get(&server, Some(&sam), "/api/v1/requests").await;
    let all = requests.as_array().unwrap();
    let agent = json!({ "type": "agent", "name": "claude-code", "for_account": 2 });
    assert!(all.iter().all(|r| r["by"] == agent), "{requests}");
    let start = all
        .iter()
        .find(|r| r["request"] == waiting["request"])
        .unwrap();
    assert!(
        start["summary"]
            .as_str()
            .unwrap()
            .starts_with("claude-code asks to start count"),
        "{start}"
    );
}

#[tokio::test]
async fn an_agent_never_does_more_than_its_persons_role_allows() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    // Lee is a member: Lee's agent looks, and changes nothing.
    let lee = log_in(&server, "lee@example.com").await;
    let key = make_key(&server, &lee, "claude-code").await;
    let (status, _) = agent_get(&server, &key, "/api/v1/runs").await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = agent_post(
        &server,
        &key,
        "/api/v1/analyses",
        &json!({ "name": "Batch 3" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("Lee Park has the role member"),
        "{body}"
    );
    // Sam has the role launch: Sam's agent cannot file an analysis in a
    // project, which needs an admin, even by asking.
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let (status, added) = agent_post(
        &server,
        &key,
        "/api/v1/analyses",
        &json!({ "name": "Batch 3" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    let n = added["number"].as_u64().unwrap();
    let (status, body) = agent_post(
        &server,
        &key,
        &format!("/api/v1/analyses/{n}/project"),
        &json!({ "project": "ATLAS" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn an_agent_cannot_approve_its_own_request() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let (status, waiting) = agent_starts_run(&server, &key).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{waiting}");
    let path = format!(
        "/api/v1/requests/{}/answer",
        waiting["request"].as_str().unwrap()
    );
    for by in [
        json!({ "type": "prompt", "app": "claude-code" }),
        json!({ "type": "operator" }),
    ] {
        let (status, body) =
            agent_post(&server, &key, &path, &json!({ "approved": true, "by": by })).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    // Still waiting for a person.
    let (_, requests) = get(&server, Some(&sam), "/api/v1/requests").await;
    assert_eq!(requests[0]["state"], "waiting", "{requests}");
}

#[tokio::test]
async fn a_waiting_request_is_approved_on_the_web_by_a_logged_in_person() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let (_, waiting) = agent_starts_run(&server, &key).await;
    let request = waiting["request"].as_str().unwrap();
    let (status, answered) = post(
        &server,
        Some(&sam),
        &format!("/api/v1/requests/{request}/answer"),
        &json!({ "approved": true, "by": { "type": "prompt", "app": "the web" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    let run = answered["run_id"].as_str().unwrap();
    let (_, requests) = get(&server, Some(&sam), "/api/v1/requests").await;
    assert_eq!(requests[0]["state"], "approved", "{requests}");
    assert_eq!(
        requests[0]["answered_by"],
        json!({ "type": "account", "account": 2 })
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (_, view) = get(&server, Some(&sam), &format!("/api/v1/runs/{run}")).await;
        if !view["started_by"].is_null() {
            assert_eq!(
                view["started_by"],
                json!({ "type": "agent", "name": "claude-code", "for_account": 2 })
            );
            assert_eq!(
                view["approved_by"],
                json!({ "type": "account", "account": 2 })
            );
            break;
        }
        assert!(Instant::now() < deadline, "{view}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn a_person_can_approve_only_what_their_role_may_do() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let (_, waiting) = agent_starts_run(&server, &key).await;
    let path = format!(
        "/api/v1/requests/{}/answer",
        waiting["request"].as_str().unwrap()
    );
    // Lee, a member, may not start runs, so may not approve one.
    let lee = log_in(&server, "lee@example.com").await;
    let (status, body) = post(&server, Some(&lee), &path, &json!({ "approved": true })).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // Priya, an admin, may.
    let priya = log_in(&server, "priya@example.com").await;
    let (status, body) = post(&server, Some(&priya), &path, &json!({ "approved": false })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// One JSON-RPC exchange with `elrio mcp`; fails if it shows a prompt.
fn mcp_call(
    stdin: &mut std::process::ChildStdin,
    stdout: &mut BufReader<std::process::ChildStdout>,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    use std::io::Write;
    let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    writeln!(stdin, "{msg}").unwrap();
    loop {
        let mut line = String::new();
        assert!(stdout.read_line(&mut line).unwrap() > 0, "elrio mcp closed");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_ne!(
            v["method"], "elicitation/create",
            "no prompt in the app: {v}"
        );
        if v["id"] == id {
            return v;
        }
    }
}

#[tokio::test]
async fn an_agent_with_a_key_is_sent_to_the_requests_page() {
    use std::io::Write;
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let mut child = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(["mcp", "--api", &server.base])
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("ELRIO_KEY", &key)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    // The app could show a prompt, and still none is shown.
    mcp_call(
        &mut stdin,
        &mut stdout,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "elicitation": {} },
            "clientInfo": { "name": "some-app", "version": "1" }
        }),
    );
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    let preview = mcp_call(
        &mut stdin,
        &mut stdout,
        2,
        "tools/call",
        json!({ "name": "preview_launch", "arguments": {
            "pipeline": "count", "options": {}
        }}),
    );
    let id = preview["result"]["structuredContent"]["preview"]
        .as_str()
        .unwrap_or_else(|| panic!("{preview}"))
        .to_owned();
    let started = mcp_call(
        &mut stdin,
        &mut stdout,
        3,
        "tools/call",
        json!({ "name": "start_launch", "arguments": { "preview": id } }),
    );
    let words = started["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    let request = started["result"]["structuredContent"]["request"]
        .as_str()
        .unwrap_or_else(|| panic!("{started}"));
    // A link straight to this request, for one click.
    assert!(
        words.contains(&format!(
            "Requests page, {}/requests?request={request}",
            server.base
        )),
        "{started}"
    );
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    // Named by its key, not by its app.
    let (_, requests) = get(&server, Some(&sam), "/api/v1/requests").await;
    assert_eq!(
        requests[0]["by"],
        json!({ "type": "agent", "name": "claude-code", "for_account": 2 })
    );
    assert_eq!(requests[0]["state"], "waiting");
}

/// Signs in through the stand-in with these answers on its form, and
/// returns elrio's last answer: a redirect with the login cookie, or a
/// refusal.
async fn sign_in_with(server: &Server, form: &[(&str, &str)]) -> reqwest::Response {
    let c = http();
    let start = c
        .get(format!("{}/sign-in?return=/", server.base))
        .send()
        .await
        .unwrap();
    let flow = set_cookie(&start, "elrio_sign_in").expect("the sign-in cookie");
    let mut approve =
        reqwest::Url::parse(&location(&start).replace("/authorize?", "/approve?")).unwrap();
    for (k, v) in form {
        approve.query_pairs_mut().append_pair(k, v);
    }
    let back = c.get(approve).send().await.unwrap();
    c.get(location(&back))
        .header(COOKIE, format!("elrio_sign_in={flow}; {LET_IN}"))
        .send()
        .await
        .unwrap()
}

async fn gets_in(server: &Server, form: &[(&str, &str)]) -> bool {
    let res = sign_in_with(server, form).await;
    res.status().is_redirection() && set_cookie(&res, "elrio_login").is_some()
}

#[tokio::test]
async fn anyone_in_the_directory_gets_in_when_the_switch_is_on() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let kim = [
        ("email", "kim@example.com"),
        ("verified", "on"),
        ("name", "Kim Lee"),
    ];
    assert!(
        !gets_in(&server, &kim).await,
        "not added, and the switch is off"
    );
    // Only an admin switches it on.
    let sam = log_in(&server, "sam@example.com").await;
    let (status, _) = post(
        &server,
        Some(&sam),
        "/api/v1/directory",
        &json!({ "domain": "example.com" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let priya = log_in(&server, "priya@example.com").await;
    let (status, body) = post(
        &server,
        Some(&priya),
        "/api/v1/directory",
        &json!({ "domain": "Example.com" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, directory) = get(&server, Some(&priya), "/api/v1/directory").await;
    assert_eq!(directory, json!({ "domain": "example.com" }));
    // Kim joins as a member, named as the sign-in service names her.
    assert!(gets_in(&server, &kim).await);
    let (_, accounts) = get(&server, Some(&priya), "/api/v1/accounts").await;
    let joined = accounts
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["email"] == "kim@example.com")
        .unwrap_or_else(|| panic!("{accounts}"))
        .clone();
    assert_eq!(
        (joined["name"].clone(), joined["role"].clone()),
        (json!("Kim Lee"), json!("member"))
    );
    // The second time, she is the same account.
    assert!(gets_in(&server, &kim).await);
    let (_, again) = get(&server, Some(&priya), "/api/v1/accounts").await;
    assert_eq!(
        again.as_array().unwrap().len(),
        accounts.as_array().unwrap().len()
    );
}

#[tokio::test]
async fn someone_outside_the_directorys_domain_is_refused_even_with_the_switch_on() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let (status, _) = post(
        &server,
        Some(&priya),
        "/api/v1/directory",
        &json!({ "domain": "example.com" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !gets_in(&server, &[("email", "bob@other.com"), ("verified", "on")]).await,
        "another domain"
    );
    assert!(
        !gets_in(
            &server,
            &[("email", "bob@notexample.com"), ("verified", "on")]
        )
        .await,
        "a domain that only ends the same"
    );
    assert!(
        !gets_in(&server, &[("email", "kim@example.com")]).await,
        "an unchecked email"
    );
    assert!(gets_in(&server, &[("email", "kim@example.com"), ("verified", "on")]).await);
    // Switched off: nobody new joins, and those who joined stay.
    let (status, _) = post(&server, Some(&priya), "/api/v1/directory/close", &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (_, directory) = get(&server, Some(&priya), "/api/v1/directory").await;
    assert_eq!(directory, json!({ "domain": null }));
    assert!(!gets_in(&server, &[("email", "jo@example.com"), ("verified", "on")]).await);
    assert!(gets_in(&server, &[("email", "kim@example.com"), ("verified", "on")]).await);
}

#[tokio::test]
async fn a_microsoft_sign_in_trusts_an_email_its_domain_owner_checked() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    // Microsoft sends no email_verified, only xms_edov when asked for it.
    assert!(
        !gets_in(
            &server,
            &[("email", "sam@example.com"), ("subject", "ms-sam")]
        )
        .await
    );
    assert!(
        gets_in(
            &server,
            &[
                ("email", "sam@example.com"),
                ("subject", "ms-sam"),
                ("edov", "on")
            ]
        )
        .await
    );
}

#[tokio::test]
async fn switching_sign_in_service_keeps_accounts_by_email() {
    let first = testkit::sign_in::start_on_thread(0);
    let second = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    {
        let server = sb.serve_with_logins(&first);
        assert!(
            gets_in(
                &server,
                &[
                    ("email", "sam@example.com"),
                    ("subject", "cognito-7"),
                    ("verified", "on")
                ]
            )
            .await
        );
    }
    // The team moves to another service: Sam is matched again by email.
    let server = sb.serve_with_logins(&second);
    let res = sign_in_with(
        &server,
        &[
            ("email", "sam@example.com"),
            ("subject", "entra-42"),
            ("verified", "on"),
        ],
    )
    .await;
    let login = set_cookie(&res, "elrio_login").expect("Sam gets in");
    let (_, me) = get(&server, Some(&login), "/api/v1/permissions").await;
    assert_eq!(me["account"]["number"], 2, "the same account: {me}");
    // From then on by the new identity; nobody else can take it by email.
    assert!(
        !gets_in(
            &server,
            &[
                ("email", "sam@example.com"),
                ("subject", "someone-else"),
                ("verified", "on")
            ]
        )
        .await
    );
}

#[tokio::test]
async fn an_admins_agent_cannot_manage_accounts() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let key = make_key(&server, &priya, "claude-code").await;
    let (status, body) = agent_post(
        &server,
        &key,
        "/api/v1/accounts",
        &json!({ "email": "kim@example.com", "name": "Kim Lee", "role": "admin" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("may never manage-accounts"),
        "{body}"
    );
    for (path, sent) in [
        ("/api/v1/accounts/2/role", json!({ "role": "admin" })),
        ("/api/v1/accounts/2/remove", json!({})),
        ("/api/v1/directory", json!({ "domain": "example.com" })),
        ("/api/v1/directory/close", json!({})),
    ] {
        let (status, body) = agent_post(&server, &key, path, &sent).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
    }
}

/// Runs `count` once from the command line, and files it in analysis 1,
/// "Batch 3": COUNT-1, succeeded.
fn finished_run_in_batch(sb: &Sandbox) {
    sb.ok(&[
        "run",
        "count",
        "--samplesheet",
        "data/samples.csv",
        "--header",
        "data/words.txt",
    ]);
    sb.ok(&["analyses", "add", "Batch 3"]);
    sb.ok(&["runs", "file", "COUNT-1", "--analysis", "1"]);
}

#[tokio::test]
async fn launch_and_admin_sign_off_and_a_member_cannot() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    finished_run_in_batch(&sb);
    let server = sb.serve_with_logins(&sign_in);
    let accept = json!({ "verdict": { "type": "accepted" } });
    let lee = log_in(&server, "lee@example.com").await;
    let (status, body) = post(
        &server,
        Some(&lee),
        "/api/v1/runs/COUNT-1/sign-off",
        &accept,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let sam = log_in(&server, "sam@example.com").await;
    let (_, me) = get(&server, Some(&sam), "/api/v1/permissions").await;
    assert!(
        me["can"].as_array().unwrap().contains(&json!("sign-off")),
        "{me}"
    );
    // Whatever the request claims, the history names Sam.
    let claimed = json!({ "verdict": { "type": "accepted" }, "by": { "type": "operator" } });
    let (status, body) = post(
        &server,
        Some(&sam),
        "/api/v1/runs/COUNT-1/sign-off",
        &claimed,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, view) = get(&server, Some(&sam), "/api/v1/runs/COUNT-1").await;
    assert_eq!(
        view["verdict"]["verdict"],
        json!({ "type": "accepted" }),
        "{view}"
    );
    assert_eq!(
        view["verdict"]["by"],
        json!({ "type": "account", "account": 2 })
    );
    // Priya, an admin, may too.
    let priya = log_in(&server, "priya@example.com").await;
    let reject = json!({ "verdict": { "type": "rejected", "reason": "wrong annotation" } });
    let (status, body) = post(
        &server,
        Some(&priya),
        "/api/v1/runs/COUNT-1/sign-off",
        &reject,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, analysis) = get(&server, Some(&lee), "/api/v1/analyses/1").await;
    assert_eq!(
        analysis["runs"][0]["verdict"]["verdict"],
        json!({ "type": "rejected", "reason": "wrong annotation" }),
        "a member sees verdicts: {analysis}"
    );
}

#[tokio::test]
async fn an_agent_cannot_sign_off_a_run() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    finished_run_in_batch(&sb);
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let key = make_key(&server, &priya, "claude-code").await;
    let (status, body) = agent_post(
        &server,
        &key,
        "/api/v1/runs/COUNT-1/sign-off",
        &json!({ "verdict": { "type": "accepted" } }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("may never sign-off"),
        "{body}"
    );
    let (_, view) = get(&server, Some(&priya), "/api/v1/runs/COUNT-1").await;
    assert!(view["verdict"].is_null(), "{view}");
}

/// Runs `count` once from the command line, filed in ATLAS: COUNT-n.
fn run_in(sb: &Sandbox, project: Option<&str>) {
    let mut args = vec![
        "run",
        "count",
        "--samplesheet",
        "data/samples.csv",
        "--header",
        "data/words.txt",
    ];
    if let Some(p) = project {
        args.extend(["--project", p]);
    }
    sb.ok(&args);
}

/// The run numbers a person's list of runs shows.
async fn listed(server: &Server, login: &str) -> Vec<String> {
    let (_, runs) = get(server, Some(login), "/api/v1/runs").await;
    runs.as_array()
        .unwrap_or_else(|| panic!("{runs}"))
        .iter()
        .map(|r| r["number"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[tokio::test]
async fn a_run_still_starting_is_seen_only_by_its_projects_members() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let lee = log_in(&server, "lee@example.com").await;
    let slow = testkit::SlowStart::new(&sb.db);
    let (status, preview) = post(
        &server,
        Some(&priya),
        "/api/v1/launches/preview",
        &json!({ "pipeline": "count", "project": "ATLAS" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let (_, started) = post(
        &server,
        Some(&priya),
        "/api/v1/runs",
        &json!({ "preview": preview["preview"], "started_by": { "type": "web_page" } }),
    )
    .await;
    assert_eq!(started["starting"], true, "{started}");
    let path = format!("/api/v1/launches/{}", started["run_id"].as_str().unwrap());
    let (status, launch) = get(&server, Some(&priya), &path).await;
    assert_eq!(
        (status, &launch["state"]),
        (StatusCode::OK, &json!("starting"))
    );
    let (status, _) = get(&server, None, &path).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = get(&server, Some(&lee), &path).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    slow.end();
}

#[tokio::test]
async fn a_projects_runs_are_seen_only_by_its_members() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    sb.ok(&["analyses", "add", "Batch 3", "--project", "ATLAS"]);
    let server = sb.serve_with_logins(&sign_in);
    let lee = log_in(&server, "lee@example.com").await;
    assert!(!listed(&server, &lee).await.contains(&"COUNT-1".to_owned()));
    // Nor does the count of runs give away that there is one.
    let (_, counts) = get(&server, Some(&lee), "/api/v1/runs/counts").await;
    assert_eq!(counts["total"], 0, "{counts}");
    for of in ["projects", "pipelines", "started_by", "sign_offs"] {
        assert_eq!(counts[of], json!({}), "{of}: {counts}");
    }
    // Nor do the filters: which pipelines ran, and who started them.
    let (_, choices) = get(&server, Some(&lee), "/api/v1/runs/choices").await;
    assert_eq!(choices, json!({ "pipelines": [], "started_by": [] }));
    let (_, places) = get(&server, Some(&lee), "/api/v1/runs/places").await;
    assert_eq!(places, json!({ "places": [] }));
    let priya = log_in(&server, "priya@example.com").await;
    let (_, run) = get(&server, Some(&priya), "/api/v1/runs/COUNT-1").await;
    let asked = format!("/api/v1/runs?run={}", run["run_id"].as_str().unwrap());
    let (_, seen) = get(&server, Some(&priya), &asked).await;
    assert_eq!(seen[0]["number"], "COUNT-1", "{seen}");
    assert_eq!(get(&server, Some(&lee), &asked).await.1, json!([]));
    let asked = "/api/v1/runs?project=ATLAS&search=COUNT-1";
    assert_eq!(get(&server, Some(&lee), asked).await.1, json!([]));
    for path in [
        "/api/v1/runs/COUNT-1",
        "/api/v1/runs/COUNT-1/events",
        "/api/v1/runs/COUNT-1/history",
        "/api/v1/runs/COUNT-1/graph",
        "/api/v1/analyses/1",
        "/api/v1/projects/ATLAS/members",
    ] {
        let (status, body) = get(&server, Some(&lee), path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
    }
    let (_, projects) = get(&server, Some(&lee), "/api/v1/projects").await;
    assert_eq!(projects, json!([]), "ATLAS is not listed");
    let (_, analyses) = get(&server, Some(&lee), "/api/v1/analyses").await;
    assert_eq!(analyses, json!([]));
    // Added, Lee sees it all; removed, nothing again.
    let priya = log_in(&server, "priya@example.com").await;
    let (status, body) = post(
        &server,
        Some(&priya),
        "/api/v1/projects/ATLAS/members",
        &json!({ "account": "lee@example.com" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(listed(&server, &lee).await.contains(&"COUNT-1".to_owned()));
    let (_, counts) = get(&server, Some(&lee), "/api/v1/runs/counts").await;
    assert_eq!(counts["total"], 1, "{counts}");
    let (_, choices) = get(&server, Some(&lee), "/api/v1/runs/choices").await;
    assert_eq!(choices["pipelines"][0]["name"], "count", "{choices}");
    let (_, places) = get(&server, Some(&lee), "/api/v1/runs/places").await;
    assert_eq!(places["places"][0]["project"], "ATLAS", "{places}");
    let (status, _) = get(&server, Some(&lee), "/api/v1/runs/COUNT-1").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = get(&server, Some(&lee), "/api/v1/analyses/1").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post(
        &server,
        Some(&priya),
        "/api/v1/projects/ATLAS/members/3/remove",
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = get(&server, Some(&lee), "/api/v1/runs/COUNT-1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_runs_history_says_who_did_what_and_names_no_project_its_reader_does_not_see() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    sb.ok(&["analyses", "add", "Batch 3"]);
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let done = async |login: &str, what: &str, body: Value| {
        let path = format!("/api/v1/runs/COUNT-1/{what}");
        let (status, answer) = post(&server, Some(login), &path, &body).await;
        assert_eq!(status, StatusCode::OK, "{what}: {answer}");
    };
    done(&priya, "analysis", json!({ "analysis": 1 })).await;
    done(&sam, "title", json!({ "title": "Plate 3" })).await;
    let reject = json!({ "type": "rejected", "reason": "wrong annotation" });
    done(&sam, "sign-off", json!({ "verdict": reject })).await;
    done(
        &priya,
        "sign-off",
        json!({ "verdict": { "type": "accepted" } }),
    )
    .await;
    let history = async |login: &str| {
        let (status, h) = get(&server, Some(login), "/api/v1/runs/COUNT-1/history").await;
        assert_eq!(status, StatusCode::OK, "{h}");
        let mut deeds = h["deeds"].as_array().unwrap().clone();
        for d in &mut deeds {
            let d = d.as_object_mut().unwrap();
            assert!(d.remove("ts_ms").unwrap().as_i64() > Some(0));
            d.remove("seq");
        }
        deeds
    };
    let by = |n: u32| json!({ "type": "account", "account": n });
    let person = json!({ "type": "operator" });
    let mut all = vec![
        // The rejection stays, though the later verdict is the one that counts.
        json!({ "type": "signed_off", "verdict": { "type": "accepted" }, "by": by(1) }),
        json!({ "type": "signed_off", "verdict": reject, "by": by(2) }),
        json!({ "type": "titled", "title": "Plate 3", "by": by(2) }),
        json!({ "type": "filed", "analysis": 1, "by": by(1) }),
        json!({ "type": "filed", "project": "ATLAS", "by": person }),
        json!({ "type": "started", "by": person }),
    ];
    assert_eq!(history(&priya).await, all);
    // Lee sees the run now, but not ATLAS, where it was before.
    all[4] = json!({ "type": "filed", "hidden": true, "by": person });
    let lee = log_in(&server, "lee@example.com").await;
    assert_eq!(history(&lee).await, all);
}

#[tokio::test]
async fn a_run_does_not_say_the_number_of_a_run_its_reader_does_not_see() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    sb.ok(&[
        "run",
        "count",
        "--samplesheet",
        "data/samples.csv",
        "--header",
        "data/words.txt",
        "--reuse-from",
        "COUNT-1",
    ]);
    let server = sb.serve_with_logins(&sign_in);
    let numbers = async |email: &str| {
        let login = log_in(&server, email).await;
        let (status, run) = get(&server, Some(&login), "/api/v1/runs/COUNT-2").await;
        assert_eq!(status, StatusCode::OK, "{run}");
        assert!(run["reuse_from"].is_string(), "{run}");
        run["numbers"].clone()
    };
    // Priya, an admin, sees ATLAS. Lee is no member of it.
    let shown = numbers("priya@example.com").await;
    assert!(shown.to_string().contains("COUNT-1"), "{shown}");
    let hidden = numbers("lee@example.com").await;
    assert!(!hidden.to_string().contains("COUNT-1"), "{hidden}");
    // Nor does comparing them, or a run with itself, say it.
    let priya = log_in(&server, "priya@example.com").await;
    let lee = log_in(&server, "lee@example.com").await;
    let both = "/api/v1/runs/COUNT-2/compare/COUNT-1";
    let (status, c) = get(&server, Some(&priya), both).await;
    assert_eq!(status, StatusCode::OK, "{c}");
    assert_eq!(c["steps"]["report"]["status"], "reused", "{c}");
    for path in [both, "/api/v1/runs/COUNT-1/compare/COUNT-2"] {
        let (status, c) = get(&server, Some(&lee), path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{c}");
    }
    let (status, c) = get(&server, Some(&lee), "/api/v1/runs/COUNT-2/compare/COUNT-2").await;
    assert_eq!(status, StatusCode::OK, "{c}");
    assert!(c["steps"]["report"]["a_from"].is_string(), "{c}");
    assert!(!c["numbers"].to_string().contains("COUNT-1"), "{c}");
}

#[tokio::test]
async fn a_runs_entries_name_no_project_its_reader_does_not_see() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, None);
    // It was in analysis 1, in ATLAS, for a while, and signed off there.
    sb.ok(&["analyses", "add", "Batch 3", "--project", "ATLAS"]);
    sb.ok(&["runs", "file", "COUNT-1", "--analysis", "1"]);
    sb.ok(&["runs", "sign-off", "COUNT-1", "--accept"]);
    sb.ok(&["runs", "sign-off", "COUNT-1", "--clear"]);
    sb.ok(&["runs", "file", "COUNT-1", "--no-analysis"]);
    sb.ok(&["runs", "file", "COUNT-1", "--no-project"]);
    // Then it was signed off in an analysis that everyone sees.
    sb.ok(&["analyses", "add", "Open to all"]);
    sb.ok(&["runs", "file", "COUNT-1", "--analysis", "2"]);
    sb.ok(&["runs", "sign-off", "COUNT-1", "--accept"]);
    let server = sb.serve_with_logins(&sign_in);
    let entries = async |email: &str| {
        let login = log_in(&server, email).await;
        let path = "/api/v1/runs/COUNT-1/events";
        let (status, text) = get_text(&server, Some(&login), path).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        text
    };
    let count = |text: &str, kind: &str| text.matches(&format!(r#""type":"{kind}""#)).count();
    // Priya, an admin, sees ATLAS. Lee is no member of it.
    let all = entries("priya@example.com").await;
    assert!(all.contains(r#""project":"ATLAS""#), "{all}");
    assert_eq!(count(&all, "run_signed_off"), 3, "{all}");
    let lees = entries("lee@example.com").await;
    assert!(!lees.contains("ATLAS"), "{lees}");
    assert!(!lees.contains(r#""analysis":1"#), "{lees}");
    // The rest is all there.
    assert!(lees.contains(r#""analysis":2"#), "{lees}");
    assert_eq!(count(&lees, "run_signed_off"), 1, "{lees}");
    assert_eq!(count(&lees, "run_finished"), 1, "{lees}");
    // Moving an analysis adds nothing to its runs' entries. Once Lee sees
    // it, its sign-offs are for them too, or an open page would not update.
    sb.ok(&["analyses", "file", "1", "--no-project"]);
    let lees = entries("lee@example.com").await;
    assert!(!lees.contains("ATLAS"), "{lees}");
    assert_eq!(count(&lees, "run_signed_off"), 3, "{lees}");
}

#[tokio::test]
async fn runs_in_no_project_are_seen_by_everyone() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, None);
    let server = sb.serve_with_logins(&sign_in);
    let lee = log_in(&server, "lee@example.com").await;
    assert_eq!(listed(&server, &lee).await, ["COUNT-1"]);
    let (status, _) = get(&server, Some(&lee), "/api/v1/runs/COUNT-1").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn admins_see_every_project() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    let server = sb.serve_with_logins(&sign_in);
    // Priya is no member of ATLAS, which the operator added.
    let priya = log_in(&server, "priya@example.com").await;
    let (_, members) = get(&server, Some(&priya), "/api/v1/projects/ATLAS/members").await;
    assert_eq!(members, json!([]));
    assert_eq!(listed(&server, &priya).await, ["COUNT-1"]);
    let (status, _) = get(&server, Some(&priya), "/api/v1/runs/COUNT-1").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn only_an_admin_adds_members_and_whoever_adds_a_project_is_its_first() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let (status, _) = post(
        &server,
        Some(&sam),
        "/api/v1/projects/ATLAS/members",
        &json!({ "account": 2 }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let priya = log_in(&server, "priya@example.com").await;
    let (status, added) = post(
        &server,
        Some(&priya),
        "/api/v1/projects",
        &json!({ "name": "Client X", "key": "CLIENTX" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    let (_, members) = get(&server, Some(&priya), "/api/v1/projects/CLIENTX/members").await;
    let numbers: Vec<u64> = members
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["number"].as_u64().unwrap())
        .collect();
    assert_eq!(numbers, [1], "{members}");
    // Sam is not a member, so does not see it.
    let (_, projects) = get(&server, Some(&sam), "/api/v1/projects").await;
    assert!(
        projects
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["key"] != "CLIENTX"),
        "{projects}"
    );
}

#[tokio::test]
async fn a_file_is_fetched_only_by_someone_who_can_see_a_run_that_made_or_read_it() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let (_, view) = get(&server, Some(&priya), "/api/v1/runs/COUNT-1").await;
    let made = view["steps"]
        .as_object()
        .unwrap()
        .values()
        .find_map(|s| s["outputs"][0]["digest"].as_str())
        .unwrap_or_else(|| panic!("{view}"))
        .to_owned();
    // An input the run read: a stored file's fingerprint is its BLAKE3 hash.
    let read =
        core_types::Digest::of_blob(&std::fs::read(sb.abs("data/words.txt")).unwrap()).to_hex();
    let lee = log_in(&server, "lee@example.com").await;
    let digests = [made, read];
    for d in &digests {
        for path in [
            format!("/api/v1/files/{d}"),
            format!("/api/v1/files/{d}/provenance"),
        ] {
            let (status, body) = get(&server, Some(&lee), &path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
            let (status, body) = get(&server, Some(&priya), &path).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
        }
        // Neither is a picture, which only someone who may see it is told.
        let path = format!("/api/v1/files/{d}/view");
        let (status, body) = get(&server, Some(&lee), &path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        let (status, _) = get(&server, None, &path).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        let (status, body) = get(&server, Some(&priya), &path).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{path}: {body}");
    }
    let res = http()
        .get(format!(
            "{}/api/v1/files/{}/download",
            server.base, digests[0]
        ))
        .header(COOKIE, format!("elrio_login={lee}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

/// The same files made first by a run Lee can't see, then by one Lee can: the
/// trace may not leave a history out because the hidden run showed it.
#[tokio::test]
async fn a_trace_is_complete_for_someone_who_sees_only_some_of_the_runs() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    run_in(&sb, None);
    let server = sb.serve_with_logins(&sign_in);
    let lee = log_in(&server, "lee@example.com").await;
    let (_, view) = get(&server, Some(&lee), "/api/v1/runs/COUNT-2").await;
    let report = view["steps"]["report"]["outputs"][0]["digest"]
        .as_str()
        .unwrap_or_else(|| panic!("{view}"));
    let path = format!("/api/v1/files/{report}/provenance?recursive=true");
    let (_, p) = get(&server, Some(&lee), &path).await;
    let made = p["producers"].as_array().unwrap();
    assert_eq!(made.len(), 1, "only the run Lee sees: {p}");
    assert_eq!(made[0]["run_id"], view["run_id"]);
    let counts = made[0]["inputs"]["counts"]["items"].as_array().unwrap();
    assert!(!counts.is_empty(), "{p}");
    for item in counts {
        let by = item["provenance"]["producers"].as_array();
        let by = by.unwrap_or_else(|| panic!("no history for {item}"));
        assert_eq!(by.len(), 1, "{item}");
        assert_eq!(by[0]["run_id"], view["run_id"]);
    }
}

#[tokio::test]
async fn an_agent_sees_only_its_persons_projects() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    let server = sb.serve_with_logins(&sign_in);
    let lee = log_in(&server, "lee@example.com").await;
    let key = make_key(&server, &lee, "claude-code").await;
    let (status, _) = agent_get(&server, &key, "/api/v1/runs/COUNT-1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, runs) = agent_get(&server, &key, "/api/v1/runs").await;
    assert_eq!(runs, json!([]));
}

#[test]
fn elrio_projects_members_adds_lists_and_removes_members() {
    let sb = Sandbox::with_accounts();
    assert_eq!(
        sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]),
        "Sam Okafor is now a member of ATLAS.\n"
    );
    assert_eq!(
        sb.ok(&["projects", "members", "ATLAS", "add", "2"]),
        "Sam Okafor is already a member of ATLAS.\n"
    );
    assert_eq!(
        sb.ok(&["projects", "members", "ATLAS"]),
        "2  Sam Okafor  sam@example.com\n"
    );
    assert_eq!(
        sb.ok(&["projects", "members", "ATLAS", "remove", "sam@example.com"]),
        "Sam Okafor is no longer a member of ATLAS.\n"
    );
    assert_eq!(sb.ok(&["projects", "members", "ATLAS"]), "");
    let out = sb.elrio(&["projects", "members", "NOPE"]);
    assert!(!out.status.success());
}

/// `elrio login <address> [--agent <agent>] --no-browser`, with its settings in
/// `config`: the running command, and the page it asks the browser to open.
fn start_login(
    server: &Server,
    config: &Path,
    agent: Option<&str>,
) -> (Child, BufReader<std::process::ChildStderr>, reqwest::Url) {
    let address = server.base.as_str();
    let mut args = vec!["login", address, "--no-browser"];
    if let Some(a) = agent {
        args.extend(["--agent", a]);
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(&args)
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("XDG_CONFIG_HOME", config)
        // The operating system's keychain is tested on its own, in login.rs.
        .env("ELRIO_KEY_STORE", "file")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let page = loop {
        let mut line = String::new();
        assert!(stderr.read_line(&mut line).unwrap() > 0, "no page to open");
        if let Some(at) = line.find(&format!("{address}/agents/connect?")) {
            break reqwest::Url::parse(line[at..].trim()).unwrap();
        }
    };
    (child, stderr, page)
}

fn query(url: &reqwest::Url, name: &str) -> String {
    url.query_pairs()
        .find(|(k, _)| k == name)
        .unwrap_or_else(|| panic!("no {name} in {url}"))
        .1
        .into_owned()
}

/// What the browser does after the person presses Allow: asks the server
/// for a code, then takes it to the laptop.
async fn allow(server: &Server, login: &str, page: &reqwest::Url) -> reqwest::Response {
    let (status, handed) = post(
        server,
        Some(login),
        "/api/v1/keys/hand-off",
        &if page.query_pairs().any(|(k, v)| k == "as" && v == "person") {
            json!({ "agent": "command-line", "as_person": true, "challenge": query(page, "challenge") })
        } else {
            json!({ "agent": query(page, "agent"), "challenge": query(page, "challenge") })
        },
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{handed}");
    let mut done =
        reqwest::Url::parse(&format!("http://127.0.0.1:{}/done", query(page, "port"))).unwrap();
    done.query_pairs_mut()
        .append_pair("code", handed["code"].as_str().unwrap())
        .append_pair("state", &query(page, "state"));
    http().get(done).send().await.unwrap()
}

#[tokio::test]
async fn an_agent_gets_its_key_through_the_browser_and_elrio_mcp_uses_it() {
    use std::io::Write;
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let config = tempfile::tempdir().unwrap();
    let (child, mut stderr, page) = start_login(&server, config.path(), Some("claude-code"));
    assert_eq!(query(&page, "agent"), "claude-code");
    let answer = allow(&server, &sam, &page).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert!(
        answer
            .text()
            .await
            .unwrap()
            .contains("claude-code is connected"),
        "the browser says so"
    );
    let out = child.wait_with_output().unwrap();
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
    assert!(out.status.success(), "{rest}");
    assert!(
        rest.contains(&format!("claude-code is connected to {}", server.base)),
        "{rest}"
    );
    // Kept where only this person can read it.
    let file = config.path().join("elrio/keys.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    }
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved[&server.base]["agent"], "claude-code");
    let key = saved[&server.base]["key"].as_str().unwrap();
    let (status, _) = agent_get(&server, key, "/api/v1/runs").await;
    assert_eq!(status, StatusCode::OK);
    let (_, keys) = get(&server, Some(&sam), "/api/v1/keys").await;
    assert_eq!(keys[0]["agent"], "claude-code", "listed as Sam's: {keys}");

    // elrio mcp finds the key itself: nothing to paste.
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(["mcp", "--api", &server.base])
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("XDG_CONFIG_HOME", config.path())
        .env("ELRIO_KEY_STORE", "file")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let mut stdout = BufReader::new(mcp.stdout.take().unwrap());
    mcp_call(
        &mut stdin,
        &mut stdout,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "some-app", "version": "1" }
        }),
    );
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    let runs = mcp_call(
        &mut stdin,
        &mut stdout,
        2,
        "tools/call",
        json!({ "name": "list_runs", "arguments": {} }),
    );
    assert_ne!(runs["result"]["isError"], true, "{runs}");
    drop(stdin);
    let _ = mcp.kill();
    let _ = mcp.wait();
}

/// A load balancer that checks sign-ins as AWS's does (ARCHITECTURE.md
/// §14.7): a request with `Authorization: Bearer` needs an access token the
/// sign-in service gave a laptop, and any other needs the browser's cookie.
/// Returns its address and the port that it passes requests on to.
async fn load_balancer() -> (String, u16) {
    use axum::body::Body;
    use axum::extract::Request;
    use axum::response::{IntoResponse, Response};
    let port = free_port();
    let app = axum::Router::new().fallback(move |req: Request| async move {
        let (parts, body) = req.into_parts();
        let header = |n: &str| {
            parts
                .headers
                .get(n)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
        };
        let let_in = match header("authorization").strip_prefix("Bearer ") {
            Some(token) => testkit::sign_in::lets_a_laptop_in(token),
            None => header("cookie").contains("AWSELBAuthSessionCookie-0="),
        };
        if !let_in {
            return (StatusCode::UNAUTHORIZED, "stopped by the load balancer").into_response();
        }
        let path = parts.uri.path_and_query().unwrap().as_str();
        let res = http()
            .request(
                parts.method.clone(),
                format!("http://127.0.0.1:{port}{path}"),
            )
            .headers(parts.headers.clone())
            .body(axum::body::to_bytes(body, usize::MAX).await.unwrap())
            .send()
            .await
            .unwrap();
        let mut out = Response::builder().status(res.status());
        *out.headers_mut().unwrap() = res.headers().clone();
        out.body(Body::from_stream(res.bytes_stream())).unwrap()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (address, port)
}

/// `elrio serve` behind `load_balancer`.
async fn serve_behind_a_load_balancer(sb: &Sandbox, sign_in: &testkit::sign_in::SignIn) -> Server {
    let (address, port) = load_balancer().await;
    let mut server = sb
        .try_serve(&[
            "serve",
            "--listen",
            &format!("127.0.0.1:{port}"),
            "--allow-launch",
            "--allow-process-steps",
            "--sign-in",
            &sign_in.issuer,
            "--sign-in-client",
            testkit::sign_in::CLIENT_ID,
            "--sign-in-front",
            testkit::sign_in::COMMAND_LINE_CLIENT,
            "--address",
            &address,
        ])
        .unwrap();
    server.base = address;
    server
}

/// Allows a login in the browser, and follows it through the sign-in service
/// until the laptop has its answer.
async fn allow_through_the_service(
    server: &Server,
    login: &str,
    page: &reqwest::Url,
) -> reqwest::Response {
    let as_person = page.query_pairs().any(|(k, v)| k == "as" && v == "person");
    let mut body = json!({ "challenge": query(page, "challenge"), "agent": "command-line" });
    if as_person {
        body["as_person"] = json!(true);
    } else {
        body["agent"] = json!(query(page, "agent"));
    }
    let (status, handed) = post(server, Some(login), "/api/v1/keys/hand-off", &body).await;
    assert_eq!(status, StatusCode::CREATED, "{handed}");
    let mut done =
        reqwest::Url::parse(&format!("http://127.0.0.1:{}/done", query(page, "port"))).unwrap();
    done.query_pairs_mut()
        .append_pair("code", handed["code"].as_str().unwrap())
        .append_pair("state", &query(page, "state"))
        .append_pair("issuer", handed["front"]["issuer"].as_str().unwrap())
        .append_pair("client", handed["front"]["client"].as_str().unwrap());
    let sent_on = http().get(done).send().await.unwrap();
    assert_eq!(sent_on.status(), StatusCode::FOUND);
    // Someone signed in there already is sent straight back.
    let mut there = reqwest::Url::parse(&location(&sent_on)).unwrap();
    there.set_path("/approve");
    there
        .query_pairs_mut()
        .append_pair("email", "sam@example.com");
    let back = http().get(there).send().await.unwrap();
    http().get(location(&back)).send().await.unwrap()
}

// The load balancer answers while the test waits for a command.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elrio_login_gets_the_command_line_past_a_load_balancer_that_checks_sign_ins() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = serve_behind_a_load_balancer(&sb, &sign_in).await;
    let sam = log_in(&server, "sam@example.com").await;
    let config = tempfile::tempdir().unwrap();
    let runs = || {
        Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args(["--api", &server.base, "runs"])
            .env_clear()
            .env("PATH", "/bin:/usr/bin")
            .env("XDG_CONFIG_HOME", config.path())
            .env("ELRIO_KEY_STORE", "file")
            .output()
            .unwrap()
    };
    assert!(!runs().status.success(), "nobody signed in yet");

    let (child, mut stderr, page) = start_login(&server, config.path(), None);
    let answer = allow_through_the_service(&server, &sam, &page).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let out = child.wait_with_output().unwrap();
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
    assert!(out.status.success(), "{rest}");

    // A new process has only what renews the sign-in, and gets through.
    let out = runs();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // An elrio key alone stops at the load balancer.
    let key = make_key(&server, &sam, "claude-code").await;
    let alone = http()
        .get(format!("{}/api/v1/runs", server.base))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(alone.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(alone.text().await.unwrap(), "stopped by the load balancer");
    // And a sign-in at the service alone stops at elrio.
    let token = http()
        .get(format!("{}/api/v1/runs", server.base))
        .bearer_auth("stand-in.laptop.0")
        .send()
        .await
        .unwrap();
    assert_eq!(token.status(), StatusCode::UNAUTHORIZED);
    assert_ne!(token.text().await.unwrap(), "stopped by the load balancer");
}

// The load balancer answers while the test waits for a command.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elrio_mcp_gets_past_a_load_balancer_that_checks_sign_ins() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = serve_behind_a_load_balancer(&sb, &sign_in).await;
    let sam = log_in(&server, "sam@example.com").await;
    let config = tempfile::tempdir().unwrap();
    let (child, _stderr, page) = start_login(&server, config.path(), Some("claude-code"));
    allow_through_the_service(&server, &sam, &page).await;
    assert!(child.wait_with_output().unwrap().status.success());
    mcp_asks_to_start(&server, config.path(), &["--agent", "claude-code"]);
    let asked = requests_of(&server, &sam).await;
    assert_eq!(asked.len(), 1, "{asked:?}");
}

// The load balancer answers while the test waits for a command.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signing_out_ends_the_load_balancers_sign_in_too() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = serve_behind_a_load_balancer(&sb, &sign_in).await;
    let sam = log_in(&server, "sam@example.com").await;
    let res = http()
        .post(format!("{}/api/v1/sign-out", server.base))
        .header(COOKIE, format!("elrio_login={sam}; {LET_IN}"))
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    assert_eq!(
        set_cookie(&res, "AWSELBAuthSessionCookie-0").as_deref(),
        Some("")
    );
}

#[tokio::test]
async fn elrio_login_stops_when_the_person_cancels_in_the_browser() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let config = tempfile::tempdir().unwrap();
    let (child, mut stderr, page) = start_login(&server, config.path(), Some("claude-code"));
    let port = query(&page, "port");
    // Another page's answer, without this login's state, is refused.
    let wrong = http()
        .get(format!(
            "http://127.0.0.1:{port}/done?code=x&state=not-this-one"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
    let cancelled = http()
        .get(format!(
            "http://127.0.0.1:{port}/done?error=cancelled&state={}",
            query(&page, "state")
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled.status(), StatusCode::OK);
    let out = child.wait_with_output().unwrap();
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
    assert!(!out.status.success());
    assert!(rest.contains("cancelled in the browser"), "{rest}");
    assert!(!config.path().join("elrio/keys.json").exists());
}

#[tokio::test]
async fn a_key_is_handed_over_only_to_a_logged_in_person_and_collected_once() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let challenge = engine::accounts::challenge(&"d".repeat(64));
    let body = json!({ "agent": "claude-code", "challenge": challenge });
    let (status, _) = post(&server, None, "/api/v1/keys/hand-off", &body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // An agent cannot hand itself, or another agent, a key.
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let (status, answer) = agent_post(&server, &key, "/api/v1/keys/hand-off", &body).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");

    let (status, handed) = post(&server, Some(&sam), "/api/v1/keys/hand-off", &body).await;
    assert_eq!(status, StatusCode::CREATED, "{handed}");
    let code = handed["code"].as_str().unwrap();
    // Collecting needs no login, but the verifier only the laptop knows.
    let (status, refused) = post(
        &server,
        None,
        "/api/v1/keys/collect",
        &json!({ "code": code, "verifier": "e".repeat(64) }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("elrio login"),
        "{refused}"
    );
    let (status, _) = post(
        &server,
        None,
        "/api/v1/keys/collect",
        &json!({ "code": code, "verifier": "d".repeat(64) }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a code has one try");

    let (_, handed) = post(&server, Some(&sam), "/api/v1/keys/hand-off", &body).await;
    let collect = json!({ "code": handed["code"], "verifier": "d".repeat(64) });
    let (status, made) = post(&server, None, "/api/v1/keys/collect", &collect).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["key"]["agent"], "claude-code");
    let (status, _) = post(&server, None, "/api/v1/keys/collect", &collect).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "collected once");
}

/// Moves the end of every key of `agent` to `ms`, as if time had passed.
async fn key_ends_at(sb: &Sandbox, agent: &str, ms: i64) {
    let (client, conn) = tokio_postgres::connect(&sb.db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    client
        .execute(
            "UPDATE elrio_agent_keys SET expires_ms = $1 WHERE agent = $2",
            &[&ms, &agent],
        )
        .await
        .unwrap();
}

fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

#[tokio::test]
async fn an_ended_key_says_to_run_elrio_login_again() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let (_, keys) = get(&server, Some(&sam), "/api/v1/keys").await;
    let made = keys[0]["created_ms"].as_i64().unwrap();
    assert_eq!(
        keys[0]["expires_ms"].as_i64().unwrap() - made,
        30 * 24 * 60 * 60 * 1000,
        "30 days"
    );
    key_ends_at(&sb, "claude-code", now_ms() - 1).await;
    let (status, body) = agent_get(&server, &key, "/api/v1/runs").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let why = body["error"].as_str().unwrap();
    assert!(why.contains("claude-code's key ended on"), "{why}");
    assert!(
        why.contains(&format!("elrio login {} --agent claude-code", server.base)),
        "{why}"
    );
}

#[tokio::test]
async fn an_agent_is_told_in_its_keys_last_5_days() {
    use std::io::Write;
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let day = 24 * 60 * 60 * 1000;
    // Six days left: nothing to say.
    key_ends_at(&sb, "claude-code", now_ms() + 6 * day).await;
    let res = http()
        .get(format!("{}/api/v1/runs", server.base))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert!(res.headers().get("elrio-key-ends").is_none());
    // Two days left: every answer says when.
    let ends = now_ms() + 2 * day;
    key_ends_at(&sb, "claude-code", ends).await;
    let res = http()
        .get(format!("{}/api/v1/runs", server.base))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()
            .get("elrio-key-ends")
            .unwrap()
            .to_str()
            .unwrap(),
        ends.to_string()
    );
    // And elrio mcp passes it on to the person, with what to do.
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(["mcp", "--api", &server.base])
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("ELRIO_KEY", &key)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let mut stdout = BufReader::new(mcp.stdout.take().unwrap());
    mcp_call(
        &mut stdin,
        &mut stdout,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "some-app", "version": "1" }
        }),
    );
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    let runs = mcp_call(
        &mut stdin,
        &mut stdout,
        2,
        "tools/call",
        json!({ "name": "list_runs", "arguments": {} }),
    );
    let texts: Vec<&str> = runs["result"]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect();
    let note = texts
        .iter()
        .find(|t| t.contains("key ends on"))
        .unwrap_or_else(|| panic!("{runs}"));
    assert!(
        note.contains(&format!("elrio login {} --agent claude-code", server.base)),
        "{note}"
    );
    drop(stdin);
    let _ = mcp.kill();
    let _ = mcp.wait();
}

/// Who the catalogue's history says added this version of `count`.
fn added_by(sb: &Sandbox, version: &str) -> Value {
    let history: Value =
        serde_json::from_str(&sb.ok(&["--json", "pipelines", "history", "count"])).unwrap();
    history
        .as_array()
        .unwrap()
        .iter()
        .map(|row| &row["event"])
        .find(|e| e["type"] == "version_added" && e["version"] == version)
        .unwrap_or_else(|| panic!("{version} not in {history}"))["by"]
        .clone()
}

/// The version `count` 2.0 from git, as `elrio serve` is asked to add it.
fn new_version(source: &str) -> Value {
    json!({ "name": "count", "version": "2.0", "source": source })
}

#[tokio::test]
async fn only_an_admin_adds_a_pipeline_version_on_the_web() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let source = sb.git_source();
    let server = sb.serve_with_logins_and(&sign_in, &["--allow-catalogue"], &[]);
    // Sam may start runs, but not publish what others launch.
    let sam = log_in(&server, "sam@example.com").await;
    let (status, body) = post(
        &server,
        Some(&sam),
        "/api/v1/pipelines",
        &new_version(&source),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("only an admin"),
        "{body}"
    );
    let (status, _) = get(&server, Some(&sam), "/api/v1/pipelines/count/2.0").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Priya is an admin: added at once, and the history names her.
    let priya = log_in(&server, "priya@example.com").await;
    let (status, added) = post(
        &server,
        Some(&priya),
        "/api/v1/pipelines",
        &new_version(&source),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    assert_eq!(added["version"], "2.0", "{added}");
    let (status, _) = get(&server, Some(&priya), "/api/v1/pipelines/count/2.0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        added_by(&sb, "2.0"),
        json!({ "type": "account", "account": 1 })
    );
}

#[tokio::test]
async fn an_agents_new_pipeline_version_waits_for_a_persons_yes() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let source = sb.git_source();
    let server = sb.serve_with_logins_and(&sign_in, &["--allow-catalogue"], &[]);
    let priya = log_in(&server, "priya@example.com").await;
    let key = make_key(&server, &priya, "claude-code").await;
    let (status, waiting) =
        agent_post(&server, &key, "/api/v1/pipelines", &new_version(&source)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{waiting}");
    assert!(
        waiting["summary"]
            .as_str()
            .unwrap()
            .starts_with("claude-code asks to add count 2.0 from"),
        "{waiting}"
    );
    // Nothing is added until a person says yes.
    let (status, _) = get(&server, Some(&priya), "/api/v1/pipelines/count/2.0").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let request = waiting["request"].as_str().unwrap();
    let (status, answered) = post(
        &server,
        Some(&priya),
        &format!("/api/v1/requests/{request}/answer"),
        &json!({ "approved": true, "by": { "type": "prompt", "app": "the web" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    assert_eq!(answered["kind"], "add_version", "{answered}");
    let (status, _) = get(&server, Some(&priya), "/api/v1/pipelines/count/2.0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        added_by(&sb, "2.0"),
        json!({ "type": "agent", "name": "claude-code", "for_account": 1 })
    );
}

#[tokio::test]
async fn the_command_line_adds_a_version_once_its_person_approves_it_in_the_browser() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let source = sb.git_source();
    let server = sb.serve_with_logins_and(&sign_in, &["--allow-catalogue"], &[]);
    let priya = log_in(&server, "priya@example.com").await;
    let config = tempfile::tempdir().unwrap();
    let (child, mut stderr, page) = start_login(&server, config.path(), None);
    assert_eq!(query(&page, "as"), "person");
    let answer = allow(&server, &priya, &page).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let out = child.wait_with_output().unwrap();
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
    assert!(out.status.success(), "{rest}");
    assert!(
        rest.contains(&format!(
            "This command line is signed in to {} as Priya Shah",
            server.base
        )),
        "{rest}"
    );
    // Listed with Priya's keys, as the command line acting as her.
    let (_, keys) = get(&server, Some(&priya), "/api/v1/keys").await;
    assert_eq!(keys[0]["as_person"], true, "{keys}");
    // elrio pipelines add --api asks with it, and waits for Priya's click.
    let (add, mut said, request) = add_from_command_line(&sb, &server, config.path(), &source);
    assert!(
        !sb.ok(&["pipelines"]).contains("2.0"),
        "nothing is added yet"
    );
    // Omar is an admin too, but only Priya knows whether she typed it.
    sb.ok(&[
        "accounts",
        "add",
        "omar@example.com",
        "--name",
        "Omar Haddad",
        "--role",
        "admin",
    ]);
    let omar = log_in(&server, "omar@example.com").await;
    let path = format!("/api/v1/requests/{request}/answer");
    let (status, body) = post(&server, Some(&omar), &path, &json!({ "approved": true })).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = post(&server, Some(&priya), &path, &json!({ "approved": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let out = add.wait_with_output().unwrap();
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut said, &mut rest).unwrap();
    assert!(out.status.success(), "{rest}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("added count 2.0"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(
        added_by(&sb, "2.0"),
        json!({ "type": "account", "account": 1 })
    );
    // An agent on this laptop never picks up the command line's key.
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(config.path().join("elrio/keys.json")).unwrap(),
    )
    .unwrap();
    assert!(saved.get(&server.base).is_none(), "{saved}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_with_only_a_login_sees_what_its_person_may_see() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    // The server's own runs start there, whatever its settings name.
    let elsewhere = [("ELRIO_API", "http://127.0.0.1:1")];
    let server = sb.serve_with_logins_and(&sign_in, &[], &elsewhere);
    let sam = log_in(&server, "sam@example.com").await;
    let (status, started) = start_run(&server, &sam).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let run = started["run_id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !sb.elrio(&["watch", &run]).status.success() {
        assert!(Instant::now() < deadline, "the run did not succeed");
        std::thread::sleep(Duration::from_millis(100));
    }
    sb.ok(&["runs", "file", "COUNT-1", "--project", "ATLAS"]);

    let empty = tempfile::tempdir().unwrap();
    let laptop = |config: &Path, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args(["--db", "postgres://nobody@127.0.0.1:1/none"])
            .args(args)
            .current_dir(empty.path())
            .env("HOME", empty.path())
            .env("ELRIO_API", &server.base)
            .env("XDG_CONFIG_HOME", config)
            .env("ELRIO_KEY_STORE", "file")
            .output()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let sign_in_first = format!("run `elrio login {}`", server.base);
    let (code, _, said) = laptop(empty.path(), &["runs"]);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains(&sign_in_first), "{said}");

    // Lee is no member of ATLAS, so its run does not seem to exist.
    let lee = log_in(&server, "lee@example.com").await;
    let config = command_line_as(&server, &lee).await;
    assert_eq!(
        laptop(config.path(), &["runs"]),
        (Some(0), String::new(), String::new())
    );
    assert_eq!(laptop(config.path(), &["projects"]).1, "");
    for args in [
        &["status", "--run", "COUNT-1"][..],
        &["watch", "COUNT-1"],
        &["logs", "report", "--run", "COUNT-1"],
        &["compare", "COUNT-1", "COUNT-1"],
    ] {
        let (code, shown, said) = laptop(config.path(), args);
        assert_eq!((code, shown.as_str()), (Some(2), ""), "{args:?}");
        assert!(said.contains("no run COUNT-1"), "{args:?}: {said}");
    }
    sb.ok(&["projects", "members", "ATLAS", "add", "lee@example.com"]);
    let (_, shown, said) = laptop(config.path(), &["runs"]);
    assert!(shown.starts_with("COUNT-1 "), "{shown}{said}");
    let (code, shown, _) = laptop(config.path(), &["watch", "COUNT-1"]);
    assert_eq!(code, Some(0));
    assert!(shown.ends_with("Succeeded\n"), "{shown}");

    // Nearly over, then over: it says how to get another login.
    let ends = |ms: i64| {
        testkit::sql(
            &sb.db,
            &format!(
                "UPDATE elrio_agent_keys SET expires_ms = extract(epoch FROM now()) * 1000 + {ms}"
            ),
        );
    };
    ends(60_000);
    let (code, _, said) = laptop(config.path(), &["runs"]);
    assert_eq!(code, Some(0));
    assert!(said.contains("this command line's login ends on"), "{said}");
    assert_eq!(said.lines().count(), 1, "once: {said}");
    ends(-1000);
    let (code, _, said) = laptop(config.path(), &["runs"]);
    assert_eq!(code, Some(2));
    assert!(said.contains(&sign_in_first), "{said}");
    assert!(!said.contains("--agent"), "{said}");
}

/// Starts `elrio pipelines add count 2.0 --api` with the key in `config`,
/// and returns it once it waits, with the request it waits for.
#[allow(clippy::zombie_processes)] // the caller waits for it
fn add_from_command_line(
    sb: &Sandbox,
    server: &Server,
    config: &Path,
    source: &str,
) -> (
    std::process::Child,
    BufReader<std::process::ChildStderr>,
    String,
) {
    let mut child = sb
        .cmd(&[
            "pipelines",
            "add",
            "count",
            source,
            "--version",
            "2.0",
            "--api",
            &server.base,
            "--no-browser",
        ])
        .env("XDG_CONFIG_HOME", config)
        .env("ELRIO_KEY_STORE", "file")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(child.stderr.take().unwrap());
    let mut all = String::new();
    loop {
        let mut line = String::new();
        assert!(said.read_line(&mut line).unwrap() > 0, "it ended: {all}");
        all.push_str(&line);
        if let Some((_, id)) = line.split_once("/requests?request=") {
            return (child, said, id.trim().to_owned());
        }
    }
}

#[tokio::test]
async fn declining_in_the_browser_adds_nothing_from_the_command_line() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let source = sb.git_source();
    let server = sb.serve_with_logins_and(&sign_in, &["--allow-catalogue"], &[]);
    let priya = log_in(&server, "priya@example.com").await;
    let config = command_line_as(&server, &priya).await;
    let (add, _said, request) = add_from_command_line(&sb, &server, config.path(), &source);
    let path = format!("/api/v1/requests/{request}/answer");
    let (status, body) = post(&server, Some(&priya), &path, &json!({ "approved": false })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!add.wait_with_output().unwrap().status.success());
    assert!(!sb.ok(&["pipelines"]).contains("2.0"));
}

/// An agent on the laptop can use the command line's login, so that login
/// does nothing alone that an agent would need a person for.
#[tokio::test]
async fn the_command_lines_login_cannot_approve_make_keys_start_runs_or_manage_people() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let source = sb.git_source();
    let server = sb.serve_with_logins_and(&sign_in, &["--allow-catalogue"], &[]);
    let priya = log_in(&server, "priya@example.com").await;
    let config = command_line_as(&server, &priya).await;
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(config.path().join("elrio/keys.json")).unwrap(),
    )
    .unwrap();
    let key = saved[format!("command-line {}", server.base)]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    // It reads as Priya.
    let (status, _) = agent_get(&server, &key, "/api/v1/runs").await;
    assert_eq!(status, StatusCode::OK);
    // It asks to add a version, and cannot approve that itself.
    let (status, asked) =
        agent_post(&server, &key, "/api/v1/pipelines", &new_version(&source)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    let answer = format!(
        "/api/v1/requests/{}/answer",
        asked["request"].as_str().unwrap()
    );
    // A run that would start if Priya pressed Start on the web.
    let (_, preview) = post(
        &server,
        Some(&priya),
        "/api/v1/launches/preview",
        &json!({ "pipeline": "count" }),
    )
    .await;
    for (path, body) in [
        (answer.as_str(), json!({ "approved": true })),
        ("/api/v1/keys", json!({ "agent": "claude-code" })),
        (
            "/api/v1/keys/hand-off",
            json!({ "agent": "claude-code", "challenge": "0".repeat(64) }),
        ),
        ("/api/v1/runs", json!({ "preview": preview["preview"] })),
        (
            "/api/v1/accounts",
            json!({ "email": "eve@example.com", "name": "Eve", "role": "admin" }),
        ),
        ("/api/v1/accounts/3/role", json!({ "role": "admin" })),
        (
            "/api/v1/projects/ATLAS/members",
            json!({ "account": "lee@example.com" }),
        ),
        ("/api/v1/projects", json!({ "name": "Client X" })),
    ] {
        let (status, said) = agent_post(&server, &key, path, &body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {said}");
        assert!(
            said["error"].as_str().unwrap().contains("on the web"),
            "{path}: {said}"
        );
    }
}

#[tokio::test]
async fn without_signing_in_the_command_line_is_told_how() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let source = sb.git_source();
    let server = sb.serve_with_logins_and(&sign_in, &["--allow-catalogue"], &[]);
    let config = tempfile::tempdir().unwrap();
    let add = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args([
            "--store",
            sb.dir.path().join("store").to_str().unwrap(),
            "--db",
            &sb.db,
        ])
        .args([
            "pipelines",
            "add",
            "count",
            &source,
            "--version",
            "2.0",
            "--api",
            &server.base,
        ])
        .env("XDG_CONFIG_HOME", config.path())
        .env("ELRIO_KEY_STORE", "file")
        .output()
        .unwrap();
    assert!(!add.status.success());
    let err = String::from_utf8_lossy(&add.stderr);
    assert!(
        err.contains(&format!("elrio login {}", server.base)),
        "{err}"
    );
}

// ---- Upgrades (ARCHITECTURE.md §14.7) ----

/// Signs a command line in as the person logged in with `login`; the
/// folder holding its key.
async fn command_line_as(server: &Server, login: &str) -> tempfile::TempDir {
    let config = tempfile::tempdir().unwrap();
    let (child, mut stderr, page) = start_login(server, config.path(), None);
    let answer = allow(server, login, &page).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let out = child.wait_with_output().unwrap();
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
    assert!(out.status.success(), "{rest}");
    config
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_refuses_someone_who_is_not_an_admin_of_the_install() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins_and(&sign_in, &[], &[]);
    let sam = log_in(&server, "sam@example.com").await;
    let config = command_line_as(&server, &sam).await;
    // Sam may start runs, but is not an admin: refused before anything in
    // AWS is read or changed (no AWS login is given here at all).
    let out = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(["cloud", "upgrade", "--api", &server.base, "--yes"])
        .env("XDG_CONFIG_HOME", config.path())
        .env("ELRIO_KEY_STORE", "file")
        .env("AWS_CONFIG_FILE", "/nonexistent")
        .env("AWS_SHARED_CREDENTIALS_FILE", "/nonexistent")
        .env_remove("AWS_PROFILE")
        .env_remove("AWS_ACCESS_KEY_ID")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "only an admin of {} can upgrade it, and Sam Okafor's role is launch",
            server.base
        )),
        "{stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_does_not_answer_is_upgraded_only_with_repair() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins_and(&sign_in, &[], &[]);
    let sam = log_in(&server, "sam@example.com").await;
    let config = command_line_as(&server, &sam).await;
    // No AWS login is given, so getting past the check ends there.
    let upgrade = |api: &str, extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args(["cloud", "upgrade", "--region", "us-east-1", "--yes"])
            .args(["--api", api])
            .args(extra)
            .env("XDG_CONFIG_HOME", config.path())
            .env("ELRIO_KEY_STORE", "file")
            .env("AWS_CONFIG_FILE", "/nonexistent")
            .env("AWS_SHARED_CREDENTIALS_FILE", "/nonexistent")
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .env_remove("AWS_PROFILE")
            .env_remove("AWS_ACCESS_KEY_ID")
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    // Nothing listens on port 1.
    let gone = "http://127.0.0.1:1";
    let said = upgrade(gone, &[]);
    assert!(said.contains("cannot reach http://127.0.0.1:1"), "{said}");
    assert!(said.contains("elrio cloud upgrade --repair"), "{said}");
    let said = upgrade(gone, &["--repair"]);
    assert!(said.contains("cannot read your AWS login"), "{said}");
    // A server that answers says who is an admin, repair or not.
    let said = upgrade(&server.base, &["--repair"]);
    assert!(said.contains("Sam Okafor's role is launch"), "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn down_refuses_someone_who_is_not_an_admin_of_the_install() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins_and(&sign_in, &[], &[]);
    let sam = log_in(&server, "sam@example.com").await;
    let config = command_line_as(&server, &sam).await;
    // Sam may start runs, but is not an admin: refused before anything in
    // AWS is read or changed (no AWS login is given here at all).
    let out = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(["cloud", "down", "--api", &server.base, "--yes"])
        .env("XDG_CONFIG_HOME", config.path())
        .env("ELRIO_KEY_STORE", "file")
        .env("AWS_CONFIG_FILE", "/nonexistent")
        .env("AWS_SHARED_CREDENTIALS_FILE", "/nonexistent")
        .env_remove("AWS_PROFILE")
        .env_remove("AWS_ACCESS_KEY_ID")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "only an admin of {} can take it down, and Sam Okafor's role is launch",
            server.base
        )),
        "{stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upgrade_is_kept_in_the_installs_history() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins_and(&sign_in, &[], &[]);
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    // The server says which version it runs.
    let (_, p) = get(&server, Some(&priya), "/api/v1/permissions").await;
    assert_eq!(p["version"], core_types::VERSION);
    let upgrade = json!({ "from": "0.1.230", "to": core_types::VERSION });
    // Only an admin records an upgrade.
    let (status, _) = post(&server, Some(&sam), "/api/v1/install/upgrades", &upgrade).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Only to the version the server runs now.
    let (status, body) = post(
        &server,
        Some(&priya),
        "/api/v1/install/upgrades",
        &json!({ "from": "0.1.230", "to": "9.9.9" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = post(&server, Some(&priya), "/api/v1/install/upgrades", &upgrade).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // Anyone may read them, newest first, with who upgraded.
    let (status, list) = get(&server, Some(&sam), "/api/v1/install/upgrades").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list[0]["from"], "0.1.230");
    assert_eq!(list[0]["to"], core_types::VERSION);
    assert_eq!(list[0]["by"], json!({ "type": "account", "account": 1 }));
    assert!(list[0]["ts_ms"].as_i64().unwrap() > 0);
}

#[tokio::test]
async fn taking_an_install_down_and_bringing_it_back_is_kept_in_its_history() {
    // `elrio cloud down` records it before the server goes; `elrio cloud
    // up` once it answers again (ARCHITECTURE.md §14.7).
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins_and(&sign_in, &[], &[]);
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let down = json!({ "change": "down", "version": core_types::VERSION });
    // Only an admin.
    let (status, _) = post(&server, Some(&sam), "/api/v1/install/changes", &down).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Only on the version the server runs.
    let (status, body) = post(
        &server,
        Some(&priya),
        "/api/v1/install/changes",
        &json!({ "change": "up", "version": "9.9.9" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = post(&server, Some(&priya), "/api/v1/install/changes", &down).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["change"], "down");
    assert_eq!(body["by"], json!({ "type": "account", "account": 1 }));
    let up = json!({ "change": "up", "version": core_types::VERSION });
    let (status, body) = post(&server, Some(&priya), "/api/v1/install/changes", &up).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // The install's history says both, oldest first.
    let text = sb.ok(&["store", "history"]);
    let down_at = text.find("took the machines down").expect("down kept");
    let up_at = text.find("brought the machines back").expect("up kept");
    assert!(down_at < up_at, "{text}");
}

// ---- What a login can reach ----

#[tokio::test]
async fn a_launch_cannot_read_files_on_the_server_itself() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    // Not even an admin, whose run would copy the file into the results.
    for email in ["sam@example.com", "priya@example.com"] {
        let login = log_in(&server, email).await;
        let secret = sb.abs("data/words.txt");
        for launch in [
            json!({ "pipeline": "count", "options": { "header": secret } }),
            json!({ "pipeline": "count", "options": { "header": "data/words.txt" } }),
            json!({ "pipeline": "count", "options": { "header": format!("file://{secret}") } }),
            json!({ "pipeline": "count", "options": { "samplesheet": sb.abs("data/samples.csv") } }),
            json!({ "pipeline": "count", "tables": { "samplesheet": format!("sample,text\nfirst,{secret}\n") } }),
            json!({ "pipeline": "count", "tables": { "samplesheet": "sample,text\nfirst,../../data/words.txt\n" } }),
        ] {
            let (status, body) =
                post(&server, Some(&login), "/api/v1/launches/preview", &launch).await;
            assert!(status.is_client_error(), "{launch}: {status} {body}");
            assert!(
                body.to_string().contains("only s3:// files"),
                "{launch}: {body}"
            );
        }
    }
    // The pipeline's own files, which an admin published, still work.
    let sam = log_in(&server, "sam@example.com").await;
    let (status, body) = start_run(&server, &sam).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn a_launch_cannot_reuse_a_run_its_person_does_not_see() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    {
        let reuse = json!({ "reuse_from": "COUNT-1" });
        let launch = json!({ "pipeline": "count", "reuse": reuse });
        let path = "/api/v1/launches/preview";
        let (status, body) = post(&server, Some(&sam), path, &launch).await;
        assert!(status.is_client_error(), "{status} {body}");
        assert!(body.to_string().contains("no run COUNT-1"), "{body}");
        let (status, body) = post(&server, Some(&priya), path, &launch).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

#[tokio::test]
async fn only_a_catalogue_pipeline_is_opened_never_a_folder_on_the_server() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let on_disk = sb.abs("pipelines/count").replace('/', "%2F");
    let table = format!("/api/v1/tables/from-folder?pipeline={on_disk}&location=s3://lab/x/");
    let (status, body) = get(&server, Some(&sam), &table).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("in the catalogue"), "{body}");
    let build = format!("/api/v1/pipelines/{on_disk}/1.0/builds");
    let (status, body) = post(&server, Some(&sam), &build, &json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("in the catalogue"), "{body}");
}

/// The requests a person sees, as the JSON the page gets.
async fn requests_of(server: &Server, login: &str) -> Vec<Value> {
    let (_, r) = get(server, Some(login), "/api/v1/requests").await;
    r.as_array().unwrap_or_else(|| panic!("{r}")).clone()
}

#[tokio::test]
async fn an_agents_request_in_a_project_is_seen_and_answered_only_by_its_members() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    for (email, name) in [
        ("ana@example.com", "Ana Ruiz"),
        ("kim@example.com", "Kim Lund"),
    ] {
        sb.ok(&["accounts", "add", email, "--name", name, "--role", "launch"]);
    }
    for email in ["sam@example.com", "ana@example.com"] {
        sb.ok(&["projects", "members", "ATLAS", "add", email]);
    }
    sb.ok(&["analyses", "add", "Batch 3", "--project", "ATLAS"]);
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let ana = log_in(&server, "ana@example.com").await;
    let kim = log_in(&server, "kim@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    // In the project itself, and through an analysis in it.
    for place in [json!({ "project": "ATLAS" }), json!({ "analysis": 1 })] {
        let (_, preview) = agent_post(
            &server,
            &key,
            "/api/v1/launches/preview",
            &json!({ "pipeline": "count" }),
        )
        .await;
        let mut start = place.clone();
        start["preview"] = preview["preview"].clone();
        let (status, waiting) = agent_post(&server, &key, "/api/v1/runs", &start).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{waiting}");
        // Kim may start runs, but is no member of ATLAS.
        assert_eq!(requests_of(&server, &kim).await, Vec::<Value>::new());
        let path = format!(
            "/api/v1/requests/{}/answer",
            waiting["request"].as_str().unwrap()
        );
        for approved in [true, false] {
            let (status, body) =
                post(&server, Some(&kim), &path, &json!({ "approved": approved })).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        }
        assert_eq!(requests_of(&server, &ana).await[0]["state"], "waiting");
        let (status, body) = post(&server, Some(&ana), &path, &json!({ "approved": false })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        // Answered, it is still no business of Kim's.
        assert_eq!(requests_of(&server, &kim).await, Vec::<Value>::new());
        assert_eq!(requests_of(&server, &ana).await[0]["state"], "declined");
    }
}

#[tokio::test]
async fn an_agents_request_about_a_project_is_hidden_from_everyone_outside_it() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, None);
    sb.ok(&["analyses", "add", "Batch 3"]);
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let key = make_key(&server, &priya, "claude-code").await;
    // Sam sees the run and the analysis, but not the project they would go
    // to, nor a project an agent adds.
    for (path, body) in [
        (
            "/api/v1/runs/COUNT-1/project",
            json!({ "project": "ATLAS" }),
        ),
        ("/api/v1/analyses/1/project", json!({ "project": "ATLAS" })),
        ("/api/v1/projects", json!({ "name": "Client X" })),
    ] {
        let (status, said) = agent_post(&server, &key, path, &body).await;
        assert!(status.is_success(), "{path}: {said}");
    }
    assert_eq!(requests_of(&server, &sam).await, Vec::<Value>::new());
    assert_eq!(requests_of(&server, &priya).await.len(), 3);
    // Taken out of the project later, the request that names it stays hidden.
    let waiting = requests_of(&server, &priya).await;
    for r in waiting.iter().filter(|r| r["state"] == "waiting") {
        let path = format!("/api/v1/requests/{}/answer", r["request"].as_str().unwrap());
        let (status, body) = post(&server, Some(&priya), &path, &json!({ "approved": true })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, body) = post(
        &server,
        Some(&priya),
        "/api/v1/runs/COUNT-1/project",
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(requests_of(&server, &sam).await, Vec::<Value>::new());
}

#[tokio::test]
async fn two_agents_on_one_computer_keep_their_own_keys() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let config = tempfile::tempdir().unwrap();
    for agent in ["claude-code", "codex"] {
        let (child, mut stderr, page) = start_login(&server, config.path(), Some(agent));
        allow(&server, &sam, &page).await;
        let out = child.wait_with_output().unwrap();
        let mut rest = String::new();
        std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
        assert!(out.status.success(), "{rest}");
        assert!(
            rest.contains(&format!("elrio mcp --api {} --agent {agent}", server.base)),
            "{rest}"
        );
    }
    // Settings made before `--agent` name no agent: they stay the first's.
    for (args, name) in [
        (vec!["--agent", "codex"], "codex"),
        (vec!["--agent", "claude-code"], "claude-code"),
        (vec![], "claude-code"),
    ] {
        mcp_asks_to_start(&server, config.path(), &args);
        let requests = requests_of(&server, &sam).await;
        assert_eq!(
            requests[0]["by"],
            json!({ "type": "agent", "name": name, "for_account": 2 }),
            "{args:?}"
        );
    }
    // One that never logged in is told how, and borrows nobody's key.
    let out = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(["mcp", "--api", &server.base, "--agent", "cursor"])
        .env_remove("ELRIO_KEY")
        .env("XDG_CONFIG_HOME", config.path())
        .env("ELRIO_KEY_STORE", "file")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.contains(&format!("elrio login {} --agent cursor", server.base)),
        "{said}"
    );
}

/// `elrio mcp` with the keys in `config`, previewing and asking to start
/// `count`.
fn mcp_asks_to_start(server: &Server, config: &Path, args: &[&str]) {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(["mcp", "--api", &server.base])
        .args(args)
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("XDG_CONFIG_HOME", config)
        .env("ELRIO_KEY_STORE", "file")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let hello = json!({
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": { "name": "some-app", "version": "1" }
    });
    mcp_call(&mut stdin, &mut stdout, 1, "initialize", hello);
    let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    writeln!(stdin, "{ready}").unwrap();
    let call = |name: &str, arguments: Value| json!({ "name": name, "arguments": arguments });
    let preview = mcp_call(
        &mut stdin,
        &mut stdout,
        2,
        "tools/call",
        call(
            "preview_launch",
            json!({ "pipeline": "count", "options": {} }),
        ),
    );
    let id = &preview["result"]["structuredContent"]["preview"];
    assert!(id.is_string(), "{preview}");
    let started = mcp_call(
        &mut stdin,
        &mut stdout,
        3,
        "tools/call",
        call("start_launch", json!({ "preview": id })),
    );
    assert!(
        started["result"]["structuredContent"]["request"].is_string(),
        "{started}"
    );
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
}

/// Previews `launch` and asks to start it in `place`, as the agent with this
/// key. Returns the path that answers the request.
async fn agent_asks(server: &Server, key: &str, launch: Value, place: Value) -> String {
    let (status, preview) = agent_post(server, key, "/api/v1/launches/preview", &launch).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let mut start = place;
    start["preview"] = preview["preview"].clone();
    let (status, waiting) = agent_post(server, key, "/api/v1/runs", &start).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{waiting}");
    let request = waiting["request"].as_str().unwrap();
    format!("/api/v1/requests/{request}/answer")
}

#[tokio::test]
async fn an_agents_request_to_reuse_a_projects_run_is_hidden_from_everyone_outside_it() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let kim = ["accounts", "add", "kim@example.com", "--name", "Kim Lund"];
    sb.ok(&[&kim[..], &["--role", "launch"]].concat());
    run_in(&sb, Some("ATLAS"));
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let kim = log_in(&server, "kim@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    // The new run would be in no project, which everyone sees.
    let launch = json!({ "pipeline": "count", "reuse": { "reuse_from": "COUNT-1" } });
    let answer = agent_asks(&server, &key, launch, json!({})).await;
    assert_eq!(requests_of(&server, &kim).await, Vec::<Value>::new());
    let (status, body) = post(&server, Some(&kim), &answer, &json!({ "approved": true })).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = post(&server, Some(&sam), &answer, &json!({ "approved": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn someone_removed_from_a_project_cannot_approve_what_their_agent_asked_in_it() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    run_in(&sb, Some("ATLAS"));
    sb.ok(&["analyses", "add", "Batch 3", "--project", "ATLAS"]);
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let count = json!({ "pipeline": "count" });
    let reuse = json!({ "pipeline": "count", "reuse": { "reuse_from": "COUNT-1" } });
    let asked = [
        agent_asks(&server, &key, count.clone(), json!({ "project": "ATLAS" })).await,
        agent_asks(&server, &key, count, json!({ "analysis": 1 })).await,
        agent_asks(&server, &key, reuse, json!({})).await,
    ];
    sb.ok(&["projects", "members", "ATLAS", "remove", "sam@example.com"]);
    let yes = json!({ "approved": true });
    for answer in &asked {
        let (status, body) = post(&server, Some(&sam), answer, &yes).await;
        assert!(status.is_client_error(), "{answer}: {status} {body}");
    }
    // Nor does an admin's yes give their agent what they may no longer do.
    for answer in &asked {
        let (status, body) = post(&server, Some(&priya), answer, &yes).await;
        assert!(status.is_client_error(), "{answer}: {status} {body}");
    }
    assert_eq!(listed(&server, &priya).await, ["COUNT-1"]);
    // Sam can still say no.
    let no = json!({ "approved": false });
    let (status, body) = post(&server, Some(&sam), &asked[0], &no).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn an_agents_run_is_not_started_once_its_person_is_removed() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let count = json!({ "pipeline": "count" });
    let answer = agent_asks(&server, &key, count, json!({})).await;
    sb.ok(&["accounts", "remove", "sam@example.com"]);
    let yes = json!({ "approved": true });
    let (status, body) = post(&server, Some(&priya), &answer, &yes).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.to_string().contains("was removed"), "{body}");
    assert_eq!(listed(&server, &priya).await, Vec::<String>::new());
}

/// An admin's yes doesn't give an agent what its person has lost since.
#[tokio::test]
async fn an_agents_run_is_not_started_once_its_person_may_no_longer_start_runs() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let count = json!({ "pipeline": "count" });
    let answer = agent_asks(&server, &key, count, json!({})).await;
    sb.ok(&["accounts", "role", "sam@example.com", "member"]);
    let yes = json!({ "approved": true });
    let (status, body) = post(&server, Some(&priya), &answer, &yes).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        body["error"],
        "account 2, which this is for, has the role member and may no longer start runs"
    );
    assert_eq!(listed(&server, &priya).await, Vec::<String>::new());
    // It still waits, and starts once Sam may start runs again.
    sb.ok(&["accounts", "role", "sam@example.com", "launch"]);
    let (status, body) = post(&server, Some(&priya), &answer, &yes).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_waiting_launch_is_not_started_once_its_person_may_no_longer_start_runs() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let held = tempfile::tempdir().unwrap();
    let hold = held.path().join("launches-held");
    std::fs::write(&hold, "").unwrap();
    let env = [("ELRIO_RUN_DIR", held.path().to_str().unwrap())];
    let server = sb.serve_with_logins_and(&sign_in, &[], &env);
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let sam = log_in(&server, "sam@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let run = waiting_in_atlas(&server, &sam).await;
    sb.ok(&["accounts", "role", "sam@example.com", "member"]);
    std::fs::remove_file(&hold).unwrap();
    let state = done_waiting(&server, &priya, &format!("/api/v1/launches/{run}")).await;
    assert_eq!(state["state"], "failed", "{state}");
    let why = state["message"].as_str().unwrap();
    assert!(why.contains("may no longer start runs"), "{why}");
}

/// A launch can wait for its images or an upgrade long after it was allowed.
#[tokio::test]
async fn a_waiting_launch_is_hidden_from_outsiders_and_checked_again_before_it_starts() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let kim = ["accounts", "add", "kim@example.com", "--name", "Kim Lund"];
    sb.ok(&[&kim[..], &["--role", "launch"]].concat());
    run_in(&sb, Some("ATLAS"));
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let held = tempfile::tempdir().unwrap();
    let hold = held.path().join("launches-held");
    std::fs::write(&hold, "").unwrap();
    let env = [("ELRIO_RUN_DIR", held.path().to_str().unwrap())];
    let server = sb.serve_with_logins_and(&sign_in, &[], &env);
    let sam = log_in(&server, "sam@example.com").await;
    let kim = log_in(&server, "kim@example.com").await;
    let mut waiting = Vec::new();
    for launch in [
        json!({ "pipeline": "count", "project": "ATLAS" }),
        json!({ "pipeline": "count", "reuse": { "reuse_from": "COUNT-1" } }),
        json!({ "pipeline": "count" }),
    ] {
        let preview = "/api/v1/launches/preview";
        let (_, preview) = post(&server, Some(&sam), preview, &launch).await;
        let start = json!({ "preview": preview["preview"] });
        let (status, started) = post(&server, Some(&sam), "/api/v1/runs", &start).await;
        assert_eq!(status, StatusCode::CREATED, "{started}");
        assert_eq!(started["waiting_for_upgrade"], true, "{started}");
        let run = started["run_id"].as_str().unwrap();
        waiting.push(format!("/api/v1/launches/{run}"));
    }
    let (status, body) = get(&server, Some(&kim), &waiting[0]).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    for launch in &waiting {
        let (status, body) = get(&server, Some(&sam), launch).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    sb.ok(&["projects", "members", "ATLAS", "remove", "sam@example.com"]);
    std::fs::remove_file(&hold).unwrap();
    let priya = log_in(&server, "priya@example.com").await;
    // Only the one that needs nothing of ATLAS starts.
    for (launch, end) in waiting.iter().zip(["failed", "failed", "started"]) {
        let state = done_waiting(&server, &priya, launch).await;
        assert_eq!(state["state"], end, "{state}");
    }
}

/// A run of ATLAS that waits for an upgrade, so that nothing of it runs.
async fn waiting_in_atlas(server: &Server, login: &str) -> String {
    let launch = json!({ "pipeline": "count", "project": "ATLAS" });
    let (_, preview) = post(server, Some(login), "/api/v1/launches/preview", &launch).await;
    let start = json!({ "preview": preview["preview"] });
    let (status, started) = post(server, Some(login), "/api/v1/runs", &start).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    assert_eq!(started["waiting_for_upgrade"], true, "{started}");
    started["run_id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn only_someone_who_may_start_runs_and_sees_it_stops_a_run_and_is_named() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    sb.ok(&["projects", "members", "ATLAS", "add", "lee@example.com"]);
    let held = tempfile::tempdir().unwrap();
    std::fs::write(held.path().join("launches-held"), "").unwrap();
    let env = [("ELRIO_RUN_DIR", held.path().to_str().unwrap())];
    let server = sb.serve_with_logins_and(&sign_in, &[], &env);
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let lee = log_in(&server, "lee@example.com").await;
    let run = waiting_in_atlas(&server, &priya).await;
    let path = format!("/api/v1/runs/{run}/stop");
    // Lee sees it, but only looks. Sam may start runs, but does not see it.
    let (status, body) = post(&server, Some(&lee), &path, &json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = post(&server, Some(&sam), &path, &json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let (status, body) = post(&server, Some(&sam), &path, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let launch = format!("/api/v1/launches/{run}");
    let (_, launch) = get(&server, Some(&priya), &launch).await;
    assert_eq!(launch["state"], "stopped", "{launch}");
    let sam_is = json!({ "type": "account", "account": 2 });
    assert_eq!(launch["stopped_by"], sam_is, "{launch}");
}

#[tokio::test]
async fn an_agents_request_to_stop_a_run_is_answered_only_by_someone_who_sees_it() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let held = tempfile::tempdir().unwrap();
    std::fs::write(held.path().join("launches-held"), "").unwrap();
    let env = [("ELRIO_RUN_DIR", held.path().to_str().unwrap())];
    let server = sb.serve_with_logins_and(&sign_in, &[], &env);
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &priya, "claude-code").await;
    let run = waiting_in_atlas(&server, &priya).await;
    let path = format!("/api/v1/runs/{run}/stop");
    let (status, asked) = agent_post(&server, &key, &path, &json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    assert_eq!(asked["actions"], json!(["stop-run"]), "{asked}");
    // It has no steps yet that could be cut short.
    let summary = asked["summary"].as_str().unwrap();
    assert!(summary.contains("It then never starts"), "{summary}");
    assert!(!summary.contains("cut short"), "{summary}");
    assert_eq!(requests_of(&server, &sam).await, Vec::<Value>::new());
    let answer = format!(
        "/api/v1/requests/{}/answer",
        asked["request"].as_str().unwrap()
    );
    let yes = json!({ "approved": true });
    let (status, body) = post(&server, Some(&sam), &answer, &yes).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = agent_post(&server, &key, &answer, &yes).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = post(&server, Some(&priya), &answer, &yes).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, launch) = get(&server, Some(&priya), &format!("/api/v1/launches/{run}")).await;
    assert_eq!(launch["state"], "stopped", "{launch}");
    // Sam still learns nothing of it.
    assert_eq!(requests_of(&server, &sam).await, Vec::<Value>::new());
}

/// Sam's agent asks to stop a run in ATLAS, and then Sam is taken off ATLAS,
/// or may only look.
#[tokio::test]
async fn someone_who_may_no_longer_stop_a_run_cannot_approve_their_agents_request_to() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let held = tempfile::tempdir().unwrap();
    std::fs::write(held.path().join("launches-held"), "").unwrap();
    let env = [("ELRIO_RUN_DIR", held.path().to_str().unwrap())];
    let server = sb.serve_with_logins_and(&sign_in, &[], &env);
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let key = make_key(&server, &sam, "claude-code").await;
    let run = waiting_in_atlas(&server, &priya).await;
    let path = format!("/api/v1/runs/{run}/stop");
    let (status, asked) = agent_post(&server, &key, &path, &json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    let answer = format!(
        "/api/v1/requests/{}/answer",
        asked["request"].as_str().unwrap()
    );
    let yes = json!({ "approved": true });
    // Nor does an admin's yes give their agent what they may no longer do.
    let refused = async || {
        for login in [&sam, &priya] {
            let (status, body) = post(&server, Some(login), &answer, &yes).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        }
        let (_, launch) = get(&server, Some(&priya), &format!("/api/v1/launches/{run}")).await;
        assert_eq!(launch["state"], "waiting", "{launch}");
    };
    sb.ok(&["projects", "members", "ATLAS", "remove", "sam@example.com"]);
    refused().await;
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    sb.ok(&["accounts", "role", "sam@example.com", "member"]);
    refused().await;
    // Sam can still say no.
    sb.ok(&["accounts", "role", "sam@example.com", "launch"]);
    sb.ok(&["projects", "members", "ATLAS", "remove", "sam@example.com"]);
    let no = json!({ "approved": false });
    let (status, body) = post(&server, Some(&sam), &answer, &no).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A launch once it waits no more.
async fn done_waiting(server: &Server, login: &str, launch: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (_, view) = get(server, Some(login), launch).await;
        if view["state"] != "waiting" {
            return view;
        }
        assert!(Instant::now() < deadline, "{view}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// A stand-in for `docker` in `dir`, whose image is built once the file
/// `go` is there. It makes `building` when the build begins.
fn docker_that_waits(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!(
        r#"#!/bin/sh
cd "{dir}" || exit 1
case "$*" in
  "version"*Arch*) echo linux/amd64 ;;
  "version"*) echo 27.0 ;;
  "info"*Architecture*) echo linux/x86_64 ;;
  "info"*MemTotal*) echo 8589934592 ;;
  "info"*NCPU*) echo 4 ;;
  "info"*) echo "cgroupfs 2" ;;
  "build"*) touch building; while [ ! -e go ]; do sleep 0.1; done; touch built ;;
  "image inspect"*)
    [ -e built ] || {{ echo "No such image" >&2; exit 1; }}
    echo '[{{"Id":"sha256:{id}","Os":"linux","Architecture":"amd64"}}]' ;;
  "save"*) tar -cf "$3" built ;;
  "ps"*) ;;
  *) echo "the stand-in docker cannot $*" >&2; exit 1 ;;
esac
"#,
        dir = dir.display(),
        id = "a".repeat(64),
    );
    let docker = dir.join("docker");
    std::fs::write(&docker, script).unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A stand-in for S3 where every file asked about is there.
async fn s3_with_every_file() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(|| async {
        let headers = [
            ("etag", "\"one\""),
            ("last-modified", "Fri, 25 Dec 2026 10:00:00 GMT"),
        ];
        (headers, "some words\n")
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// An image can take an hour to build, and what the person may use can change
/// meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_launch_is_checked_again_once_its_images_are_built() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let kim = ["accounts", "add", "kim@example.com", "--name", "Kim Lund"];
    sb.ok(&[&kim[..], &["--role", "launch"]].concat());
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let pix = sb.dir.path().join("pipelines/pix");
    copy_dir(&repo_root().join("tests/fixtures/pixi"), &pix);
    let mut spec: Value =
        serde_json::from_str(&std::fs::read_to_string(pix.join("spec.json")).unwrap()).unwrap();
    spec["pipeline"] = json!("pix");
    std::fs::write(pix.join("pipeline.json"), spec.to_string()).unwrap();
    let add = ["pipelines", "add", "pix", "./pipelines/pix"];
    sb.ok(&[&add[..], &["--version", "1.0", "--no-build"]].concat());
    let docker = tempfile::tempdir().unwrap();
    docker_that_waits(docker.path());
    let path = format!(
        "{}:{}:/bin:/usr/bin",
        docker.path().display(),
        testkit::toytool_path_var()
    );
    let s3 = s3_with_every_file().await;
    let mut env = NO_S3.to_vec();
    env[0].1 = &s3;
    env.push(("PATH", &path));
    let server = sb.serve_with_logins_and(&sign_in, &["--runtime", "docker"], &env);
    let sam = log_in(&server, "sam@example.com").await;
    let kim = log_in(&server, "kim@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let words = json!({ "words": "s3://lab-data/client-a/words.txt" });
    let mut waiting = Vec::new();
    for (login, launch, why) in [
        (
            &sam,
            json!({ "pipeline": "pix", "project": "ATLAS" }),
            "no project ATLAS",
        ),
        (
            &sam,
            json!({ "pipeline": "pix", "options": words }),
            "closed to you",
        ),
        (&kim, json!({ "pipeline": "pix" }), "was removed"),
        (&sam, json!({ "pipeline": "pix" }), ""),
    ] {
        let preview = "/api/v1/launches/preview";
        let (status, preview) = post(&server, Some(login), preview, &launch).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        let start = json!({ "preview": preview["preview"] });
        let (status, started) = post(&server, Some(login), "/api/v1/runs", &start).await;
        assert_eq!(status, StatusCode::CREATED, "{started}");
        assert_ne!(started["waiting_for"], json!([]), "{started}");
        let run = started["run_id"].as_str().unwrap();
        waiting.push((format!("/api/v1/launches/{run}"), why));
    }
    // Long enough for every launch to be past its first check.
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert!(docker.path().join("building").exists());
    sb.ok(&["projects", "members", "ATLAS", "remove", "sam@example.com"]);
    let folder = "s3://lab-data/client-a";
    sb.ok(&["projects", "folders", "ATLAS", "add", folder]);
    sb.ok(&["accounts", "remove", "kim@example.com"]);
    std::fs::write(docker.path().join("go"), "").unwrap();
    for (launch, why) in &waiting {
        let view = done_waiting(&server, &priya, launch).await;
        let end = if why.is_empty() { "started" } else { "failed" };
        assert_eq!(view["state"], end, "{view}");
        assert!(view.to_string().contains(why), "{why}: {view}");
    }
}

/// An address nothing answers at stands in for S3: what is closed must be
/// refused without asking S3 at all.
const NO_S3: &[(&str, &str)] = &[
    ("AWS_ENDPOINT_URL", "http://127.0.0.1:9"),
    ("AWS_ALLOW_HTTP", "true"),
    ("AWS_ACCESS_KEY_ID", "test"),
    ("AWS_SECRET_ACCESS_KEY", "test"),
    ("AWS_REGION", "us-east-1"),
];

#[tokio::test]
async fn a_projects_s3_folder_is_closed_to_everyone_outside_the_project() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    sb.ok(&[
        "projects",
        "folders",
        "ATLAS",
        "add",
        "s3://lab-data/client-a",
    ]);
    let server = sb.serve_with_logins_and(&sign_in, &[], NO_S3);
    let sam = log_in(&server, "sam@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let file = "s3://lab-data//client-a/x.txt";
    let launches = [
        json!({ "pipeline": "count", "options": { "header": file } }),
        json!({ "pipeline": "count", "options": { "samplesheet": "s3://lab-data/client-a/s.csv" } }),
        json!({ "pipeline": "count", "tables": { "samplesheet": format!("sample,text\nfirst,{file}\n") } }),
    ];
    let closed = "closed to you";
    for path in [
        "/api/v1/folders?location=s3://lab-data/client-a/",
        "/api/v1/folders?location=s3://lab-data/client-a/reads/",
        "/api/v1/tables/from-folder?pipeline=count&location=s3://lab-data/client-a/",
    ] {
        let (status, body) = get(&server, Some(&sam), path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert!(body.to_string().contains(closed), "{path}: {body}");
        let (_, body) = agent_get(&server, &key, path).await;
        assert!(body.to_string().contains(closed), "{path}: {body}");
        // An admin is let through, to an S3 that is not there.
        let (_, body) = get(&server, Some(&priya), path).await;
        assert!(!body.to_string().contains(closed), "{path}: {body}");
    }
    let preview = "/api/v1/launches/preview";
    for launch in &launches {
        let (status, body) = post(&server, Some(&sam), preview, launch).await;
        assert!(status.is_client_error(), "{status} {body}");
        assert!(body.to_string().contains(closed), "{launch}: {body}");
        let (_, body) = agent_post(&server, &key, preview, launch).await;
        assert!(body.to_string().contains(closed), "{launch}: {body}");
    }
    // A member of the project may.
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let (_, body) = post(&server, Some(&sam), preview, &launches[0]).await;
    assert!(!body.to_string().contains(closed), "{body}");
}

#[tokio::test]
async fn elrios_own_storage_is_closed_to_everyone_but_admins() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    // Every project's results are in it, whoever may see them.
    let Some(base) = testkit::s3_base() else {
        eprintln!("skipped: set ELRIO_TEST_S3");
        return;
    };
    let cas = format!("{base}/login-limits/{}", ulid::Ulid::generate());
    // The sandbox added its pipeline without S3.
    sb.ok(&["--cas", &cas, "store", "copy-to-s3"]);
    let server = sb.serve_with_logins_and(&sign_in, &["--cas", &cas], &[]);
    let sam = log_in(&server, "sam@example.com").await;
    let (_, body) = get(
        &server,
        Some(&sam),
        &format!("/api/v1/folders?location={cas}/"),
    )
    .await;
    assert!(body.to_string().contains("closed to you"), "{body}");
    let launch = json!({ "pipeline": "count", "options": { "header": format!("{cas}/blobs/x") } });
    let (_, body) = post(&server, Some(&sam), "/api/v1/launches/preview", &launch).await;
    assert!(body.to_string().contains("closed to you"), "{body}");
    let priya = log_in(&server, "priya@example.com").await;
    let path = format!("/api/v1/folders?location={cas}/");
    let (status, body) = get(&server, Some(&priya), &path).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn only_an_admin_changes_a_projects_folders_and_two_projects_never_share_one() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    sb.ok(&["projects", "add", "Client X", "--key", "CLIENTX"]);
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let lee = log_in(&server, "lee@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let path = "/api/v1/projects/ATLAS/folders";
    let folder = json!({ "folder": "s3://lab-data/client-a" });
    let (status, body) = post(&server, Some(&sam), path, &folder).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = post(&server, Some(&priya), path, &folder).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = json!([{ "project": "ATLAS", "folder": "s3://lab-data/client-a/" }]);
    // A member sees which folders are the project's; anyone else, nothing.
    assert_eq!(get(&server, Some(&sam), path).await.1, listed);
    assert_eq!(
        get(&server, Some(&lee), path).await.0,
        StatusCode::NOT_FOUND
    );
    for overlap in [
        "s3://lab-data/",
        "s3://lab-data/client-a/reads/",
        "/data",
        "s3://",
    ] {
        let (status, body) = post(
            &server,
            Some(&priya),
            "/api/v1/projects/CLIENTX/folders",
            &json!({ "folder": overlap }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{overlap}: {body}");
    }
    let (status, body) = post(&server, Some(&sam), &format!("{path}/remove"), &folder).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = post(&server, Some(&priya), &format!("{path}/remove"), &folder).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(get(&server, Some(&sam), path).await.1, json!([]));
}

#[tokio::test]
async fn a_member_cannot_browse_s3_or_preview_a_launch() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins_and(&sign_in, &[], NO_S3);
    let lee = log_in(&server, "lee@example.com").await;
    for path in [
        "/api/v1/folders?location=s3://lab-data/",
        "/api/v1/tables/from-folder?pipeline=count&location=s3://lab-data/",
    ] {
        let (status, body) = get(&server, Some(&lee), path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
    }
    let launch = json!({ "pipeline": "count" });
    let (status, body) = post(&server, Some(&lee), "/api/v1/launches/preview", &launch).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

/// Changes `count`'s pipeline.json with `change`, and adds it as `version`.
fn add_changed(sb: &Sandbox, version: &str, change: impl FnOnce(&mut Value)) {
    let folder = sb.dir.path().join("pipelines").join(version);
    copy_dir(&sb.dir.path().join("pipelines/count"), &folder);
    let file = folder.join("pipeline.json");
    let mut spec: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    change(&mut spec);
    std::fs::write(&file, spec.to_string()).unwrap();
    let source = format!("./pipelines/{version}");
    let add = ["pipelines", "add", "count", &source, "--version", version];
    sb.ok(&[&add[..], &["--no-build"]].concat());
}

#[tokio::test]
async fn a_server_with_logins_runs_no_step_without_a_container_unless_told_to() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_strictly(&sign_in, &["--allow-catalogue"], &[]);
    let preview = "/api/v1/launches/preview";
    let launch = json!({ "pipeline": "count" });
    // Whatever their role: the pipeline is not theirs to vouch for.
    for who in ["sam@example.com", "priya@example.com"] {
        let login = log_in(&server, who).await;
        let (status, body) = post(&server, Some(&login), preview, &launch).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let error = body["error"].as_str().unwrap();
        assert!(
            error.contains("count") && error.contains("container"),
            "{error}"
        );
    }
    // Nor are the images built of one that nobody could start, or one added.
    let priya = log_in(&server, "priya@example.com").await;
    let builds = "/api/v1/pipelines/count/1.0/builds";
    let (status, body) = post(&server, Some(&priya), builds, &json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("container"), "{body}");
    let add = json!({ "name": "fetched", "version": "2", "source": sb.git_source() });
    let (status, body) = post(&server, Some(&priya), "/api/v1/pipelines", &add).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("container"), "{body}");
    let (_, listed) = get(&server, Some(&priya), "/api/v1/pipelines").await;
    assert!(!listed.to_string().contains("fetched"), "{listed}");
    drop(server);

    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let (status, body) = post(&server, Some(&sam), preview, &launch).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_pipeline_on_a_server_with_logins_names_no_file_outside_its_folder() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let outside = sb.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    for (name, text) in [
        ("notes.txt", "kept-on-the-server\n"),
        ("samples.csv", "sample,text\nkept,notes.txt\n"),
        ("pixi.toml", "kept-on-the-server"),
        ("pixi.lock", "kept-on-the-server"),
    ] {
        std::fs::write(outside.join(name), text).unwrap();
    }
    let at = |name: &str| outside.join(name).display().to_string();
    // From `<store>/pipelines/<tree>/`, where the server keeps a version's files.
    let up = |name: &str| format!("data/../../../../outside/{name}");
    let mut versions = Vec::new();
    for (how, notes, sheet, folder) in [
        ("full", at("notes.txt"), at("samples.csv"), at("")),
        ("up", up("notes.txt"), up("samples.csv"), up("")),
    ] {
        add_changed(&sb, &format!("input-{how}"), |s| {
            s["inputs"]["header"]["path"] = json!(notes);
        });
        add_changed(&sb, &format!("sheet-{how}"), |s| {
            s["tables"]["samples"]["path"] = json!(sheet);
        });
        add_changed(&sb, &format!("pixi-{how}"), |s| {
            s["steps"]["report"]["env"] = json!({ "pixi": folder });
        });
        versions.extend(["input", "sheet", "pixi"].map(|v| format!("{v}-{how}")));
        // Named in the pipeline's own samplesheet.
        let version = format!("row-{how}");
        let row = if how == "up" {
            format!("../{notes}")
        } else {
            notes
        };
        std::fs::write(
            sb.dir.path().join("pipelines/count/data/rows.csv"),
            format!("sample,text\nkept,{row}\n"),
        )
        .unwrap();
        add_changed(&sb, &version, |s| {
            s["tables"]["samples"]["path"] = json!("data/rows.csv");
        });
        versions.push(version);
    }
    // One that goes up and stays inside is fine.
    add_changed(&sb, "inside", |s| {
        s["inputs"]["header"]["path"] = json!("data/../data/words.txt");
    });
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let preview = "/api/v1/launches/preview";
    let mut let_in = Vec::new();
    for v in &versions {
        let launch = json!({ "pipeline": format!("count@{v}") });
        let (status, body) = post(&server, Some(&sam), preview, &launch).await;
        if status.is_success() || !body.to_string().contains("outside the pipeline's folder") {
            let_in.push(format!("{v}: {status} {body}"));
        }
    }
    assert!(let_in.is_empty(), "{}", let_in.join("\n"));
    let launch = json!({ "pipeline": "count@inside" });
    let (status, body) = post(&server, Some(&sam), preview, &launch).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // On a laptop, a pipeline still reads what its person can.
    sb.ok(&["plan", "count@input-full"]);
}

/// Reads an answer as it comes, until it ends: how much came, and whether it
/// has ended.
struct Listener {
    text: std::sync::Arc<std::sync::Mutex<String>>,
    task: tokio::task::JoinHandle<()>,
}

async fn listen(req: reqwest::RequestBuilder) -> Listener {
    let mut res = req.send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let kept = text.clone();
    let task = tokio::spawn(async move {
        while let Ok(Some(more)) = res.chunk().await {
            kept.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&more));
        }
    });
    Listener { text, task }
}

/// Someone may keep a run's page open for hours.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_stream_ends_when_its_reader_loses_access() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let gate = testkit::Gate::new(sb.dir.path());
    add_changed(&sb, "held", |s| {
        s["steps"]["report"]["command"] = json!({ "script": format!(
            "echo first; toytool use --hold-until {} /dev/null; echo through-the-gate; toytool concat {{outputs.out}} {{inputs.header}} {{inputs.counts}}",
            gate.path()
        ) });
    });
    for name in ["gone", "out", "key"] {
        let email = format!("{name}@example.com");
        sb.ok(&[
            "accounts", "add", &email, "--name", name, "--role", "launch",
        ]);
        sb.ok(&["projects", "members", "ATLAS", "add", &email]);
    }
    for email in ["sam@example.com", "lee@example.com"] {
        sb.ok(&["projects", "members", "ATLAS", "add", email]);
    }
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let lee = log_in(&server, "lee@example.com").await;
    let gone = log_in(&server, "gone@example.com").await;
    let out = log_in(&server, "out@example.com").await;
    let owner = log_in(&server, "key@example.com").await;
    let (_, made) = post(
        &server,
        Some(&owner),
        "/api/v1/keys",
        &json!({ "agent": "claude-code" }),
    )
    .await;
    let launch = json!({ "pipeline": "count@held", "project": "ATLAS" });
    let (_, preview) = post(&server, Some(&sam), "/api/v1/launches/preview", &launch).await;
    let start = json!({ "preview": preview["preview"] });
    let (status, started) = post(&server, Some(&sam), "/api/v1/runs", &start).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let run = format!("/api/v1/runs/{}", started["run_id"].as_str().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (_, view) = get(&server, Some(&sam), &run).await;
        if view["steps"]["report"]["state"] == "running" {
            break;
        }
        assert!(Instant::now() < deadline, "{view}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let cookie = |l: &str| (COOKIE, format!("elrio_login={l}"));
    let bearer = format!("Bearer {}", made["token"].as_str().unwrap());
    let mut open = Vec::new();
    for (who, (header, value)) in [
        ("a member", cookie(&sam)),
        ("taken off the project", cookie(&lee)),
        ("account removed", cookie(&gone)),
        ("signed out", cookie(&out)),
        ("key cancelled", (reqwest::header::AUTHORIZATION, bearer)),
    ] {
        for path in ["events", "steps/report/log?follow=true"] {
            let req = http()
                .get(format!("{}{run}/{path}", server.base))
                .header(header.clone(), &value);
            open.push((format!("{who}, {path}"), listen(req).await));
        }
    }
    // Every one is open and has had what there is so far.
    let deadline = Instant::now() + Duration::from_secs(20);
    while open.iter().any(|(_, l)| l.text.lock().unwrap().is_empty()) {
        assert!(Instant::now() < deadline, "a stream sent nothing");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    sb.ok(&["projects", "members", "ATLAS", "remove", "lee@example.com"]);
    sb.ok(&["accounts", "remove", "gone@example.com"]);
    let (status, _) = post(&server, Some(&out), "/api/v1/sign-out", &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let cancel = format!(
        "/api/v1/keys/{}/cancel",
        made["key"]["id"].as_str().unwrap()
    );
    let (status, body) = post(&server, Some(&owner), &cancel, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The step still runs, so nothing else ends them.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let still: Vec<&String> = open
        .iter()
        .filter(|(_, l)| !l.task.is_finished())
        .map(|(who, _)| who)
        .collect();
    assert_eq!(
        still,
        ["a member, events", "a member, steps/report/log?follow=true"]
    );
    gate.open();
    for (who, l) in open {
        tokio::time::timeout(Duration::from_secs(60), l.task)
            .await
            .unwrap()
            .unwrap();
        let text = l.text.lock().unwrap().clone();
        let to_the_end = text.contains("through-the-gate") || text.contains("run_finished");
        assert_eq!(to_the_end, who.starts_with("a member"), "{who}: {text}");
    }
}

#[tokio::test]
async fn a_server_with_logins_never_lists_its_own_disk() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    let server = sb.serve_with_logins(&sign_in);
    // An admin, who may see everything that elrio has.
    let priya = log_in(&server, "priya@example.com").await;
    let (_, may) = get(&server, Some(&priya), "/api/v1/permissions").await;
    assert_eq!(may["can_change"], true);
    assert_eq!(may["local_files"], false);
    for location in ["/", "/etc/", "~/", "file:///etc/"] {
        for path in ["folders?", "tables/from-folder?pipeline=count&"] {
            let path = format!("/api/v1/{path}location={location}");
            let (status, body) = get(&server, Some(&priya), &path).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert!(!body.to_string().contains("passwd"), "{path}: {body}");
        }
    }
    let (_, body) = get(&server, Some(&priya), "/api/v1/folders?location=/etc/").await;
    assert!(body.to_string().contains("only s3:// folders"), "{body}");
}

/// Priya is an admin, Sam may start runs, and Lee only looks.
#[tokio::test]
async fn only_someone_who_may_start_runs_and_sees_it_cleans_up_a_run() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    sb.ok(&["projects", "members", "ATLAS", "add", "lee@example.com"]);
    run_in(&sb, Some("ATLAS"));
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let lee = log_in(&server, "lee@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let path = "/api/v1/runs/COUNT-1/clean-up";
    let (status, body) = post(&server, Some(&lee), path, &json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = get(&server, Some(&sam), path).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = post(&server, Some(&sam), path, &json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // An agent only asks, and a person who sees the run answers.
    let key = make_key(&server, &priya, "claude-code").await;
    let (status, asked) = agent_post(&server, &key, path, &json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    assert_eq!(asked["actions"], json!(["clean-up-run"]), "{asked}");
    let answer = format!(
        "/api/v1/requests/{}/answer",
        asked["request"].as_str().unwrap()
    );
    let yes = json!({ "approved": true });
    let (status, body) = post(&server, Some(&sam), &answer, &yes).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (_, view) = get(&server, Some(&priya), "/api/v1/runs/COUNT-1").await;
    assert_eq!(view["cleanup"], Value::Null, "{view}");
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let (status, body) = post(&server, Some(&sam), path, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, view) = get(&server, Some(&priya), "/api/v1/runs/COUNT-1").await;
    let sam_is = json!({ "type": "account", "account": 2 });
    assert_eq!(view["cleanup"]["by"], sam_is, "{view}");
}

#[tokio::test]
async fn only_an_admin_sets_a_project_to_clean_up_its_runs() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = Sandbox::with_accounts();
    sb.ok(&["projects", "members", "ATLAS", "add", "sam@example.com"]);
    let server = sb.serve_with_logins(&sign_in);
    let sam = log_in(&server, "sam@example.com").await;
    let priya = log_in(&server, "priya@example.com").await;
    let key = make_key(&server, &priya, "claude-code").await;
    let path = "/api/v1/projects/ATLAS/clean-up";
    let after = json!({ "after_days": 30 });
    let (status, body) = post(&server, Some(&sam), path, &after).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = agent_post(&server, &key, path, &after).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let set = async || {
        let (_, all) = get(&server, Some(&sam), "/api/v1/projects").await;
        let all = all.as_array().unwrap().clone();
        let atlas = all.iter().find(|p| p["key"] == "ATLAS").unwrap();
        atlas["cleanup_after_days"].clone()
    };
    assert_eq!(set().await, Value::Null);
    let (status, body) = post(&server, Some(&priya), path, &after).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleanup_after_days"], 30, "{body}");
    assert_eq!(set().await, 30);
    let (status, body) = post(&server, Some(&priya), path, &json!({ "after_days": 0 })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = post(&server, Some(&priya), path, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(set().await, Value::Null);
}

/// The team's buckets: `lab-data`, in another region than elrio, and
/// `payroll`, which elrio's login may not read.
fn team_buckets() -> testkit::s3_stand_in::S3StandIn {
    busy_team_buckets(0)
}

/// [`team_buckets`], whose S3 is too busy to say where a bucket is the first
/// `busy` times.
fn busy_team_buckets(busy: usize) -> testkit::s3_stand_in::S3StandIn {
    use testkit::s3_stand_in::{Bucket, S3StandIn};
    let bucket = |key, files: &[(&'static str, &'static str)]| Bucket {
        region: "eu-west-1",
        key,
        files: files.iter().copied().collect(),
    };
    S3StandIn::start_busy(
        [
            (
                "lab-data",
                bucket(
                    "ELRIO",
                    &[
                        ("atlas/header.txt", "from atlas\n"),
                        (
                            "atlas/sheet.csv",
                            "sample,text\nfirst,s3://lab-data/shared/header.txt\n",
                        ),
                        ("beacon/header.txt", "from beacon\n"),
                        ("shared/header.txt", "for everyone\n"),
                    ],
                ),
            ),
            ("payroll", bucket("SOMEONE", &[("pay.csv", "a\n")])),
        ]
        .into(),
        busy,
    )
}

/// What `elrio serve` and its runs need to reach the stand-in.
fn reach(s3: &testkit::s3_stand_in::S3StandIn) -> Vec<(&'static str, &str)> {
    vec![
        ("AWS_ENDPOINT_URL", s3.address.as_str()),
        ("AWS_ALLOW_HTTP", "true"),
        ("AWS_ACCESS_KEY_ID", "ELRIO"),
        ("AWS_SECRET_ACCESS_KEY", "test"),
        ("AWS_REGION", "us-east-1"),
    ]
}

/// ATLAS and BEACON, with Sam in both and Kim, who may start runs, in BEACON.
fn two_projects() -> Sandbox {
    let sb = Sandbox::with_accounts();
    sb.ok(&["projects", "add", "Beacon", "--key", "BEACON"]);
    let kim = ["accounts", "add", "kim@example.com", "--name", "Kim Lund"];
    sb.ok(&[&kim[..], &["--role", "launch"]].concat());
    for (key, who) in [
        ("ATLAS", "sam@example.com"),
        ("BEACON", "sam@example.com"),
        ("BEACON", "kim@example.com"),
    ] {
        sb.ok(&["projects", "members", key, "add", who]);
    }
    sb
}

fn on(file: &str) -> Value {
    json!({ "pipeline": "count", "options": { "header": file } })
}

/// Previews a launch and starts it in `place`.
async fn start_in(
    server: &Server,
    login: &str,
    launch: &Value,
    place: Value,
) -> (StatusCode, Value) {
    let (status, preview) = post(server, Some(login), "/api/v1/launches/preview", launch).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let mut start = place;
    start["preview"] = preview["preview"].clone();
    post(server, Some(login), "/api/v1/runs", &start).await
}

const DATA: &[&str] = &["--data-buckets", "lab-data,payroll"];
const CONNECT: &str = "/api/v1/buckets/connect";

#[tokio::test]
async fn nobody_uses_a_teams_bucket_until_an_admin_connects_it_to_their_project() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let (sb, s3) = (two_projects(), team_buckets());
    let server = sb.serve_with_logins_and(&sign_in, DATA, &reach(&s3));
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let kim = log_in(&server, "kim@example.com").await;
    let lee = log_in(&server, "lee@example.com").await;
    let look = "/api/v1/folders?location=s3://lab-data/atlas/";
    let refused = "connects to projects";
    let launch = on("s3://lab-data/atlas/header.txt");
    for who in [&priya, &sam] {
        let (status, body) = get(&server, Some(who), look).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains(refused), "{body}");
        let (status, body) = post(&server, Some(who), "/api/v1/launches/preview", &launch).await;
        assert!(status.is_client_error(), "{body}");
        assert!(body.to_string().contains(refused), "{body}");
    }

    let to_atlas =
        json!({ "place": "s3://lab-data/atlas", "to": { "type": "project", "key": "ATLAS" } });
    let (status, body) = post(&server, Some(&sam), CONNECT, &to_atlas).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let agent = make_key(&server, &priya, "claude-code").await;
    let (status, body) = agent_post(&server, &agent, CONNECT, &to_atlas).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = post(&server, Some(&priya), CONNECT, &to_atlas).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Sam, in ATLAS, finds it in the list, and sees what is in it although it
    // is in another region. Kim and Lee aren't told that it is there.
    let (_, listed) = get(&server, Some(&sam), "/api/v1/buckets").await;
    let atlas =
        json!({ "place": "s3://lab-data/atlas/", "to": { "type": "project", "key": "ATLAS" } });
    assert_eq!(listed, json!({ "buckets": [], "connected": [atlas] }));
    let (_, listed) = get(&server, Some(&priya), "/api/v1/buckets").await;
    assert_eq!(listed["buckets"], json!(["lab-data", "payroll"]));
    let (status, body) = get(&server, Some(&sam), look).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["files"][0]["location"],
        "s3://lab-data/atlas/header.txt"
    );
    for who in [&kim, &lee] {
        let (_, listed) = get(&server, Some(who), "/api/v1/buckets").await;
        assert_eq!(listed, json!({ "buckets": [], "connected": [] }));
        assert!(!get(&server, Some(who), look).await.0.is_success());
    }
    // Nothing beside it or above it opened.
    for other in [
        "s3://lab-data/",
        "s3://lab-data/beacon/",
        "s3://lab-data/atlas-2/",
    ] {
        let path = format!("/api/v1/folders?location={other}");
        for who in [&sam, &priya] {
            let (status, body) = get(&server, Some(who), &path).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{other}: {body}");
            assert!(body.to_string().contains(refused), "{other}: {body}");
        }
    }

    // Taken away, it is closed again.
    let (status, body) = post(
        &server,
        Some(&priya),
        "/api/v1/buckets/disconnect",
        &to_atlas,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!get(&server, Some(&sam), look).await.0.is_success());
}

#[tokio::test]
async fn a_run_goes_only_in_a_project_that_its_files_are_connected_to() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let (sb, s3) = (two_projects(), team_buckets());
    sb.ok(&[
        "buckets",
        "connect",
        "s3://lab-data/atlas/",
        "--project",
        "ATLAS",
    ]);
    sb.ok(&["buckets", "connect", "s3://lab-data/shared/", "--everyone"]);
    let server = sb.serve_with_logins_and(&sign_in, DATA, &reach(&s3));
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let launch = on("s3://lab-data/atlas/header.txt");

    // Before anyone says where it goes, the preview says where it may.
    let path = "/api/v1/launches/preview";
    let (status, preview) = post(&server, Some(&sam), path, &launch).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["only_projects"], json!(["ATLAS"]));

    // Sam is in BEACON too, and an admin sees everything: neither counts.
    for who in [&sam, &priya] {
        for place in [json!({ "project": "BEACON" }), json!({})] {
            let (status, body) = start_in(&server, who, &launch, place.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{place}: {body}");
            let error = body["error"].as_str().unwrap();
            assert!(error.contains("connected only to ATLAS"), "{error}");
        }
    }
    let mut in_beacon = launch.clone();
    in_beacon["project"] = json!("BEACON");
    let (status, body) = post(&server, Some(&sam), path, &in_beacon).await;
    assert!(status.is_client_error(), "{body}");
    // One named in a samplesheet counts as much.
    let sheet = "sample,text\nfirst,s3://lab-data/atlas/header.txt\n";
    let sheet = json!({ "pipeline": "count", "tables": { "samplesheet": sheet } });
    let (status, body) = start_in(&server, &sam, &sheet, json!({ "project": "BEACON" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(listed(&server, &priya).await, Vec::<String>::new());

    let (status, body) = start_in(&server, &sam, &launch, json!({ "project": "ATLAS" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // What is connected to everyone goes anywhere.
    let shared = on("s3://lab-data/shared/header.txt");
    let (_, preview) = post(&server, Some(&sam), path, &shared).await;
    assert_eq!(preview["only_projects"], Value::Null);
    let (status, body) = start_in(&server, &sam, &shared, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn a_run_cannot_move_to_a_project_that_its_files_are_not_connected_to() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let (sb, s3) = (two_projects(), team_buckets());
    sb.ok(&[
        "buckets",
        "connect",
        "s3://lab-data/atlas/",
        "--project",
        "ATLAS",
    ]);
    sb.ok(&["analyses", "add", "Batch 3", "--project", "ATLAS"]);
    sb.ok(&["analyses", "add", "Batch 4", "--project", "BEACON"]);
    let server = sb.serve_with_logins_and(&sign_in, DATA, &reach(&s3));
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let launch = on("s3://lab-data/atlas/header.txt");
    let (status, body) = start_in(&server, &sam, &launch, json!({ "analysis": 1 })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let agent = make_key(&server, &priya, "claude-code").await;
    let run = "/api/v1/runs/COUNT-1";
    let moves = [
        (
            "/api/v1/analyses/1/project".to_owned(),
            json!({ "project": "BEACON" }),
        ),
        (format!("{run}/analysis"), json!({ "analysis": 2 })),
    ];
    for (path, to) in &moves {
        let (status, body) = post(&server, Some(&priya), path, to).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        let (status, body) = agent_post(&server, &agent, path, to).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
    }
    let (status, body) = post(&server, Some(&priya), &moves[1].0, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for to in [json!({ "project": "BEACON" }), json!({})] {
        let (status, body) = post(&server, Some(&priya), &format!("{run}/project"), &to).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{to}: {body}");
    }
    // Once its files are connected there, it may. A request that waited is
    // checked again when it is answered.
    let beacon = [
        "buckets",
        "connect",
        "s3://lab-data/",
        "--project",
        "BEACON",
    ];
    sb.ok(&beacon);
    let to = json!({ "project": "BEACON" });
    let (status, asked) = agent_post(&server, &agent, &format!("{run}/project"), &to).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    let answer = format!(
        "/api/v1/requests/{}/answer",
        asked["request"].as_str().unwrap()
    );
    sb.ok(&[
        "buckets",
        "disconnect",
        "s3://lab-data/",
        "--project",
        "BEACON",
    ]);
    let yes = json!({ "approved": true });
    let (status, body) = post(&server, Some(&priya), &answer, &yes).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    sb.ok(&beacon);
    let (status, body) = post(&server, Some(&priya), &answer, &yes).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn an_approval_is_refused_once_the_bucket_is_disconnected() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let (sb, s3) = (two_projects(), team_buckets());
    let atlas = ["s3://lab-data/atlas/", "--project", "ATLAS"];
    sb.ok(&[&["buckets", "connect"], &atlas[..]].concat());
    let server = sb.serve_with_logins_and(&sign_in, DATA, &reach(&s3));
    let sam = log_in(&server, "sam@example.com").await;
    let key = make_key(&server, &sam, "claude-code").await;
    let launch = on("s3://lab-data/atlas/header.txt");
    let answer = agent_asks(&server, &key, launch, json!({ "project": "ATLAS" })).await;
    sb.ok(&[&["buckets", "disconnect"], &atlas[..]].concat());
    let yes = json!({ "approved": true });
    let (status, body) = post(&server, Some(&sam), &answer, &yes).await;
    assert!(status.is_client_error(), "{status} {body}");
    assert_eq!(listed(&server, &sam).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_bucket_that_s3_refuses_says_who_can_open_it() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let (sb, s3) = (two_projects(), team_buckets());
    sb.ok(&["buckets", "connect", "s3://payroll/", "--everyone"]);
    let server = sb.serve_with_logins_and(&sign_in, DATA, &reach(&s3));
    let sam = log_in(&server, "sam@example.com").await;
    let (status, body) = get(
        &server,
        Some(&sam),
        "/api/v1/folders?location=s3://payroll/",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(
        error.contains("elrio isn't allowed to read s3://payroll/"),
        "{error}"
    );
    assert!(!error.contains("<Error>"), "{error}");
}

/// The AWS command line's own login, as `aws configure` leaves it.
#[tokio::test]
async fn on_a_laptop_elrio_uses_the_aws_command_lines_login() {
    let (sb, s3) = (Sandbox::new(), team_buckets());
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".aws")).unwrap();
    let login = "[default]\naws_access_key_id = ELRIO\naws_secret_access_key = test\n";
    std::fs::write(home.path().join(".aws/credentials"), login).unwrap();
    let env = [
        ("HOME", home.path().to_str().unwrap()),
        // Not the ones that the other S3 tests are run with.
        ("AWS_ACCESS_KEY_ID", ""),
        ("AWS_SECRET_ACCESS_KEY", ""),
        ("AWS_ENDPOINT_URL", s3.address.as_str()),
        ("AWS_ALLOW_HTTP", "true"),
    ];
    let listen = format!("127.0.0.1:{}", free_port());
    let args = ["serve", "--listen", &listen, "--allow-launch"];
    let server = sb.try_serve_env(&args, &env).unwrap();
    let (status, body) = get(
        &server,
        None,
        "/api/v1/folders?location=s3://lab-data/shared/",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["files"][0]["name"], "header.txt");
}

#[tokio::test]
async fn a_bucket_opens_even_if_s3_is_too_busy_at_first_to_say_where_it_is() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = two_projects();
    sb.ok(&["buckets", "connect", "s3://lab-data/atlas/", "--everyone"]);
    let look = "/api/v1/folders?location=s3://lab-data/atlas/";
    // Busy for a moment: nobody notices.
    let s3 = busy_team_buckets(2);
    let server = sb.serve_with_logins_and(&sign_in, DATA, &reach(&s3));
    let sam = log_in(&server, "sam@example.com").await;
    let (status, body) = get(&server, Some(&sam), look).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drop(server);
    // Busy for longer than elrio waits: the next look finds it.
    let s3 = busy_team_buckets(5);
    let server = sb.serve_with_logins_and(&sign_in, DATA, &reach(&s3));
    let sam = log_in(&server, "sam@example.com").await;
    let (status, body) = get(&server, Some(&sam), look).await;
    assert!(!status.is_success(), "{body}");
    let (status, body) = get(&server, Some(&sam), look).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Starts `asked`, which must wait while the analyses are held still, makes
/// `change` once it does, and lets go. How long `asked` takes to get there
/// depends on the machine, so the log says when: the server's, or that of
/// the run it starts. Needs `ELRIO_LOG=engine=debug`.
async fn changed_meanwhile<T>(
    sb: &Sandbox,
    server: &Server,
    log: &engine::eventlog::EventLog,
    asked: impl Future<Output = T>,
    change: impl Future<Output = ()>,
) -> T {
    let still = log.analyses().hold_still().await.unwrap();
    let waits = || {
        let runs = std::fs::read_dir(sb.dir.path().join("store/launches"));
        let runs = runs.into_iter().flatten().flatten();
        let said = runs.filter_map(|f| std::fs::read_to_string(f.path()).ok());
        let server = server.said.lock().unwrap().clone();
        let all = said.chain([server]);
        all.map(|s| {
            s.matches("waiting for an analysis that is held still")
                .count()
        })
        .sum::<usize>()
    };
    let before = waits();
    let mut asked = std::pin::pin!(asked);
    let deadline = Instant::now() + Duration::from_secs(60);
    while waits() == before {
        assert!(Instant::now() < deadline, "it did not get there");
        let early = tokio::time::timeout(Duration::from_millis(50), &mut asked).await;
        assert!(early.is_err(), "it did not wait");
    }
    change.await;
    drop(still);
    asked.await
}

#[tokio::test]
async fn an_analysis_cannot_move_away_from_the_files_of_a_run_that_is_starting() {
    use engine::eventlog::{EventLog, Filing};
    let sign_in = testkit::sign_in::start_on_thread(0);
    let (sb, s3) = (two_projects(), team_buckets());
    sb.ok(&[
        "buckets",
        "connect",
        "s3://lab-data/atlas/",
        "--project",
        "ATLAS",
    ]);
    for name in ["Batch 3", "Batch 4"] {
        sb.ok(&["analyses", "add", name, "--project", "ATLAS"]);
    }
    let mut env = reach(&s3);
    env.push(("ELRIO_LOG", "engine=debug"));
    let server = sb.serve_with_logins_and(&sign_in, DATA, &env);
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let launch = on("s3://lab-data/atlas/header.txt");
    let log = EventLog::connect(&sb.db).await.unwrap();
    let analyses = log.analyses();
    let beacon = "BEACON".parse().unwrap();
    let move_to_beacon = |n: u64| {
        let (analyses, beacon) = (&analyses, &beacon);
        async move {
            let n = n.to_string().parse().unwrap();
            analyses.file(n, Some(beacon), None).await.unwrap();
        }
    };

    // The analysis moves once the run's files are checked: it doesn't start.
    let start = start_in(&server, &sam, &launch, json!({ "analysis": 1 }));
    let (status, body) = changed_meanwhile(&sb, &server, &log, start, move_to_beacon(1)).await;
    assert!(!status.is_success(), "{body}");
    assert!(
        body.to_string().contains("was moved to another project"),
        "{body}"
    );
    assert_eq!(listed(&server, &priya).await, Vec::<String>::new());

    // A run gets into the analysis while someone asks to move it.
    let (status, body) = start_in(&server, &sam, &launch, json!({ "project": "ATLAS" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let run = body["run_id"].as_str().unwrap().parse().unwrap();
    let to = json!({ "project": "BEACON" });
    let ask = post(&server, Some(&priya), "/api/v1/analyses/2/project", &to);
    let put_in = async {
        let filing = Filing::Analysis(Some("2".parse().unwrap()));
        log.file_run(run, filing, None).await.unwrap();
    };
    let (status, body) = changed_meanwhile(&sb, &server, &log, ask, put_in).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // The analysis moves while someone puts a run in it.
    log.file_run(run, Filing::Analysis(None), None)
        .await
        .unwrap();
    let to = json!({ "analysis": 2 });
    let ask = post(&server, Some(&priya), "/api/v1/runs/COUNT-1/analysis", &to);
    let (status, body) = changed_meanwhile(&sb, &server, &log, ask, move_to_beacon(2)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn a_samplesheet_counts_as_a_file_of_the_run_even_if_the_files_it_names_go_anywhere() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let (sb, s3) = (two_projects(), team_buckets());
    sb.ok(&[
        "buckets",
        "connect",
        "s3://lab-data/atlas/",
        "--project",
        "ATLAS",
    ]);
    sb.ok(&["buckets", "connect", "s3://lab-data/shared/", "--everyone"]);
    let server = sb.serve_with_logins_and(&sign_in, DATA, &reach(&s3));
    let priya = log_in(&server, "priya@example.com").await;
    let sam = log_in(&server, "sam@example.com").await;
    let sheet = "s3://lab-data/atlas/sheet.csv";
    let launch = json!({ "pipeline": "count", "options": { "samplesheet": sheet } });
    let preview = "/api/v1/launches/preview";
    let (_, preview) = post(&server, Some(&sam), preview, &launch).await;
    assert_eq!(preview["only_projects"], json!(["ATLAS"]), "{preview}");
    let beacon = json!({ "project": "BEACON" });
    let (status, body) = start_in(&server, &sam, &launch, beacon.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = start_in(&server, &sam, &launch, json!({ "project": "ATLAS" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let path = "/api/v1/runs/COUNT-1/project";
    let (status, body) = post(&server, Some(&priya), path, &beacon).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn an_agents_request_to_move_an_analysis_is_checked_again_when_it_is_answered() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let (sb, s3) = (two_projects(), team_buckets());
    let bucket = |change: &str, project: &str| {
        let place = "s3://lab-data/atlas/";
        sb.ok(&["buckets", change, place, "--project", project]);
    };
    bucket("connect", "ATLAS");
    bucket("connect", "BEACON");
    sb.ok(&["analyses", "add", "Batch 3", "--project", "ATLAS"]);
    let server = sb.serve_with_logins_and(&sign_in, DATA, &reach(&s3));
    let priya = log_in(&server, "priya@example.com").await;
    let launch = on("s3://lab-data/atlas/header.txt");
    let (status, body) = start_in(&server, &priya, &launch, json!({ "analysis": 1 })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let agent = make_key(&server, &priya, "claude-code").await;
    let to = json!({ "project": "BEACON" });
    let (status, asked) = agent_post(&server, &agent, "/api/v1/analyses/1/project", &to).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    let answer = format!(
        "/api/v1/requests/{}/answer",
        asked["request"].as_str().unwrap()
    );
    let yes = json!({ "approved": true });
    bucket("disconnect", "BEACON");
    let (status, body) = post(&server, Some(&priya), &answer, &yes).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    bucket("connect", "BEACON");
    let (status, body) = post(&server, Some(&priya), &answer, &yes).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_change_is_carried_out_even_if_whoever_asked_goes_away() {
    let sign_in = testkit::sign_in::start_on_thread(0);
    let sb = two_projects();
    sb.ok(&["analyses", "add", "Batch 3", "--project", "ATLAS"]);
    let server = sb.serve_with_logins(&sign_in);
    let priya = log_in(&server, "priya@example.com").await;
    let log = engine::eventlog::EventLog::connect(&sb.db).await.unwrap();
    let to = json!({ "project": "BEACON" });
    let path = "/api/v1/analyses/1/project";
    let still = log.analyses().hold_still().await.unwrap();
    let ask = post(&server, Some(&priya), path, &to);
    let wait = std::time::Duration::from_secs(2);
    assert!(tokio::time::timeout(wait, ask).await.is_err());
    drop(still);
    for _ in 0..50 {
        let (_, analysis) = get(&server, Some(&priya), "/api/v1/analyses/1").await;
        if analysis["project"] == "BEACON" {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the analysis did not move");
}

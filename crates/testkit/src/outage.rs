//! A database that goes away on cue, as when AWS restarts it, for tests
//! that share one Postgres with others and so cannot restart it. A small
//! relay stands between elrio and the database: while it is down, open
//! connections are cut and new ones are closed at once. [`OwnPostgres`] is
//! a real one that a test may do anything to; it needs Docker.

use std::net::SocketAddr;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// When to cut a connection in the middle of a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cut {
    /// The database never gets the statement.
    Before,
    /// The database carries the statement out, and its answer is lost.
    After,
}

#[derive(Debug)]
struct Plan {
    cut: Cut,
    marker: Vec<u8>,
}

/// A relay to a database, which can be taken down and brought back.
#[derive(Debug)]
pub struct Relay {
    url: String,
    up: watch::Sender<bool>,
    plan: Arc<Mutex<Option<Plan>>>,
    answered: Arc<AtomicU64>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Relay {
    /// A relay to the database at `url` (a [`crate::fresh_db`] URL), up.
    #[allow(clippy::expect_used)]
    pub fn new(url: &str) -> Self {
        let (creds, rest) = url.rsplit_once('@').expect("a URL with a user");
        let (target, path) = rest.split_once('/').expect("a URL with a database");
        let target = target.to_owned();
        let (up, watch_up) = watch::channel(true);
        let plan: Arc<Mutex<Option<Plan>>> = Arc::default();
        let answered: Arc<AtomicU64> = Arc::default();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (tell, address) = std::sync::mpsc::channel::<SocketAddr>();
        // Own thread and runtime, so this works from sync and async tests alike.
        std::thread::spawn({
            let (plan, answered) = (plan.clone(), answered.clone());
            move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                rt.block_on(async move {
                    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
                    tell.send(listener.local_addr().expect("an address"))
                        .expect("the test waits for it");
                    tokio::select! {
                        () = accept(listener, target, watch_up, plan, answered) => {}
                        _ = stopped => {}
                    }
                });
            }
        });
        let address = address.recv().expect("the relay starts");
        Self {
            url: format!("{creds}@{address}/{path}"),
            up,
            plan,
            answered,
            stop: Some(stop),
        }
    }

    /// The database's URL through the relay.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Takes the database down: every connection is cut.
    pub fn down(&self) {
        self.up.send_replace(false);
    }

    /// Brings the database back.
    pub fn up(&self) {
        self.up.send_replace(true);
    }

    /// Cuts the next connection that sends `marker`, before the database
    /// gets it.
    pub fn cut_before(&self, marker: &str) {
        self.plan(Cut::Before, marker);
    }

    /// Cuts the next connection that sends `marker`, once the database has
    /// carried the statement out but before its answer arrives.
    pub fn cut_after(&self, marker: &str) {
        self.plan(Cut::After, marker);
    }

    /// How many bytes the database has answered with so far.
    pub fn answered(&self) -> u64 {
        self.answered.load(Ordering::Relaxed)
    }

    /// Whether the planned cut has happened.
    pub fn has_cut(&self) -> bool {
        self.lock().is_none()
    }

    fn plan(&self, cut: Cut, marker: &str) {
        *self.lock() = Some(Plan {
            cut,
            marker: marker.as_bytes().to_vec(),
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Plan>> {
        self.plan.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

async fn accept(
    listener: TcpListener,
    target: String,
    up: watch::Receiver<bool>,
    plan: Arc<Mutex<Option<Plan>>>,
    answered: Arc<AtomicU64>,
) {
    while let Ok((client, _)) = listener.accept().await {
        if !*up.borrow() {
            continue; // closed at once
        }
        let (target, mut up, plan) = (target.clone(), up.clone(), plan.clone());
        let answered = answered.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = relay(client, &target, &plan, &answered) => {}
                _ = up.wait_for(|up| !*up) => {}
            }
        });
    }
}

/// What Postgres sends once a statement outside a transaction is done.
const READY: [u8; 6] = [b'Z', 0, 0, 0, 5, b'I'];

async fn relay(
    mut client: TcpStream,
    target: &str,
    plan: &Mutex<Option<Plan>>,
    answered: &AtomicU64,
) {
    let Ok(mut server) = TcpStream::connect(target).await else {
        return;
    };
    let _ = client.set_nodelay(true);
    let _ = server.set_nodelay(true);
    let (mut from_client, mut from_server) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    let mut cutting = false;
    loop {
        tokio::select! {
            n = client.read(&mut from_client) => {
                let Ok(n @ 1..) = n else { return };
                let sent = &from_client[..n];
                {
                    let mut plan = plan.lock().unwrap_or_else(|e| e.into_inner());
                    let cut = plan
                        .as_ref()
                        .filter(|p| sent.windows(p.marker.len()).any(|w| w == p.marker))
                        .map(|p| p.cut);
                    if cut.is_some() {
                        *plan = None;
                    }
                    match cut {
                        Some(Cut::Before) => return,
                        Some(Cut::After) => cutting = true,
                        None => {}
                    }
                }
                if server.write_all(sent).await.is_err() { return }
            }
            n = server.read(&mut from_server) => {
                let Ok(n @ 1..) = n else { return };
                let answer = &from_server[..n];
                answered.fetch_add(n as u64, Ordering::Relaxed);
                if cutting {
                    if answer.ends_with(&READY) { return }
                    continue;
                }
                if client.write_all(answer).await.is_err() { return }
            }
        }
    }
}

/// A Postgres of a test's own, in Docker, removed when dropped.
#[derive(Debug)]
pub struct OwnPostgres {
    name: String,
    port: u16,
}

#[allow(clippy::expect_used)]
fn docker(args: &[&str]) -> String {
    let out = Command::new("docker")
        .args(args)
        .output()
        .expect("docker runs");
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

impl OwnPostgres {
    /// Starts one and waits until it can be used.
    #[allow(clippy::new_without_default, clippy::expect_used)]
    pub fn new() -> Self {
        let name = format!("elrio-restart-{}", ulid::Ulid::generate()).to_lowercase();
        // Chosen here, since a port Docker chooses changes on a restart.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("a free port")
            .port();
        let publish = format!("127.0.0.1:{port}:5432");
        let mut args = vec!["run", "-d", "--name", &name, "-p", &publish];
        // Its name is its password, so that nobody takes another one for it
        // that later gets its address.
        let password = format!("POSTGRES_PASSWORD={name}");
        for v in ["POSTGRES_USER=elrio", &password, "POSTGRES_DB=elrio"] {
            args.extend(["-e", v]);
        }
        args.push("postgres:17");
        docker(&args);
        let pg = Self { name, port };
        pg.wait_until_open();
        pg
    }

    /// Its URL, the same after a restart.
    pub fn url(&self) -> String {
        format!(
            "postgres://elrio:{}@127.0.0.1:{}/elrio",
            self.name, self.port
        )
    }

    /// Its URL on Docker's own network, with nothing in between that would
    /// answer for it. Only on Linux.
    pub fn url_without_proxy(&self) -> String {
        let address = "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}";
        let ip = docker(&["inspect", "-f", address, &self.name]);
        format!("postgres://elrio:{}@{ip}:5432/elrio", self.name)
    }

    /// Stops it and starts it again.
    pub fn restart(&self) {
        docker(&["restart", &self.name]);
    }

    /// One of its processes crashes, so it ends every connection and
    /// recovers, without starting anew. Returns once it is open again.
    #[allow(clippy::expect_used)]
    pub fn crash(&self) {
        let pid = self
            .psql("SELECT pid FROM pg_stat_activity WHERE backend_type = 'walwriter'")
            .expect("it is open");
        docker(&["exec", &self.name, "kill", "-9", &pid]);
        let deadline = Instant::now() + Duration::from_secs(60);
        let same = || {
            self.psql("SELECT pid FROM pg_stat_activity WHERE backend_type = 'walwriter'")
                .is_none_or(|now| now == pid)
        };
        while same() {
            assert!(Instant::now() < deadline, "Postgres did not recover");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Takes it off the network: nothing it is sent arrives, and nobody is
    /// told.
    pub fn vanish(&self) {
        docker(&["network", "disconnect", "-f", "bridge", &self.name]);
    }

    /// What `query` answers, if it can be asked.
    fn psql(&self, query: &str) -> Option<String> {
        let out = Command::new("docker")
            .args(["exec", &self.name, "psql", "-h", "127.0.0.1"])
            .args(["-U", "elrio", "-Atc", query])
            .output()
            .ok()?;
        let said = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.status.success() && !said.is_empty()).then_some(said)
    }

    fn wait_until_open(&self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        // The first start opens a socket only while it sets up, so this
        // asks over the network.
        while self.psql("SELECT 1").is_none() {
            assert!(Instant::now() < deadline, "Postgres did not start");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for OwnPostgres {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", "-v", &self.name])
            .output();
    }
}

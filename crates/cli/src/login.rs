//! `elrio login <address> --agent <name>`: an agent on this computer gets
//! its own key from a server with logins, through the person's browser,
//! with nothing to copy and paste (ARCHITECTURE.md §19). Without `--agent`,
//! the person's own command line gets a key that reads as them, kept apart
//! from agents' keys so that no agent ever uses it.
//!
//! The laptop listens on a port of its own (127.0.0.1 only) and opens the
//! server's page with a challenge: the hash of a verifier that never leaves
//! the laptop until the end. The person signs in, if they have not, and
//! presses Allow. The page brings a code back to the laptop, which
//! collects the key with the code and the verifier. A code alone is no use
//! to anyone who sees it, and it lapses after 5 minutes.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// How long `elrio login` waits for the person in the browser.
const WAIT: Duration = Duration::from_secs(10 * 60);

/// An agent's key for one server, as `elrio login` saved it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Saved {
    pub agent: String,
    pub key: String,
    /// Where something in front of the server checks sign-ins too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front: Option<FrontLogin>,
}

/// The header an elrio key travels in when `Authorization` holds the access
/// token that the load balancer in front checks.
pub const KEY_HEADER: &str = "elrio-key";

/// This computer's own sign-in at the service that the load balancer in front
/// of elrio trusts (ARCHITECTURE.md §19): what gets a new access token, each of
/// which lasts minutes.
#[derive(Clone, Serialize, Deserialize)]
pub struct FrontLogin {
    token_url: String,
    client: String,
    refresh: String,
}

impl std::fmt::Debug for FrontLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrontLogin")
            .field("token_url", &self.token_url)
            .finish_non_exhaustive()
    }
}

/// The sign-in service's answer to a code or a refresh token.
#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    /// Only the answer to a code has one.
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: u64,
}

/// The access tokens this process has, by refresh token, and until when each
/// is used: a minute before it ends.
static ACCESS: tokio::sync::Mutex<BTreeMap<String, (String, Instant)>> =
    tokio::sync::Mutex::const_new(BTreeMap::new());

impl FrontLogin {
    /// The request with an access token. Without one, such as once the person
    /// was removed, it goes as it is, and what stands in front refuses it.
    pub async fn pass(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.access().await {
            Ok(token) => req.bearer_auth(token),
            Err(e) => {
                tracing::warn!(error = format!("{e:#}"), "could not renew this sign-in");
                req
            }
        }
    }

    async fn access(&self) -> Result<String> {
        let mut all = ACCESS.lock().await;
        if let Some((token, until)) = all.get(&self.refresh)
            && Instant::now() < *until
        {
            return Ok(token.clone());
        }
        let got = tokens(
            &self.token_url,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &self.client),
                ("refresh_token", &self.refresh),
            ],
        )
        .await?;
        let until = Instant::now() + Duration::from_secs(got.expires_in.saturating_sub(60));
        all.insert(self.refresh.clone(), (got.access_token.clone(), until));
        Ok(got.access_token)
    }
}

async fn tokens(url: &str, form: &[(&str, &str)]) -> Result<Tokens> {
    // Encoded as an address's query is, which is how a form is sent.
    let body = reqwest::Url::parse_with_params("http://form.invalid", form)?
        .query()
        .unwrap_or_default()
        .to_owned();
    let res = reqwest::Client::new()
        .post(url)
        .timeout(Duration::from_secs(30))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .with_context(|| format!("reaching the sign-in service at {url}"))?;
    let status = res.status();
    if !status.is_success() {
        let body: serde_json::Value = res.json().await.unwrap_or_default();
        let why = body["error"].as_str().unwrap_or("no reason given");
        bail!("the sign-in service answered {status}: {why}");
    }
    res.json()
        .await
        .context("the sign-in service's answer was not understood")
}

/// A sign-in of this computer's own at the service, on its way through the
/// person's browser, which is signed in there already.
struct FrontFlow {
    /// The service's page to send the browser to.
    page: String,
    token_url: String,
    client: String,
    redirect: String,
    state: String,
    verifier: String,
}

impl FrontFlow {
    async fn start(issuer: &str, client: &str, port: u16) -> Result<Self> {
        let issuer = issuer.trim_end_matches('/');
        // Its tokens travel to it, so only over HTTPS, but for a test's own.
        if !issuer.starts_with("https://") && !issuer.starts_with("http://127.0.0.1:") {
            bail!("the sign-in service {issuer} is not reached over https");
        }
        let about: serde_json::Value = reqwest::Client::new()
            .get(format!("{issuer}/.well-known/openid-configuration"))
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .with_context(|| format!("reaching the sign-in service at {issuer}"))?
            .error_for_status()?
            .json()
            .await?;
        let named = |k: &str| {
            about[k]
                .as_str()
                .map(str::to_owned)
                .with_context(|| format!("the sign-in service {issuer} names no {k}"))
        };
        let (challenge, verifier) = openidconnect::PkceCodeChallenge::new_random_sha256();
        let state = random_hex()?;
        let redirect = format!("http://127.0.0.1:{port}/signed-in");
        let mut page = reqwest::Url::parse(&named("authorization_endpoint")?)?;
        page.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client)
            .append_pair("redirect_uri", &redirect)
            .append_pair("scope", "openid")
            .append_pair("state", &state)
            .append_pair("code_challenge", challenge.as_str())
            .append_pair("code_challenge_method", "S256");
        Ok(Self {
            page: page.into(),
            token_url: named("token_endpoint")?,
            client: client.to_owned(),
            redirect,
            state,
            verifier: verifier.secret().clone(),
        })
    }

    async fn finish(self, code: &str) -> Result<FrontLogin> {
        let got = tokens(
            &self.token_url,
            &[
                ("grant_type", "authorization_code"),
                ("client_id", &self.client),
                ("code", code),
                ("redirect_uri", &self.redirect),
                ("code_verifier", &self.verifier),
            ],
        )
        .await?;
        Ok(FrontLogin {
            token_url: self.token_url,
            client: self.client,
            refresh: got
                .refresh_token
                .context("the sign-in service gave nothing to renew this sign-in with")?,
        })
    }
}

/// The name keys are kept under in the operating system's keychain; each
/// server's key is filed under its address.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
const SERVICE: &str = "elrio";

/// The operating system's own store for secrets: the Keychain on macOS and
/// Credential Manager on Windows. It gives the key to `elrio` only, and
/// asks the person before giving it to any other program.
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod keychain {
    use std::sync::Arc;

    use anyhow::Result;
    use keyring_core::{CredentialStore, Entry};

    pub const NAME: &str = if cfg!(target_os = "macos") {
        "your Keychain"
    } else {
        "Windows Credential Manager"
    };

    fn entry(service: &str, user: &str) -> Result<Entry> {
        #[cfg(target_os = "macos")]
        let store: Arc<CredentialStore> = apple_native_keyring_store::keychain::Store::new()?;
        #[cfg(target_os = "windows")]
        let store: Arc<CredentialStore> = windows_native_keyring_store::Store::new()?;
        Ok(Entry::new_in_store(&store, service, user)?)
    }

    pub fn set(service: &str, user: &str, secret: &str) -> Result<()> {
        entry(service, user)?.set_password(secret)?;
        Ok(())
    }

    pub fn get(service: &str, user: &str) -> Option<String> {
        entry(service, user).ok()?.get_password().ok()
    }

    #[cfg(test)]
    pub fn delete(service: &str, user: &str) -> Result<()> {
        entry(service, user)?.delete_credential()?;
        Ok(())
    }
}

/// Whether to keep keys in the operating system's keychain: where there is
/// one, unless `ELRIO_KEY_STORE=file` asks for the file.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn use_keychain() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
        && std::env::var("ELRIO_KEY_STORE").as_deref() != Ok("file")
}

/// Where a key was kept.
enum Kept {
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    Keychain(&'static str),
    File(PathBuf),
}

/// Where keys are kept without a keychain, readable by this person only.
fn keys_file() -> Option<PathBuf> {
    Some(config_dir()?.join("keys.json"))
}

/// elrio's own folder for this person: `$XDG_CONFIG_HOME/elrio`, or
/// `~/.config/elrio`.
pub fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("elrio"))
}

fn address_key(address: &str) -> String {
    address.trim_end_matches('/').to_owned()
}

fn read_all() -> BTreeMap<String, Saved> {
    keys_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Where the command line's own key for a server is filed: apart from
/// the agent's, which is filed under the address alone.
fn command_line_slot(address: &str) -> String {
    format!("command-line {}", address_key(address))
}

/// Where one agent's key for a server is filed.
fn agent_slot(address: &str, agent: &str) -> String {
    format!("agent {agent} {}", address_key(address))
}

/// The key `elrio login --agent` saved for this agent on this server. With
/// no agent named, as in settings made before agents were, the key filed
/// under the address alone: the first agent's.
pub fn saved(address: &str, agent: Option<&str>) -> Option<Saved> {
    let first = saved_in(&address_key(address));
    match agent {
        None => first,
        Some(a) => saved_in(&agent_slot(address, a)).or_else(|| first.filter(|s| s.agent == a)),
    }
}

/// The command line's own key that `elrio login` saved for this server.
fn command_line_key(address: &str) -> Option<Saved> {
    saved_in(&command_line_slot(address))
}

fn saved_in(slot: &str) -> Option<Saved> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if use_keychain()
        && let Some(s) = keychain::get(SERVICE, slot)
        && let Ok(s) = serde_json::from_str(&s)
    {
        return Some(s);
    }
    read_all().remove(slot)
}

/// Keeps the key in the keychain where there is one, and otherwise in the
/// file, in its slot.
fn keep(slot: &str, saved: Saved) -> Result<Kept> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if use_keychain() {
        match keychain::set(SERVICE, slot, &serde_json::to_string(&saved)?) {
            Ok(()) => {
                // An older copy in the file would only linger.
                if read_all().contains_key(slot) {
                    forget_in_file(slot)?;
                }
                return Ok(Kept::Keychain(keychain::NAME));
            }
            Err(e) => eprintln!(
                "warning: could not keep the key in {}: {e:#}",
                keychain::NAME
            ),
        }
    }
    save(slot, Some(saved)).map(Kept::File)
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn forget_in_file(slot: &str) -> Result<PathBuf> {
    save(slot, None)
}

/// Writes the file with this slot's key set to `saved`, or removed.
fn save(slot: &str, saved: Option<Saved>) -> Result<PathBuf> {
    let file = keys_file().context("no home folder to keep the key in: set HOME")?;
    let dir = file.parent().context("the keys file has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    let mut all = read_all();
    match saved {
        Some(s) => all.insert(slot.to_owned(), s),
        None => all.remove(slot),
    };
    let text = serde_json::to_string_pretty(&all)?;
    // Written beside it, then moved over it, readable by this person only.
    let tmp = dir.join(".keys.json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let mut f = options
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, &file).with_context(|| format!("writing {}", file.display()))?;
    Ok(file)
}

fn random_hex() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Opens `url` in the person's browser, if this computer has a way to.
pub fn open_browser(url: &str) {
    let tries: &[&str] = if cfg!(target_os = "macos") {
        &["open"]
    } else {
        &["xdg-open", "wslview"]
    };
    for program in tries {
        let opened = std::process::Command::new(program)
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if opened.is_ok_and(|s| s.success()) {
            return;
        }
    }
}

/// What the browser brought back to the laptop.
enum Answer {
    /// The code, and the browser's connection, kept open until the key is
    /// collected so that its tab can say how it went. Also the issuer and
    /// client of the service to sign in at first, if something in front of
    /// the server asks for that.
    Code(String, TcpStream, Option<(String, String)>),
    Cancelled,
}

/// Answers one request to the laptop's port: `Some` once the browser has
/// brought this login's answer to `path`, `None` for anything else.
async fn answer(mut stream: TcpStream, path: &str, state: &str) -> Result<Option<Answer>> {
    let mut buf = vec![0u8; 8192];
    let mut len = 0;
    while len < buf.len() {
        let n = stream.read(&mut buf[len..]).await?;
        if n == 0 {
            break;
        }
        len += n;
        if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..len]);
    let target = head
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("GET "))
        .and_then(|l| l.split(' ').next())
        .unwrap_or_default();
    let url = reqwest::Url::parse(&format!("http://127.0.0.1{target}")).ok();
    let pairs: BTreeMap<String, String> = url
        .as_ref()
        .map(|u| u.query_pairs().into_owned().collect())
        .unwrap_or_default();
    let ours = url.as_ref().is_some_and(|u| u.path() == path)
        && pairs.get("state").map(String::as_str) == Some(state);
    if !ours {
        let text = "This is not the answer elrio login is waiting for.";
        respond(&mut stream, "400 Bad Request", text).await;
        return Ok(None);
    }
    if let Some(code) = pairs.get("code") {
        let front = pairs
            .get("issuer")
            .cloned()
            .zip(pairs.get("client").cloned());
        return Ok(Some(Answer::Code(code.to_owned(), stream, front)));
    }
    let text = "Cancelled: no key was made. You can close this tab.";
    respond(&mut stream, "200 OK", text).await;
    Ok(Some(Answer::Cancelled))
}

async fn respond(stream: &mut TcpStream, status: &str, text: &str) {
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>elrio</title>\
         <body style=\"font-family:system-ui,sans-serif;max-width:36rem;margin:4rem auto;padding:0 1rem\">\
         <p>{escaped}</p></body>"
    );
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// `elrio login <address> [--agent <agent>]`: without an agent, the command
/// line itself, acting as the person.
pub async fn login(address: &str, agent: Option<&str>, browser: bool) -> Result<ExitCode> {
    let address = address_key(address);
    let parsed = reqwest::Url::parse(&address).with_context(|| {
        format!("{address} is not an address, such as https://elrio.example.com")
    })?;
    if !matches!(parsed.scheme(), "https" | "http") {
        bail!("{address} is not an address, such as https://elrio.example.com");
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .context("listening on this computer for the browser's answer")?;
    let port = listener.local_addr()?.port();
    let state = random_hex()?;
    let verifier = random_hex()?;
    let mut page = parsed.join("/agents/connect")?;
    {
        let mut q = page.query_pairs_mut();
        match agent {
            Some(a) => q.append_pair("agent", a),
            None => q.append_pair("as", "person"),
        };
        q.append_pair("port", &port.to_string())
            .append_pair("state", &state)
            .append_pair("challenge", &engine::accounts::challenge(&verifier));
    }
    match agent {
        Some(a) => eprintln!("Connecting the agent {a} to {address}: allow it in your browser."),
        None => eprintln!("Signing this command line in to {address}: allow it in your browser."),
    }
    eprintln!("If no browser opens, go to: {page}");
    if browser {
        open_browser(page.as_str());
    }
    let (code, mut stream, front) = match brought(&listener, "/done", &state).await? {
        Answer::Code(c, s, f) => (c, s, f),
        Answer::Cancelled => {
            eprintln!("error: cancelled in the browser, so no key was made");
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut passes = None;
    if let Some((issuer, client)) = front {
        match sign_in_in_front(&listener, stream, port, &issuer, &client).await? {
            Some((login, s)) => (passes, stream) = (Some(login), s),
            None => {
                eprintln!("error: cancelled in the browser, so no key was made");
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    let collected = collect(&address, &code, &verifier, passes.as_ref()).await;
    let text = match (&collected, agent) {
        (Ok(_), Some(a)) => format!("{a} is connected. You can close this tab."),
        (Ok(_), None) => "Your command line is signed in. You can close this tab.".to_owned(),
        (Err(e), _) => format!("Not connected: {e:#}"),
    };
    respond(&mut stream, "200 OK", &text).await;
    let made = collected?;
    let key = Saved {
        agent: made.key.agent.clone(),
        key: made.token,
        front: passes,
    };
    let key_to_ask = key.clone();
    let kept = match agent {
        None => keep(&command_line_slot(&address), key)?,
        Some(_) => {
            // The address alone stays the first agent's, so that a second
            // one never makes the first act under its name.
            let first = saved_in(&address_key(&address));
            if first.is_none_or(|f| f.agent == key.agent) {
                keep(&address_key(&address), key.clone())?;
            }
            keep(&agent_slot(&address, &made.key.agent), key)?
        }
    };
    let place = match kept {
        Kept::Keychain(name) => name.to_owned(),
        Kept::File(f) => format!("{}, which only you can read", f.display()),
    };
    if agent.is_none() {
        let name = whose(&address, &key_to_ask)
            .await
            .unwrap_or_else(|_| "you".into());
        eprintln!(
            "This command line is signed in to {address} as {name}, until {}. Its key is in {place}.",
            engine::accounts::day(made.key.expires_ms),
        );
        eprintln!(
            "Commands with --api {address} now look at it as you, and so do all that look after: export {}={address}",
            crate::through::ADDRESS
        );
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!(
        "{} is connected to {address}, acting for you, until {}. Its key is in {place}.",
        made.key.agent,
        engine::accounts::day(made.key.expires_ms),
    );
    eprintln!(
        "For Claude Code, run: claude mcp add elrio -- elrio mcp --api {address} --agent {}",
        made.key.agent
    );
    Ok(ExitCode::SUCCESS)
}

/// Waits for the browser to bring this login's answer to `path`.
async fn brought(listener: &TcpListener, path: &str, state: &str) -> Result<Answer> {
    tokio::time::timeout(WAIT, async {
        loop {
            let (stream, _) = listener.accept().await?;
            if let Some(a) = answer(stream, path, state).await? {
                return anyhow::Ok(a);
            }
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("nobody allowed it in the browser within 10 minutes"))?
}

/// Signs this computer in at the service that what stands in front of the
/// server trusts, by sending the browser on from `stream`. The person signed
/// in there a moment ago, so they see nothing of it. None if they cancelled.
async fn sign_in_in_front(
    listener: &TcpListener,
    mut stream: TcpStream,
    port: u16,
    issuer: &str,
    client: &str,
) -> Result<Option<(FrontLogin, TcpStream)>> {
    let flow = match FrontFlow::start(issuer, client, port).await {
        Ok(f) => f,
        Err(e) => {
            respond(&mut stream, "200 OK", &format!("Not connected: {e:#}")).await;
            return Err(e);
        }
    };
    let on = format!(
        "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        flow.page
    );
    stream.write_all(on.as_bytes()).await?;
    let _ = stream.shutdown().await;
    let state = flow.state.clone();
    match brought(listener, "/signed-in", &state).await? {
        Answer::Cancelled => Ok(None),
        Answer::Code(code, mut stream, _) => match flow.finish(&code).await {
            Ok(login) => Ok(Some((login, stream))),
            Err(e) => {
                respond(&mut stream, "200 OK", &format!("Not connected: {e:#}")).await;
                Err(e)
            }
        },
    }
}

/// A request with a key, and with what gets it past what stands in front.
async fn with_key(req: reqwest::RequestBuilder, key: &Saved) -> reqwest::RequestBuilder {
    match &key.front {
        Some(f) => f.pass(req).await.header(KEY_HEADER, &key.key),
        None => req.bearer_auth(&key.key),
    }
}

/// The name of the person a key acts as.
async fn whose(address: &str, key: &Saved) -> Result<String> {
    let req = reqwest::Client::new().get(format!("{address}/api/v1/permissions"));
    let p: engine::launch::Permissions = with_key(req, key)
        .await
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    p.account
        .map(|a| a.name)
        .context("the server named nobody for this key")
}

/// A request to an `elrio serve` from a command, signed in as the person
/// if `elrio login` signed this command line in to it.
pub async fn signed_in(req: reqwest::RequestBuilder, api: &str) -> reqwest::RequestBuilder {
    match command_line_key(api) {
        Some(key) => with_key(req, &key).await,
        None => req,
    }
}

async fn collect(
    address: &str,
    code: &str,
    verifier: &str,
    front: Option<&FrontLogin>,
) -> Result<engine::launch::MadeKey> {
    let mut req = reqwest::Client::new().post(format!("{address}/api/v1/keys/collect"));
    if let Some(f) = front {
        req = f.pass(req).await;
    }
    let res = req
        .json(&engine::launch::CollectKey {
            code: code.to_owned(),
            verifier: verifier.to_owned(),
        })
        .send()
        .await
        .with_context(|| format!("reaching {address}"))?;
    let status = res.status();
    let body: serde_json::Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        let why = body["error"].as_str().unwrap_or("no reason given");
        bail!("{address} answered {status}: {why}");
    }
    Ok(serde_json::from_value(body)?)
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_key_is_kept_in_the_operating_systems_keychain() {
        // Its own name, so that a person's real keys are never touched.
        let service = format!("elrio-test-{}", super::random_hex().unwrap());
        let user = "https://elrio.example.com";
        super::keychain::set(&service, user, "elrio_key_test").unwrap();
        assert_eq!(
            super::keychain::get(&service, user).as_deref(),
            Some("elrio_key_test")
        );
        super::keychain::delete(&service, user).unwrap();
        assert_eq!(super::keychain::get(&service, user), None);
    }
}

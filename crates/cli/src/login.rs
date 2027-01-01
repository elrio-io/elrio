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
use std::time::Duration;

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
pub fn command_line_key(address: &str) -> Option<String> {
    saved_in(&command_line_slot(address)).map(|s| s.key)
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
    /// collected so that its tab can say how it went.
    Code(String, TcpStream),
    Cancelled,
}

/// Answers one request to the laptop's port: `Some` once the browser has
/// brought this login's answer, `None` for anything else.
async fn answer(mut stream: TcpStream, state: &str) -> Result<Option<Answer>> {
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
    let ours = url.as_ref().is_some_and(|u| u.path() == "/done")
        && pairs.get("state").map(String::as_str) == Some(state);
    if !ours {
        let text = "This is not the answer elrio login is waiting for.";
        respond(&mut stream, "400 Bad Request", text).await;
        return Ok(None);
    }
    if let Some(code) = pairs.get("code") {
        return Ok(Some(Answer::Code(code.to_owned(), stream)));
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
    let got = tokio::time::timeout(WAIT, async {
        loop {
            let (stream, _) = listener.accept().await?;
            if let Some(a) = answer(stream, &state).await? {
                return anyhow::Ok(a);
            }
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("nobody allowed it in the browser within 10 minutes"))??;
    let (code, mut stream) = match got {
        Answer::Code(c, s) => (c, s),
        Answer::Cancelled => {
            eprintln!("error: cancelled in the browser, so no key was made");
            return Ok(ExitCode::FAILURE);
        }
    };
    let collected = collect(&address, &code, &verifier).await;
    let text = match (&collected, agent) {
        (Ok(_), Some(a)) => format!("{a} is connected. You can close this tab."),
        (Ok(_), None) => "Your command line is signed in. You can close this tab.".to_owned(),
        (Err(e), _) => format!("Not connected: {e:#}"),
    };
    respond(&mut stream, "200 OK", &text).await;
    let made = collected?;
    let token = made.token.clone();
    let key = Saved {
        agent: made.key.agent.clone(),
        key: made.token,
    };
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
        let name = whose(&address, &token)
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

/// The name of the person a key acts as.
async fn whose(address: &str, token: &str) -> Result<String> {
    let p: engine::launch::Permissions = reqwest::Client::new()
        .get(format!("{address}/api/v1/permissions"))
        .bearer_auth(token)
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
pub fn signed_in(req: reqwest::RequestBuilder, api: &str) -> reqwest::RequestBuilder {
    match command_line_key(api) {
        Some(key) => req.bearer_auth(key),
        None => req,
    }
}

async fn collect(address: &str, code: &str, verifier: &str) -> Result<engine::launch::MadeKey> {
    let res = reqwest::Client::new()
        .post(format!("{address}/api/v1/keys/collect"))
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

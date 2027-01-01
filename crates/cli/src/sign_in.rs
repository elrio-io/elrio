//! Logging people in through a sign-in service over OpenID Connect
//! (ARCHITECTURE.md §19). elrio keeps no passwords: the service says who a
//! person is, and the accounts say whether they may come in.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use axum::http::HeaderMap;
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
use openidconnect::{
    AsyncHttpClient, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointMaybeSet,
    EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, IssuerUrl, Nonce, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};

/// The cookie that holds a login.
pub const LOGIN_COOKIE: &str = "elrio_login";
/// The cookie that ties a sign-in to the browser that started it.
pub const FLOW_COOKIE: &str = "elrio_sign_in";
/// The cookies that hold a sign-in at AWS's load balancer, which splits a
/// long one in up to four.
pub const FRONT_COOKIES: [&str; 4] = [
    "AWSELBAuthSessionCookie-0",
    "AWSELBAuthSessionCookie-1",
    "AWSELBAuthSessionCookie-2",
    "AWSELBAuthSessionCookie-3",
];
/// How long someone has to finish signing in at the service.
const FLOW_LIFE: Duration = Duration::from_secs(600);

/// `elrio serve --sign-in …`.
#[derive(Debug, Clone)]
pub struct Options {
    /// The service's issuer URL, such as
    /// `https://login.microsoftonline.com/<tenant>/v2.0`.
    pub issuer: String,
    pub client_id: String,
    /// From `ELRIO_SIGN_IN_SECRET`, never the command line.
    pub secret: Option<String>,
    /// The address people use to reach this server, such as
    /// `https://elrio.example.com`.
    pub address: String,
    /// The command line's own client at the service, where a load balancer
    /// in front of elrio checks sign-ins (`--sign-in-front`).
    pub front: Option<String>,
}

type Client = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

/// The HTTP calls to the sign-in service, through our own `reqwest`, never
/// following redirects.
#[derive(Debug, Clone)]
struct Http(reqwest::Client);

#[derive(Debug)]
struct HttpError(String);

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HttpError {}

impl<'c> AsyncHttpClient<'c> for Http {
    type Error = HttpError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let req = reqwest::Request::try_from(request).map_err(|e| HttpError(e.to_string()))?;
            let res = self
                .0
                .execute(req)
                .await
                .map_err(|e| HttpError(e.to_string()))?;
            let mut out = http::Response::builder().status(res.status());
            for (k, v) in res.headers() {
                out = out.header(k, v);
            }
            let body = res.bytes().await.map_err(|e| HttpError(e.to_string()))?;
            out.body(body.to_vec())
                .map_err(|e| HttpError(e.to_string()))
        })
    }
}

/// A sign-in under way: what to check when the person comes back.
struct Flow {
    nonce: Nonce,
    verifier: PkceCodeVerifier,
    back_to: String,
    made: Instant,
}

/// Who the service says signed in.
#[derive(Debug, Clone)]
pub struct Signed {
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    /// The service checked the address: `email_verified`, or Microsoft's
    /// `xms_edov` (email domain owner verified).
    pub email_verified: bool,
    /// The company that manages a Google account (`hd`).
    pub hosted_domain: Option<String>,
    /// The person's name, as the service gives it.
    pub name: Option<String>,
    /// The page to go back to.
    pub back_to: String,
}

/// A connected sign-in service.
pub struct SignIn {
    client: Client,
    http: Http,
    /// The address people use, without a trailing `/`.
    pub address: String,
    /// What a laptop signs in with to get past what stands in front.
    pub front: Option<engine::launch::Front>,
    flows: Mutex<BTreeMap<String, Flow>>,
}

impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIn")
            .field("address", &self.address)
            .finish()
    }
}

/// A path on this server to go back to after signing in, or `/`. It is read
/// as a browser reads it, and kept as it was understood: browsers drop some
/// characters and take others for `/`, so the text alone can mislead.
pub fn safe_path(p: Option<&str>) -> String {
    let read = |p: &str| {
        let here = reqwest::Url::parse("http://here.invalid/").ok()?;
        let to = here.join(p).ok()?;
        let path = to.as_str().strip_prefix("http://here.invalid")?;
        (path.starts_with('/') && !path.starts_with("//")).then(|| path.to_owned())
    };
    p.filter(|p| p.starts_with('/'))
        .and_then(read)
        .unwrap_or_else(|| "/".to_owned())
}

/// A cookie's value from the request's `Cookie` headers.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_owned())
}

impl SignIn {
    /// Fetches the service's discovery document, or fails to start.
    pub async fn connect(o: Options) -> Result<Self> {
        let http = Http(
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        );
        let issuer = IssuerUrl::new(o.issuer.clone())
            .with_context(|| format!("--sign-in {} is not a URL", o.issuer))?;
        let meta = CoreProviderMetadata::discover_async(issuer, &http)
            .await
            .map_err(|e| anyhow!("could not reach the sign-in service at {}: {e}", o.issuer))?;
        let address = o.address.trim_end_matches('/').to_owned();
        let redirect = RedirectUrl::new(format!("{address}/sign-in/done"))
            .with_context(|| format!("--address {} is not a URL", o.address))?;
        let client = CoreClient::from_provider_metadata(
            meta,
            ClientId::new(o.client_id),
            o.secret.map(ClientSecret::new),
        )
        .set_redirect_uri(redirect);
        Ok(Self {
            client,
            http,
            address,
            front: o.front.map(|client| engine::launch::Front {
                issuer: o.issuer,
                client,
            }),
            flows: Mutex::new(BTreeMap::new()),
        })
    }

    /// Whether logins travel only over HTTPS.
    pub fn secure(&self) -> bool {
        self.address.starts_with("https://")
    }

    /// Starts a sign-in: the service's address to send the browser to, and
    /// the state to keep in its cookie.
    pub fn start(&self, back_to: String) -> Result<(String, String)> {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state, nonce) = self
            .client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .add_scope(Scope::new("email".into()))
            .add_scope(Scope::new("profile".into()))
            .set_pkce_challenge(challenge)
            .url();
        let mut flows = self
            .flows
            .lock()
            .map_err(|_| anyhow!("sign-in lock poisoned"))?;
        flows.retain(|_, f| f.made.elapsed() < FLOW_LIFE);
        flows.insert(
            state.secret().clone(),
            Flow {
                nonce,
                verifier,
                back_to,
                made: Instant::now(),
            },
        );
        Ok((url.to_string(), state.secret().clone()))
    }

    /// Finishes a sign-in: trades the code for tokens and checks the ID
    /// token. The message of an error is for the person.
    pub async fn finish(
        &self,
        code: &str,
        state: &str,
        browser_state: Option<&str>,
    ) -> Result<Signed, String> {
        if browser_state != Some(state) {
            return Err("this sign-in was not started in this browser; start again".into());
        }
        let flow = self
            .flows
            .lock()
            .map_err(|_| "sign-in lock poisoned".to_owned())?
            .remove(state)
            .filter(|f| f.made.elapsed() < FLOW_LIFE)
            .ok_or("this sign-in took too long or was used already; start again")?;
        let tokens = self
            .client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|e| format!("the sign-in service gave no token address: {e}"))?
            .set_pkce_verifier(flow.verifier)
            .request_async(&self.http)
            .await
            .map_err(|e| format!("the sign-in service refused the sign-in: {e}"))?;
        let id_token = tokens
            .id_token()
            .ok_or("the sign-in service did not say who you are")?;
        let claims = id_token
            .claims(&self.client.id_token_verifier(), &flow.nonce)
            .map_err(|e| format!("the sign-in service's answer could not be trusted: {e}"))?;
        // Google's and Microsoft's own claims, from the token whose
        // signature and claims were just checked.
        let extra = payload(&id_token.to_string()).unwrap_or_default();
        let edov = match &extra["xms_edov"] {
            serde_json::Value::Bool(b) => *b,
            serde_json::Value::Number(n) => n.as_u64() == Some(1),
            serde_json::Value::String(t) => t == "1" || t.eq_ignore_ascii_case("true"),
            _ => false,
        };
        Ok(Signed {
            issuer: claims.issuer().as_str().to_owned(),
            subject: claims.subject().as_str().to_owned(),
            email: claims.email().map(|e| e.as_str().to_owned()),
            email_verified: claims.email_verified().unwrap_or(false) || edov,
            hosted_domain: extra["hd"].as_str().map(str::to_owned),
            name: claims
                .name()
                .and_then(|n| n.get(None))
                .map(|n| n.as_str().trim().to_owned())
                .filter(|n| !n.is_empty()),
            back_to: flow.back_to,
        })
    }
}

/// Google's issuer.
pub const GOOGLE: &str = "https://accounts.google.com";

/// The issuer URL that `--sign-in` names: `google`, `microsoft:<tenant>`
/// (a domain or tenant ID), or the URL itself.
pub fn issuer_for(named: &str) -> Result<String> {
    if named == "google" {
        return Ok(GOOGLE.to_owned());
    }
    if let Some(tenant) = named.strip_prefix("microsoft:") {
        let tenant = tenant.trim();
        if tenant.is_empty()
            || ["common", "organizations", "consumers"].contains(&tenant.to_lowercase().as_str())
            || !tenant
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            bail!(
                "--sign-in microsoft:{tenant}: name the company's own directory, by its domain or tenant ID, such as microsoft:example.com"
            );
        }
        return Ok(format!("https://login.microsoftonline.com/{tenant}/v2.0"));
    }
    Ok(named.to_owned())
}

/// Whether someone the service vouches for may join through the directory
/// switch, open for `domain`: a checked email at that domain, and, from
/// Google, an account that company manages.
pub fn may_join(signed: &Signed, domain: &str) -> bool {
    let Some(email) = signed.email.as_deref().filter(|_| signed.email_verified) else {
        return false;
    };
    let at = email.rsplit_once('@').map(|(_, d)| d.trim().to_lowercase());
    if at.as_deref() != Some(domain) {
        return false;
    }
    if signed.issuer.trim_end_matches('/') == GOOGLE {
        return signed
            .hosted_domain
            .as_deref()
            .is_some_and(|hd| hd.eq_ignore_ascii_case(domain));
    }
    true
}

/// The JSON payload of a JWT, whose signature must already be checked.
fn payload(jwt: &str) -> Option<serde_json::Value> {
    let part = jwt.split('.').nth(1)?;
    serde_json::from_slice(&base64url(part)?).ok()
}

/// Decodes unpadded base64url (RFC 4648 §5), as JWTs use.
fn base64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

#[cfg(test)]
mod company_tests {
    use super::*;

    fn signed(issuer: &str, email: &str, verified: bool, hd: Option<&str>) -> Signed {
        Signed {
            issuer: issuer.into(),
            subject: "s".into(),
            email: Some(email.into()),
            email_verified: verified,
            hosted_domain: hd.map(Into::into),
            name: None,
            back_to: "/".into(),
        }
    }

    #[test]
    fn the_company_sign_ins_are_named_by_their_service() {
        assert_eq!(issuer_for("google").unwrap(), "https://accounts.google.com");
        assert_eq!(
            issuer_for("microsoft:example.com").unwrap(),
            "https://login.microsoftonline.com/example.com/v2.0"
        );
        assert_eq!(
            issuer_for("https://example.okta.com").unwrap(),
            "https://example.okta.com"
        );
        for bad in [
            "microsoft:",
            "microsoft:common",
            "microsoft:Organizations",
            "microsoft:a/b",
        ] {
            assert!(issuer_for(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_google_account_joins_only_when_the_company_manages_it() {
        let g = GOOGLE;
        assert!(may_join(
            &signed(g, "kim@example.com", true, Some("example.com")),
            "example.com"
        ));
        // A personal Google account with a company address is not enough.
        assert!(!may_join(
            &signed(g, "kim@example.com", true, None),
            "example.com"
        ));
        assert!(!may_join(
            &signed(g, "kim@example.com", true, Some("other.com")),
            "example.com"
        ));
        // Other services: a checked email at the domain.
        let ms = "https://login.microsoftonline.com/example.com/v2.0";
        assert!(may_join(
            &signed(ms, "Kim@Example.com", true, None),
            "example.com"
        ));
        assert!(!may_join(
            &signed(ms, "kim@example.com", false, None),
            "example.com"
        ));
        assert!(!may_join(
            &signed(ms, "kim@sub.example.com", true, None),
            "example.com"
        ));
    }

    #[test]
    fn a_tokens_payload_is_read() {
        // {"hd":"example.com","xms_edov":true}
        let jwt = "e30.eyJoZCI6ImV4YW1wbGUuY29tIiwieG1zX2Vkb3YiOnRydWV9.sig";
        let p = payload(jwt).unwrap();
        assert_eq!(p["hd"], "example.com");
        assert_eq!(p["xms_edov"], true);
        assert!(base64url("a*b").is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_in_leads_back_to_a_page_here_and_nowhere_else() {
        for here in ["/", "/runs/COUNT-1?tab=log", "/requests#r1", "/a%20b"] {
            assert_eq!(safe_path(Some(here)), here);
        }
        let base = reqwest::Url::parse("https://elrio.example.com/sign-in/done").unwrap();
        for p in [
            "//other.example",
            "/\\other.example",
            "/\t/other.example",
            "/\n/other.example",
            "/\r\n/other.example",
            "\t//other.example",
            "/\t\\other.example",
            "/.//other.example",
            "/x/..//other.example",
            "https://other.example",
            "other",
            "",
        ] {
            let kept = safe_path(Some(p));
            // Where a browser goes, which reads an address as `Url` does.
            let to = base.join(&kept).unwrap();
            assert_eq!(to.origin(), base.origin(), "{p:?} was kept as {kept:?}");
            assert!(!kept.starts_with("//"), "{p:?} was kept as {kept:?}");
        }
        assert_eq!(safe_path(None), "/");
    }
}

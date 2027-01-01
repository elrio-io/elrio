//! A stand-in sign-in service for tests (ARCHITECTURE.md §19): an OpenID
//! Connect provider on 127.0.0.1 that signs ID tokens with a key kept for
//! tests only (`sign_in_key.pem`, never used anywhere else). Its
//! `/authorize` page is a form where a test, or a browser test, chooses who
//! signs in and whether the service vouches for their email address, and
//! can add what Google (`hd`) and Microsoft (`xms_edov`) send.

// A stand-in for tests only: anything that goes wrong must stop the test.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use openidconnect::core::{
    CoreGenderClaim, CoreJsonWebKeySet, CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm,
    CoreProviderMetadata, CoreResponseType, CoreRsaPrivateSigningKey, CoreSubjectIdentifierType,
};
use openidconnect::{
    AdditionalClaims, Audience, AuthUrl, EmptyAdditionalProviderMetadata, EndUserEmail,
    EndUserName, IdToken, IdTokenClaims, IssuerUrl, JsonWebKeyId, JsonWebKeySetUrl, Nonce,
    PkceCodeChallenge, PkceCodeVerifier, PrivateSigningKey, ResponseTypes, StandardClaims,
    SubjectIdentifier, TokenUrl,
};
use serde::{Deserialize, Serialize};

/// What Google and Microsoft add to the standard claims: the company that
/// manages a Google account, and Microsoft's "email domain owner verified".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Extra {
    #[serde(skip_serializing_if = "Option::is_none")]
    hd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    xms_edov: Option<bool>,
}

impl AdditionalClaims for Extra {}

/// The client id the stand-in expects, and the secret it gives.
pub const CLIENT_ID: &str = "elrio-test";
pub const CLIENT_SECRET: &str = "not-a-real-secret";

const KEY: &str = include_str!("sign_in_key.pem");

/// The client id of a laptop's own sign-in, which has no secret.
pub const COMMAND_LINE_CLIENT: &str = "elrio-command-line";

/// Whether an access token is one that the stand-in gave a laptop, as a load
/// balancer in front of elrio checks: anything else, such as the one it gives
/// elrio itself, is not.
pub fn lets_a_laptop_in(access_token: &str) -> bool {
    access_token.starts_with("stand-in.laptop.")
}

/// A running stand-in service.
#[derive(Debug, Clone)]
pub struct SignIn {
    /// Its issuer URL, such as `http://127.0.0.1:41234`.
    pub issuer: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Authorize {
    redirect_uri: String,
    state: String,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    code_challenge: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Approve {
    #[serde(flatten)]
    request: Authorize,
    email: String,
    /// Defaults to the email address.
    #[serde(default)]
    subject: Option<String>,
    /// `on` when the service vouches for the email address.
    #[serde(default)]
    verified: Option<String>,
    /// The company that manages the account, as Google's `hd`.
    #[serde(default)]
    hd: Option<String>,
    /// `on` to vouch as Microsoft does: `xms_edov` true, and no
    /// `email_verified` at all.
    #[serde(default)]
    edov: Option<String>,
    /// The person's name.
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Clone)]
struct Grant {
    approve: Approve,
}

struct Shared {
    issuer: String,
    key: CoreRsaPrivateSigningKey,
    codes: Mutex<BTreeMap<String, Grant>>,
    next: Mutex<u64>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("issuer", &self.issuer)
            .finish()
    }
}

type St = State<Arc<Shared>>;

/// Starts the stand-in on a free port of 127.0.0.1, on the current tokio
/// runtime.
pub async fn start() -> SignIn {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the stand-in sign-in service");
    serve(listener)
}

/// Starts the stand-in on its own thread and runtime, for tests that are not
/// async, on `port` (0 for any free one).
pub fn start_on_thread(port: u16) -> SignIn {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
                .await
                .expect("bind the stand-in sign-in service");
            let s = serve(listener);
            tx.send(s).expect("send");
            std::future::pending::<()>().await;
        });
    });
    rx.recv().expect("the stand-in sign-in service started")
}

fn serve(listener: tokio::net::TcpListener) -> SignIn {
    let addr = listener.local_addr().expect("address");
    let issuer = format!("http://{addr}");
    let key = CoreRsaPrivateSigningKey::from_pem(KEY, Some(JsonWebKeyId::new("test".into())))
        .expect("the test key");
    let shared = Arc::new(Shared {
        issuer: issuer.clone(),
        key,
        codes: Mutex::new(BTreeMap::new()),
        next: Mutex::new(0),
    });
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/jwks", get(jwks))
        .route("/authorize", get(authorize))
        .route("/approve", get(approve))
        .route("/token", post(token))
        .with_state(shared);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    SignIn { issuer }
}

async fn discovery(State(s): St) -> Response {
    let url = |p: &str| format!("{}{p}", s.issuer);
    let meta = CoreProviderMetadata::new(
        IssuerUrl::new(s.issuer.clone()).expect("issuer"),
        AuthUrl::new(url("/authorize")).expect("url"),
        JsonWebKeySetUrl::new(url("/jwks")).expect("url"),
        vec![ResponseTypes::new(vec![CoreResponseType::Code])],
        vec![CoreSubjectIdentifierType::Public],
        vec![CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256],
        EmptyAdditionalProviderMetadata {},
    )
    .set_token_endpoint(Some(TokenUrl::new(url("/token")).expect("url")));
    Json(meta).into_response()
}

async fn jwks(State(s): St) -> Response {
    Json(CoreJsonWebKeySet::new(vec![s.key.as_verification_key()])).into_response()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The sign-in page: who signs in.
async fn authorize(Query(q): Query<Vec<(String, String)>>) -> Html<String> {
    let hidden: String = q
        .iter()
        .map(|(k, v)| {
            format!(
                r#"<input type="hidden" name="{}" value="{}">"#,
                escape(k),
                escape(v)
            )
        })
        .collect();
    Html(format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Stand-in sign-in</title></head>
<body><main><h1>Stand-in sign-in</h1>
<form action="/approve" method="get">{hidden}
<label>Email <input name="email" type="email"></label>
<label>Identifier <input name="subject"></label>
<label><input name="verified" type="checkbox" checked> Email checked</label>
<label>Name <input name="name"></label>
<button type="submit">Sign in</button>
</form></main></body></html>"#
    ))
}

async fn approve(State(s): St, Query(a): Query<Approve>) -> Response {
    let code = {
        let mut n = s.next.lock().expect("lock");
        *n += 1;
        format!("code-{n}")
    };
    let to = format!(
        "{}{}code={code}&state={}",
        a.request.redirect_uri,
        if a.request.redirect_uri.contains('?') {
            '&'
        } else {
            '?'
        },
        a.request.state
    );
    s.codes
        .lock()
        .expect("lock")
        .insert(code, Grant { approve: a });
    Redirect::to(&to).into_response()
}

#[derive(Debug, Deserialize)]
struct TokenForm {
    #[serde(default)]
    code: String,
    #[serde(default)]
    redirect_uri: String,
    /// For a new access token: what `/token` gave with the first.
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    code_verifier: Option<String>,
}

fn refuse(error: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": error })),
    )
        .into_response()
}

async fn token(State(s): St, headers: HeaderMap, Form(f): Form<TokenForm>) -> Response {
    let laptop = || {
        let mut n = s.next.lock().expect("lock");
        *n += 1;
        format!("stand-in.laptop.{n}")
    };
    if let Some(t) = &f.refresh_token {
        return if t == "stand-in-refresh" {
            Json(serde_json::json!({
                "access_token": laptop(),
                "token_type": "bearer",
                "expires_in": 300,
            }))
            .into_response()
        } else {
            refuse("invalid_grant")
        };
    }
    let Some(grant) = s.codes.lock().expect("lock").remove(&f.code) else {
        return refuse("invalid_grant");
    };
    let a = grant.approve;
    if a.request.redirect_uri != f.redirect_uri {
        return refuse("invalid_grant");
    }
    // The client proves it is the one that asked (PKCE, S256).
    match (&a.request.code_challenge, &f.code_verifier) {
        (Some(c), Some(v)) => {
            let made =
                PkceCodeChallenge::from_code_verifier_sha256(&PkceCodeVerifier::new(v.clone()));
            if made.as_str() != c {
                return refuse("invalid_grant");
            }
        }
        _ => return refuse("invalid_request"),
    }
    // The client authenticates with its id and secret.
    if !headers.contains_key(header::AUTHORIZATION) && a.request.client_id.is_none() {
        return refuse("invalid_client");
    }
    if a.request.client_id.as_deref() == Some(COMMAND_LINE_CLIENT) {
        return Json(serde_json::json!({
            "access_token": laptop(),
            "refresh_token": "stand-in-refresh",
            "token_type": "bearer",
            "expires_in": 300,
        }))
        .into_response();
    }
    let now = chrono::Utc::now();
    let microsoft = a.edov.as_deref() == Some("on");
    let mut standard = StandardClaims::new(SubjectIdentifier::new(
        a.subject
            .clone()
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| a.email.clone()),
    ))
    .set_email(Some(EndUserEmail::new(a.email.clone())))
    .set_email_verified((!microsoft).then_some(a.verified.as_deref() == Some("on")));
    if let Some(n) = a.name.clone().filter(|n| !n.is_empty()) {
        standard = standard.set_name(Some(EndUserName::new(n).into()));
    }
    let extra = Extra {
        hd: a.hd.clone().filter(|h| !h.is_empty()),
        xms_edov: microsoft.then_some(true),
    };
    let claims = IdTokenClaims::<Extra, CoreGenderClaim>::new(
        IssuerUrl::new(s.issuer.clone()).expect("issuer"),
        vec![Audience::new(CLIENT_ID.into())],
        now + chrono::Duration::minutes(5),
        now,
        standard,
        extra,
    )
    .set_nonce(a.request.nonce.clone().map(Nonce::new));
    let id_token = IdToken::<
        Extra,
        CoreGenderClaim,
        CoreJweContentEncryptionAlgorithm,
        CoreJwsSigningAlgorithm,
    >::new(
        claims,
        &s.key,
        CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
        None,
        None,
    )
    .expect("sign the ID token");
    Json(serde_json::json!({
        "access_token": "stand-in",
        "token_type": "bearer",
        "expires_in": 300,
        "id_token": id_token,
    }))
    .into_response()
}

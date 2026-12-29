//! Amazon Cognito invites (ARCHITECTURE.md §19): adding a person on a server
//! whose sign-in service is a Cognito user pool makes their Cognito account,
//! which emails them a first password; removing them switches it off. Calls
//! are signed with the machine's AWS credentials by `object_store`'s signer,
//! as S3 calls are.

use anyhow::{Context, Result, anyhow, bail};
use object_store::aws::{AmazonS3Builder, AwsAuthorizer, AwsCredentialProvider};
use object_store::client::{
    ClientOptions, HttpClient, HttpConnector, HttpRequest, ReqwestConnector,
};
use serde_json::{Value, json};

/// A Cognito user pool that elrio invites people to.
pub struct Cognito {
    pool: String,
    region: String,
    endpoint: String,
    http: HttpClient,
    credentials: AwsCredentialProvider,
}

impl std::fmt::Debug for Cognito {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cognito").field("pool", &self.pool).finish()
    }
}

impl Cognito {
    /// `pool` is the user pool's id, such as `eu-west-1_AbCdEf123`, whose
    /// prefix is its region.
    pub fn new(pool: &str) -> Result<Self> {
        let region = pool
            .split_once('_')
            .map(|(r, _)| r)
            .filter(|r| !r.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "--cognito-user-pool {pool} is not a user pool id, such as eu-west-1_AbCdEf123"
                )
            })?
            .to_owned();
        let endpoint = std::env::var("AWS_ENDPOINT_URL_COGNITO_IDENTITY_PROVIDER")
            .unwrap_or_else(|_| format!("https://cognito-idp.{region}.amazonaws.com"));
        // The machine's credentials, found as for S3: the environment, then
        // the instance's role. The bucket is never used.
        let credentials = AmazonS3Builder::from_env()
            .with_bucket_name("unused")
            .with_region(&region)
            .build()
            .context("finding AWS credentials for Cognito")?
            .credentials()
            .clone();
        let http = ReqwestConnector::default()
            .connect(&ClientOptions::new().with_allow_http(endpoint.starts_with("http://")))
            .context("an HTTP client for Cognito")?;
        Ok(Self {
            pool: pool.to_owned(),
            region,
            endpoint,
            http,
            credentials,
        })
    }

    async fn call(&self, action: &str, body: Value) -> Result<Value> {
        let mut request: HttpRequest = http::Request::builder()
            .method(http::Method::POST)
            .uri(format!("{}/", self.endpoint.trim_end_matches('/')))
            .header("content-type", "application/x-amz-json-1.1")
            .header(
                "x-amz-target",
                format!("AWSCognitoIdentityProviderService.{action}"),
            )
            .body(serde_json::to_vec(&body)?.into())?;
        let credential = self
            .credentials
            .get_credential()
            .await
            .map_err(|e| anyhow!("no AWS credentials for Cognito: {e}"))?;
        AwsAuthorizer::new(&credential, "cognito-idp", &self.region)
            .try_authorize(&mut request, None)
            .map_err(|e| anyhow!("signing the Cognito call: {e}"))?;
        let response = self
            .http
            .execute(request)
            .await
            .map_err(|e| anyhow!("Cognito could not be reached: {e}"))?;
        let (parts, body) = response.into_parts();
        let bytes = body
            .bytes()
            .await
            .map_err(|e| anyhow!("reading Cognito's answer: {e}"))?;
        let answer: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if !parts.status.is_success() {
            let kind = answer["__type"].as_str().unwrap_or("error");
            let kind = kind.rsplit('#').next().unwrap_or(kind);
            let message = answer["message"].as_str().unwrap_or_default();
            bail!("Cognito refused ({kind}): {message}");
        }
        Ok(answer)
    }

    /// Makes the person's Cognito account, which emails them an invite with
    /// a first password. One that exists already is fine.
    pub async fn invite(&self, email: &str) -> Result<()> {
        let body = json!({
            "UserPoolId": self.pool,
            "Username": email,
            "UserAttributes": [
                { "Name": "email", "Value": email },
                { "Name": "email_verified", "Value": "true" },
            ],
            "DesiredDeliveryMediums": ["EMAIL"],
        });
        match self.call("AdminCreateUser", body).await {
            Err(e) if e.to_string().contains("UsernameExistsException") => Ok(()),
            other => other.map(|_| ()),
        }
    }

    /// Emails the person's invite again, with a new first password. One who
    /// has chosen their own password has no invite to send; one with no
    /// Cognito account yet gets one.
    pub async fn resend(&self, email: &str) -> std::result::Result<(), Resend> {
        let body = json!({
            "UserPoolId": self.pool,
            "Username": email,
            "MessageAction": "RESEND",
            "DesiredDeliveryMediums": ["EMAIL"],
        });
        match self.call("AdminCreateUser", body).await {
            Ok(_) => Ok(()),
            Err(e) if e.to_string().contains("UnsupportedUserStateException") => {
                Err(Resend::Chosen)
            }
            Err(e) if e.to_string().contains("UserNotFoundException") => {
                self.invite(email).await.map_err(Resend::Failed)
            }
            Err(e) => Err(Resend::Failed(e)),
        }
    }

    /// Switches off the person's Cognito account.
    pub async fn disable(&self, email: &str) -> Result<()> {
        let body = json!({ "UserPoolId": self.pool, "Username": email });
        match self.call("AdminDisableUser", body).await {
            Err(e) if e.to_string().contains("UserNotFoundException") => Ok(()),
            other => other.map(|_| ()),
        }
    }
}

/// Why an invite was not sent again.
#[derive(Debug)]
pub enum Resend {
    /// They have chosen their own password.
    Chosen,
    Failed(anyhow::Error),
}

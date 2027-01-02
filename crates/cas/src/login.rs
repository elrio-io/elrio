//! Who elrio is to S3, and where a bucket is (ARCHITECTURE.md §14.4): the
//! login that the AWS command line has on a person's own computer, which
//! `object_store` does not read, and the region of a bucket.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use aws_config::default_provider::credentials::DefaultCredentialsChain;
use aws_credential_types::provider::ProvideCredentials;
use object_store::ClientOptions;
use object_store::CredentialProvider;
use object_store::aws::{AmazonS3Builder, AwsCredential};
use object_store::client::{HttpConnector, HttpRequest, ReqwestConnector};

/// Where S3 answers that a bucket is.
const REGION_HEADER: &str = "x-amz-bucket-region";

/// A login is asked for again this long before it ends.
const ENDS_SOON: Duration = Duration::from_secs(5 * 60);

fn set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

/// Whether S3 should be asked with the AWS command line's own login: its
/// files are here, and no `AWS_*` variable already says who elrio is.
fn has_command_line_login() -> bool {
    let given = [
        "AWS_ACCESS_KEY_ID",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    ];
    if given.into_iter().any(set) {
        return false;
    }
    let file = |variable: &str, name: &str| {
        std::env::var_os(variable)
            .map(PathBuf::from)
            .or_else(|| Some(std::env::home_dir()?.join(".aws").join(name)))
            .is_some_and(|f| f.is_file())
    };
    file("AWS_SHARED_CREDENTIALS_FILE", "credentials") || file("AWS_CONFIG_FILE", "config")
}

/// `builder` with the AWS command line's login, if that is the one to use.
pub(crate) fn with_login(builder: AmazonS3Builder) -> AmazonS3Builder {
    match has_command_line_login() {
        true => builder.with_credentials(Arc::new(CommandLineLogin::default())),
        false => builder,
    }
}

/// The login in `~/.aws`, single sign-on included, kept until it ends.
#[derive(Debug, Default)]
struct CommandLineLogin {
    kept: tokio::sync::Mutex<Option<(Arc<AwsCredential>, Option<SystemTime>)>>,
}

#[async_trait]
impl CredentialProvider for CommandLineLogin {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<AwsCredential>> {
        let mut kept = self.kept.lock().await;
        if let Some((login, ends)) = &*kept
            && ends.is_none_or(|e| e > SystemTime::now() + ENDS_SOON)
        {
            return Ok(login.clone());
        }
        let chain = DefaultCredentialsChain::builder().build().await;
        let found = chain.provide_credentials().await.map_err(|e| {
            object_store::Error::Unauthenticated {
                path: "~/.aws".into(),
                source: Box::new(e),
            }
        })?;
        let login = Arc::new(AwsCredential {
            key_id: found.access_key_id().to_owned(),
            secret_key: found.secret_access_key().to_owned(),
            token: found.session_token().map(str::to_owned),
        });
        *kept = Some((login.clone(), found.expiry()));
        Ok(login)
    }
}

/// The regions of buckets, as S3 named them or as they turned out. `None`
/// while S3 has not answered. A bucket never moves.
static REGIONS: Mutex<BTreeMap<String, Option<String>>> = Mutex::new(BTreeMap::new());

fn known() -> MutexGuard<'static, BTreeMap<String, Option<String>>> {
    REGIONS.lock().unwrap_or_else(|p| p.into_inner())
}

fn variable(names: &[&str]) -> Option<String> {
    let given = |v: &&str| std::env::var(v).ok().filter(|v| !v.is_empty());
    names.iter().find_map(given)
}

fn own_region() -> Option<String> {
    variable(&["AWS_REGION", "AWS_DEFAULT_REGION"])
}

/// A file of `bucket` was read. If S3 never said where the bucket is, it is
/// where elrio looked, in its own region, and need not be asked about again.
pub(crate) fn it_answered(bucket: &str) {
    if let Some(unsaid @ None) = known().get_mut(bucket) {
        // What `object_store` uses without the variable.
        *unsaid = Some(own_region().unwrap_or_else(|| "us-east-1".into()));
    }
}

/// Where to ask about a bucket. First elrio's own region, which names the
/// others' buckets too, because a private network may reach no other S3.
fn hosts(endpoint: Option<String>, region: Option<String>) -> Vec<String> {
    if let Some(endpoint) = endpoint {
        return vec![endpoint.trim_end_matches('/').to_owned()];
    }
    let own = region.map(|r| format!("https://s3.{r}.amazonaws.com"));
    own.into_iter()
        .chain(["https://s3.amazonaws.com".into()])
        .collect()
}

/// How long to wait before asking again where a bucket is.
const AGAIN_AFTER: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_secs(1),
    Duration::from_secs(3),
];

/// What S3 says of where a bucket is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Region {
    Is(String),
    /// It answered without naming one, as some stand-ins for S3 do.
    NotSaid,
    /// It did not answer, or not now: ask again next time.
    NoAnswer,
}

/// The region `bucket` is in, asked of S3, which says so to anyone, even
/// when it refuses them the bucket.
pub(crate) async fn region_of(bucket: &str, options: &ClientOptions) -> Region {
    let endpoint = variable(&["AWS_ENDPOINT_URL_S3", "AWS_ENDPOINT_URL", "AWS_ENDPOINT"]);
    region_from(&hosts(endpoint, own_region()), bucket, options).await
}

async fn region_from(hosts: &[String], bucket: &str, options: &ClientOptions) -> Region {
    let mut waits = AGAIN_AFTER.into_iter();
    loop {
        if let Some(Some(region)) = known().get(bucket) {
            return Region::Is(region.clone());
        }
        let mut said = Region::NoAnswer;
        for host in hosts {
            match ask_region(host, bucket, options).await {
                Region::Is(region) => {
                    known().insert(bucket.to_owned(), Some(region.clone()));
                    return Region::Is(region);
                }
                Region::NotSaid => said = Region::NotSaid,
                Region::NoAnswer => {}
            }
        }
        if said == Region::NotSaid {
            return said;
        }
        let Some(wait) = waits.next() else {
            known().entry(bucket.to_owned()).or_insert(None);
            return said;
        };
        tokio::time::sleep(wait).await;
    }
}

async fn ask_region(host: &str, bucket: &str, options: &ClientOptions) -> Region {
    let request = http::Request::head(format!("{host}/{bucket}")).body(Vec::new().into());
    let (Ok(request), Ok(client)) = (request, ReqwestConnector::default().connect(options)) else {
        return Region::NotSaid;
    };
    let request: HttpRequest = request;
    let Ok(answer) = client.execute(request).await else {
        return Region::NoAnswer;
    };
    let named = answer.headers().get(REGION_HEADER);
    if let Some(region) = named.and_then(|r| r.to_str().ok()) {
        return Region::Is(region.to_owned());
    }
    match answer.status() {
        s if s.is_server_error() || s == http::StatusCode::TOO_MANY_REQUESTS => Region::NoAnswer,
        _ => Region::NotSaid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use testkit::s3_stand_in::{Bucket, S3StandIn};

    #[test]
    fn elrios_own_region_is_asked_first_where_a_bucket_is() {
        let all = "https://s3.amazonaws.com";
        let own = "https://s3.eu-west-1.amazonaws.com";
        assert_eq!(hosts(None, Some("eu-west-1".into())), [own, all]);
        assert_eq!(hosts(None, None), [all]);
        let stand_in = Some("http://localhost:4566/".into());
        assert_eq!(hosts(stand_in, Some("x".into())), ["http://localhost:4566"]);
    }

    /// Nothing listens at the other address, as on a private network.
    #[tokio::test]
    async fn one_s3_that_answers_is_enough_to_find_a_bucket() {
        let bucket = Bucket {
            region: "eu-west-1",
            key: "ELRIO",
            files: [].into(),
        };
        let s3 = S3StandIn::start([("hosts-1", bucket.clone()), ("hosts-2", bucket)].into());
        let (here, gone) = (s3.address.clone(), "http://127.0.0.1:9".to_owned());
        let options = crate::s3::client_options().with_allow_http(true);
        let begun = std::time::Instant::now();
        for (bucket, hosts) in [
            ("hosts-1", [here.clone(), gone.clone()]),
            ("hosts-2", [gone, here]),
        ] {
            let found = region_from(&hosts, bucket, &options).await;
            assert_eq!(found, Region::Is("eu-west-1".into()), "{hosts:?}");
        }
        assert!(begun.elapsed() < Duration::from_secs(2), "it waited");
    }
}

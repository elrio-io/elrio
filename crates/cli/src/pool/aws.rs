//! Worker machines on AWS: plain EC2 machines, launched with one "instant
//! fleet" request for spot capacity, which chooses among the instance types
//! and subnets by price and capacity and then leaves the machines alone. They
//! end themselves: their launch template turns a shutdown into termination.
//!
//! EC2's API is a form to post and XML to read. Three calls do not justify
//! its very large SDK (ARCHITECTURE.md §13); they are signed as
//! Cognito's are (`cognito.rs`).

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use object_store::aws::{AmazonS3Builder, AwsAuthorizer, AwsCredentialProvider};
use object_store::client::{
    ClientOptions, HttpClient, HttpConnector, HttpRequest, ReqwestConnector,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::{Launched, Machine, Machines, Size};

const API: &str = "2016-11-15";
/// Tries of a call that AWS did not answer, or asked to be made later.
const TRIES: u32 = 4;

/// AWS's codes for an account that may not have this many processors at once.
const NOT_ALLOWED: [&str; 3] = [
    "MaxSpotInstanceCountExceeded",
    "VcpuLimitExceeded",
    "InstanceLimitExceeded",
];
/// And for a moment when it has no such machine to give.
const NONE_SPARE: [&str; 3] = [
    "InsufficientInstanceCapacity",
    "UnfulfillableCapacity",
    "InsufficientHostCapacity",
];

#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    /// The pool's name, which its machines are tagged with.
    pool: String,
    region: String,
    launch_template_id: String,
    subnets: Vec<String>,
}

pub struct Ec2 {
    at: Settings,
    /// The most processors that all machines can have together.
    most_cpus: u64,
    endpoint: String,
    http: HttpClient,
    credentials: AwsCredentialProvider,
}

type Form = Vec<(String, String)>;

/// A list in EC2's XML: `<…Set><item>…</item></…Set>`.
#[derive(Debug, Deserialize)]
struct Items<T> {
    #[serde(rename = "item", default = "Vec::new")]
    item: Vec<T>,
}

impl<T> Default for Items<T> {
    fn default() -> Self {
        Self { item: Vec::new() }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Described {
    #[serde(default)]
    reservation_set: Items<Reservation>,
    next_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reservation {
    #[serde(default)]
    instances_set: Items<Instance>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Instance {
    instance_id: String,
    launch_time: String,
    #[serde(default)]
    tag_set: Items<Tag>,
}

#[derive(Debug, Deserialize)]
struct Tag {
    key: String,
    #[serde(default)]
    value: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fleet {
    #[serde(default)]
    fleet_instance_set: Items<FleetInstances>,
    #[serde(default)]
    error_set: Items<FleetError>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FleetInstances {
    #[serde(default)]
    instance_ids: Items<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FleetError {
    #[serde(default)]
    error_code: String,
    #[serde(default)]
    error_message: String,
    #[serde(default)]
    launch_template_and_overrides: Asked,
}

#[derive(Debug, Default, Deserialize)]
struct Asked {
    #[serde(default)]
    overrides: Overrides,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Overrides {
    instance_type: String,
    subnet_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Refusal {
    errors: Refusals,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Refusals {
    error: Refused,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Refused {
    code: String,
    #[serde(default)]
    message: String,
}

fn form(pairs: &[(String, String)]) -> String {
    use std::fmt::Write as _;
    let encoded = |s: &str| {
        s.bytes().fold(String::new(), |mut out, b| {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    out.push(char::from(b));
                }
                // Writing to a String cannot fail.
                _ => drop(write!(out, "%{b:02X}")),
            }
            out
        })
    };
    let pairs = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encoded(k), encoded(v)));
    pairs.collect::<Vec<_>>().join("&")
}

fn pair(name: impl Into<String>, value: impl Into<String>) -> (String, String) {
    (name.into(), value.into())
}

/// What a worker machine's start-up script reads of its size
/// (deploy/aws/lib/elrio-stack.ts), from its tags: what steps get of its
/// memory, in MB, and what those of the next smaller size have, as
/// `<CPUs>:<MB>`.
const MEMORY: &str = "elrio-steps-memory-mb";
const SMALLER: &str = "elrio-smaller-size";

/// What a launch asks for.
#[derive(Clone, Copy)]
struct Order<'a> {
    count: u64,
    version: Option<&'a str>,
    size: &'a Size,
    smaller: Option<&'a Size>,
}

/// The request for spot machines. AWS launches once for one `token`, however
/// often it is asked.
fn fleet_request(at: &Settings, order: Order<'_>, token: &str) -> Form {
    let Order {
        count,
        version,
        size,
        smaller,
    } = order;
    let mut f = vec![
        pair("ClientToken", token),
        pair("Type", "instant"),
        pair(
            "TargetCapacitySpecification.TotalTargetCapacity",
            count.to_string(),
        ),
        pair(
            "TargetCapacitySpecification.DefaultTargetCapacityType",
            "spot",
        ),
        pair("SpotOptions.AllocationStrategy", "price-capacity-optimized"),
    ];
    let template = "LaunchTemplateConfigs.1.LaunchTemplateSpecification";
    f.push(pair(
        format!("{template}.LaunchTemplateId"),
        &at.launch_template_id,
    ));
    f.push(pair(format!("{template}.Version"), "$Latest"));
    let choices = size
        .machine_types
        .iter()
        .flat_map(|t| at.subnets.iter().map(move |s| (t, s)));
    for (i, (instance_type, subnet)) in choices.enumerate() {
        let n = format!("LaunchTemplateConfigs.1.Overrides.{}", i + 1);
        f.push(pair(format!("{n}.InstanceType"), instance_type));
        f.push(pair(format!("{n}.SubnetId"), subnet));
    }
    f.push(pair("TagSpecification.1.ResourceType", "instance"));
    let name = format!("{}-worker", at.pool);
    let memory = size.steps_memory_mb.to_string();
    let smaller = smaller.map(|s| format!("{}:{}", s.cpus, s.steps_memory_mb));
    let tags = [
        ("project", "elrio"),
        ("role", "worker"),
        ("elrio-pool", &at.pool),
        ("Name", &name),
        (MEMORY, &memory),
    ];
    // The machine loads the version it is tagged with.
    let tags = tags
        .into_iter()
        .chain(version.map(|v| ("elrio-version", v)))
        .chain(smaller.as_deref().map(|s| (SMALLER, s)));
    for (i, (key, value)) in tags.enumerate() {
        let n = format!("TagSpecification.1.Tag.{}", i + 1);
        f.push(pair(format!("{n}.Key"), key));
        f.push(pair(format!("{n}.Value"), value));
    }
    f
}

fn read<T: DeserializeOwned>(xml: &str) -> Result<T> {
    quick_xml::de::from_str(xml).context("AWS's answer is not what EC2 says it sends")
}

fn machine(i: Instance) -> Result<Machine> {
    use aws_sdk_ssm::primitives::{DateTime, DateTimeFormat};
    let tag = |key: &str| {
        let t = i.tag_set.item.iter().find(|t| t.key == key);
        t.map(|t| t.value.clone())
    };
    let launched = DateTime::from_str(&i.launch_time, DateTimeFormat::DateTime)
        .with_context(|| format!("when {} started: {}", i.instance_id, i.launch_time))?;
    Ok(Machine {
        launched: launched.secs(),
        version: tag("elrio-version"),
        steps_memory_mb: tag(MEMORY).and_then(|mb| mb.parse().ok()),
        finishing: tag("elrio-finishing").as_deref() == Some("true"),
        id: i.instance_id,
    })
}

impl Ec2 {
    pub fn new(at: Settings, most_cpus: u64) -> Result<Self> {
        let endpoint = std::env::var("AWS_ENDPOINT_URL_EC2")
            .unwrap_or_else(|_| format!("https://ec2.{}.amazonaws.com", at.region));
        // The machine's credentials, found as for S3: the environment, then
        // the instance's role. The bucket is never used.
        let credentials = AmazonS3Builder::from_env()
            .with_bucket_name("unused")
            .with_region(&at.region)
            .build()
            .context("finding AWS credentials for EC2")?
            .credentials()
            .clone();
        let http = ReqwestConnector::default()
            .connect(&ClientOptions::new().with_allow_http(endpoint.starts_with("http://")))
            .context("an HTTP client for EC2")?;
        Ok(Self {
            at,
            most_cpus,
            endpoint,
            http,
            credentials,
        })
    }

    async fn call<T: DeserializeOwned>(&self, action: &str, mut params: Form) -> Result<T> {
        params.push(pair("Action", action));
        params.push(pair("Version", API));
        let body = form(&params);
        let mut tried = 1;
        loop {
            let (why, again) = match self.once(&body).await {
                Ok((status, xml)) if (200..300).contains(&status) => return read(&xml),
                Ok((status, xml)) => {
                    let (code, said) = match read::<Refusal>(&xml) {
                        Ok(r) => (r.errors.error.code, r.errors.error.message),
                        Err(_) => (format!("HTTP {status}"), String::new()),
                    };
                    let later = status >= 500 || code == "RequestLimitExceeded";
                    (anyhow!("AWS refused {action} ({code}): {said}"), later)
                }
                Err(e) => (e.context(format!("AWS did not answer {action}")), true),
            };
            if !again || tried >= TRIES {
                return Err(why);
            }
            tokio::time::sleep(Duration::from_millis(500 << (tried - 1))).await;
            tried += 1;
        }
    }

    async fn once(&self, body: &str) -> Result<(u16, String)> {
        let mut request: HttpRequest = http::Request::builder()
            .method(http::Method::POST)
            .uri(format!("{}/", self.endpoint.trim_end_matches('/')))
            .header(
                "content-type",
                "application/x-www-form-urlencoded; charset=utf-8",
            )
            .body(body.as_bytes().to_vec().into())?;
        let credential = self
            .credentials
            .get_credential()
            .await
            .map_err(|e| anyhow!("no AWS credentials for EC2: {e}"))?;
        AwsAuthorizer::new(&credential, "ec2", &self.at.region)
            .try_authorize(&mut request, None)
            .map_err(|e| anyhow!("signing the call: {e}"))?;
        let response = self
            .http
            .execute(request)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        let (parts, body) = response.into_parts();
        let bytes = body.bytes().await.map_err(|e| anyhow!("{e}"))?;
        Ok((
            parts.status.as_u16(),
            String::from_utf8_lossy(&bytes).into_owned(),
        ))
    }

    /// Why AWS started no machine of this size at all, in words for the run's
    /// page.
    fn problem(&self, fleet: &Fleet, size: &Size) -> Option<String> {
        let ids = |f: &FleetInstances| !f.instance_ids.item.is_empty();
        if fleet.fleet_instance_set.item.iter().any(ids) {
            return None;
        }
        let errors = &fleet.error_set.item;
        // The limit is said first: waiting does not help with it.
        if errors
            .iter()
            .any(|e| NOT_ALLOWED.contains(&e.error_code.as_str()))
        {
            return Some(format!(
                "AWS starts no worker machine with {} GB of memory: this AWS account is not allowed enough \
                 processors for one ({}). \
                 Ask AWS for more in its console, in {}: Service Quotas, Amazon EC2, \
                 \"All Standard (A, C, D, H, I, M, R, T, Z) Spot Instance Requests\", \
                 at least {} for all the workers that this install may have at once. \
                 The run waits meanwhile, and goes on by itself.",
                size.memory_gb, size.cpus, self.at.region, self.most_cpus
            ));
        }
        let none_spare = |e: &FleetError| NONE_SPARE.contains(&e.error_code.as_str());
        if !errors.is_empty() && errors.iter().all(none_spare) {
            return Some(format!(
                "AWS has no spare machine with {} GB of memory for a worker at the moment. \
                 elrio asks again every minute.",
                size.memory_gb
            ));
        }
        let mut why: Vec<String> = Vec::new();
        for e in errors {
            let said = match e.error_message.is_empty() {
                true => e.error_code.clone(),
                false => format!("{}: {}", e.error_code, e.error_message),
            };
            if !why.contains(&said) {
                why.push(said);
            }
        }
        let why = match why.is_empty() {
            true => "it did not say why".to_owned(),
            false => why.join("; "),
        };
        Some(format!(
            "AWS starts no worker machine with {} GB of memory: {why}. elrio asks again every minute.",
            size.memory_gb
        ))
    }
}

impl Machines for Ec2 {
    async fn list(&self) -> Result<Vec<Machine>> {
        let mut all = Vec::new();
        let mut next = None;
        loop {
            let mut f = vec![
                pair("Filter.1.Name", "tag:elrio-pool"),
                pair("Filter.1.Value.1", &self.at.pool),
                pair("Filter.2.Name", "instance-state-name"),
                pair("Filter.2.Value.1", "pending"),
                pair("Filter.2.Value.2", "running"),
            ];
            if let Some(token) = next.take() {
                f.push(pair("NextToken", token));
            }
            let page: Described = self.call("DescribeInstances", f).await?;
            for r in page.reservation_set.item {
                for i in r.instances_set.item {
                    all.push(machine(i)?);
                }
            }
            match page.next_token.filter(|t| !t.is_empty()) {
                Some(token) => next = Some(token),
                None => return Ok(all),
            }
        }
    }

    async fn launch(
        &self,
        count: u64,
        version: Option<&str>,
        size: &Size,
        smaller: Option<&Size>,
    ) -> Result<Launched> {
        let token = ulid::Ulid::generate().to_string();
        let order = Order {
            count,
            version,
            size,
            smaller,
        };
        let asked = fleet_request(&self.at, order, &token);
        let fleet: Fleet = self.call("CreateFleet", asked).await?;
        for e in &fleet.error_set.item {
            let o = &e.launch_template_and_overrides.overrides;
            eprintln!(
                "elrio pool: no {} in {}: {}",
                o.instance_type, o.subnet_id, e.error_code
            );
        }
        let problem = self.problem(&fleet, size);
        let started = fleet.fleet_instance_set.item.into_iter();
        Ok(Launched {
            ids: started.flat_map(|i| i.instance_ids.item).collect(),
            problem,
        })
    }

    async fn end(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            bail!("no machine to end");
        }
        let ids = ids.iter().enumerate();
        let f = ids.map(|(i, id)| pair(format!("InstanceId.{}", i + 1), id));
        let _: serde::de::IgnoredAny = self.call("TerminateInstances", f.collect()).await?;
        Ok(())
    }

    fn how_to_see_why(&self) -> &'static str {
        "Within an hour, AWS's console can show why: in EC2, Instances, choose the machine, then Actions, \
         Monitor and troubleshoot, Get system log."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            pool: "elrio".into(),
            region: "eu-west-1".into(),
            launch_template_id: "lt-123".into(),
            subnets: vec!["subnet-a".into(), "subnet-b".into()],
        }
    }

    fn size(memory_gb: u64, types: &[&str]) -> Size {
        Size {
            memory_gb,
            cpus: 8,
            steps_memory_mb: memory_gb / 32 * 29_000,
            machine_types: types.iter().map(|t| (*t).to_owned()).collect(),
        }
    }

    fn ec2() -> Ec2 {
        Ec2::new(settings(), 32).unwrap()
    }

    /// What AWS's own Python SDK (botocore 1.45.8) sends for the same request.
    #[test]
    fn the_request_is_spot_over_every_type_and_subnet_as_awss_sdk_writes_it() {
        let (small, large) = (
            size(32, &["m6i.2xlarge"]),
            size(64, &["r6i.2xlarge", "r6a.2xlarge"]),
        );
        let order = Order {
            count: 3,
            version: Some("0.1.12"),
            size: &large,
            smaller: Some(&small),
        };
        let mut ours = fleet_request(&settings(), order, "once");
        ours.sort();
        let ours: Vec<String> = ours.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let theirs = include_str!("aws/create-fleet.txt");
        assert_eq!(ours.join("\n"), theirs.trim_end());
        let plain = Order {
            count: 1,
            version: None,
            size: &small,
            smaller: None,
        };
        let plain = fleet_request(&settings(), plain, "once");
        for tag in ["elrio-version", SMALLER] {
            assert!(!plain.iter().any(|(_, v)| v == tag), "{tag}");
        }
    }

    fn refused(errors: &[(&str, &str)]) -> Fleet {
        let items: String = errors
        .iter()
        .map(|(c, m)| {
            format!("<item><errorCode>{c}</errorCode><errorMessage>{m}</errorMessage><lifecycle>spot</lifecycle></item>")
        })
        .collect();
        read(&format!(
        "<CreateFleetResponse><fleetId>f-1</fleetId><errorSet>{items}</errorSet><fleetInstanceSet/></CreateFleetResponse>"
    ))
    .unwrap()
    }

    #[test]
    fn an_account_not_allowed_a_worker_says_so_and_what_to_do() {
        let said =
            |errors: &[(&str, &str)]| ec2().problem(&refused(errors), &size(64, &[])).unwrap();
        let limit = said(&[("MaxSpotInstanceCountExceeded", "AWS's own words")]);
        for part in [
            "this AWS account is not allowed enough processors",
            "with 64 GB",
            "for one (8)",
            "at least 32",
            "Service Quotas",
            "eu-west-1",
        ] {
            assert!(limit.contains(part), "{part}: {limit}");
        }
        let none = ("InsufficientInstanceCapacity", "none");
        assert!(said(&[none]).contains("no spare machine"));
        assert!(said(&[none, ("VcpuLimitExceeded", "limit")]).contains("not allowed"));
        let other = ("PendingVerification", "Your account is being verified");
        let other = said(&[other, other]);
        assert_eq!(
            other.matches("PendingVerification: Your account").count(),
            1
        );
        assert!(said(&[]).contains("did not say why"));
    }

    #[test]
    fn a_form_escapes_what_it_carries() {
        assert_eq!(
            form(&[pair("A.1", "x y&z=é$")]),
            "A.1=x%20y%26z%3D%C3%A9%24"
        );
    }
}

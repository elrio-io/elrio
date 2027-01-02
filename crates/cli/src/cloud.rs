//! `elrio cloud up`, `upgrade`, `allow` and `down`: elrio's own install on AWS
//! (ARCHITECTURE.md §14.7).
//!
//! Two locks, and both must open. In AWS, every call goes through the
//! `elrio-install` role, which someone with admin rights made once from
//! `deploy/aws/install-role.json`: it can set up and change an install, and
//! never delete its data. In elrio, `upgrade` and `down` need an admin of
//! the install, by their `elrio login`. `allow` opens with the first lock
//! alone: it is for someone whose address the server no longer answers.
//!
//! The setup is a release's CloudFormation template, with the install's
//! settings as its parameters. A change to it is previewed as a change set
//! first, and refused if it would replace or remove anything that holds the
//! data. The program is copied into the bucket's `releases/<version>/`,
//! after checking its checksum; machines load it from there.

use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use aws_sdk_cloudformation::types::{Capability, Parameter, Tag};
use sha2::{Digest as _, Sha256};

/// Where releases come from, unless `ELRIO_RELEASES_API` names another.
const RELEASES_API: &str = "https://api.github.com/repos/elrio-io/elrio";
/// The release's files: the Linux program, the worker pool's old name and the
/// setup's template.
const PROGRAM: &str = "elrio-x86_64-linux-musl";
const POOL: &str = "elrio-pool";
const TEMPLATE: &str = "elrio.template.json";
const SUMS: &str = "SHA256SUMS";

/// The start of the logical ID of every resource that holds the install's
/// data, or the network the database sits in. A change that would replace
/// or remove one is refused. deploy/aws/lib/elrio-stack.ts keeps the same
/// list, and its tests check the two agree.
const KEPT: &[&str] = &["Store", "Db", "ElrioDbSecret", "Users", "FirstAdmin", "Vpc"];

/// Settings `up` needs for a new install, and has no default for.
const REQUIRED: &[(&str, &str)] = &[
    ("AlertEmail", "--alert-email"),
    ("AdminEmail", "--admin-email"),
    ("AdminName", "--admin-name"),
];

/// Which install, and how to reach it in AWS.
#[derive(Debug, Clone, clap::Args)]
pub struct Where {
    /// The install's name in AWS (its CloudFormation stack), starting with
    /// elrio.
    #[arg(long, default_value = "Elrio")]
    pub stack: String,
    /// Its AWS region, if not your AWS profile's.
    #[arg(long)]
    pub region: Option<String>,
    /// The role in your AWS account that elrio works through, made once
    /// from deploy/aws/install-role.json.
    #[arg(long, default_value = "elrio-install")]
    pub role: String,
}

/// The install's settings. `up` asks for them; `upgrade` keeps each one it
/// is not given.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct Settings {
    /// Who gets budget alerts.
    #[arg(long)]
    pub alert_email: Option<String>,
    /// The first admin's email address: they get an invite from AWS.
    #[arg(long)]
    pub admin_email: Option<String>,
    /// The first admin's name.
    #[arg(long)]
    pub admin_name: Option<String>,
    /// Whether people sign in: true or false.
    #[arg(long)]
    pub logins: Option<bool>,
    /// A public address, such as elrio.example.com, in a Route 53 hosted
    /// zone of the account; '' removes it.
    #[arg(long)]
    pub address: Option<String>,
    /// The internet addresses that may reach it, such as
    /// 203.0.113.7,198.51.100.0/24, or anywhere: then AWS asks everyone to
    /// sign in, with an authenticator app, before they reach elrio.
    #[arg(long)]
    pub allow_from: Option<String>,
    /// The most worker machines at once.
    #[arg(long)]
    pub max_workers: Option<u32>,
    /// The largest worker machine that may start, by its memory in GB: 32, 64,
    /// 128 or 256. A larger one starts only for a step that needs it, and
    /// costs more.
    #[arg(long, value_parser = ["32", "64", "128", "256"])]
    pub largest_worker_gb: Option<String>,
    /// The monthly budget in US dollars: alerts at 50, 80 and 100%.
    #[arg(long)]
    pub budget_usd: Option<u32>,
    /// Public buckets machines may read inputs from, such as ngi-igenomes.
    #[arg(long)]
    pub public_data: Option<String>,
    /// Your own buckets that machines may read, such as lab-data,raw-data;
    /// '' for none. An AWS admin opens them to elrio first, and an elrio
    /// admin then connects them to projects.
    #[arg(long)]
    pub data_buckets: Option<String>,
}

impl Settings {
    /// The parameters these settings set, by name.
    fn given(&self) -> BTreeMap<&'static str, String> {
        let mut out = BTreeMap::new();
        let mut put = |k, v: &Option<String>| {
            if let Some(v) = v {
                out.insert(k, v.trim().to_owned());
            }
        };
        put("AlertEmail", &self.alert_email);
        put("AdminEmail", &self.admin_email);
        put("AdminName", &self.admin_name);
        put("PublicAddress", &self.address.as_deref().map(bare_address));
        put("AllowFrom", &self.allow_from.as_deref().map(cidrs));
        put("PublicDataBuckets", &self.public_data);
        put(
            "DataBuckets",
            &self.data_buckets.as_deref().map(bucket_names),
        );
        put("RequireLogins", &self.logins.map(|b| b.to_string()));
        put("MaxWorkers", &self.max_workers.map(|n| n.to_string()));
        put(LARGEST, &self.largest_worker_gb);
        put("BudgetUsd", &self.budget_usd.map(|n| n.to_string()));
        out
    }
}

/// `elrio.example.com` from `https://elrio.example.com/`.
fn bare_address(a: &str) -> String {
    a.trim()
        .trim_start_matches("https://")
        .trim_end_matches('/')
        .to_owned()
}

/// `lab-data,raw-data` from `s3://lab-data/, raw-data`.
fn bucket_names(list: &str) -> String {
    list.split(',')
        .map(|b| b.trim().trim_start_matches("s3://").trim_end_matches('/'))
        .filter(|b| !b.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

/// Refuses own buckets that the setup can't take. `store` is the install's
/// bucket, once it has one.
fn check_data_buckets(given: Option<&str>, template: &[String], store: Option<&str>) -> Result<()> {
    let names = bucket_names(given.unwrap_or_default());
    if names.is_empty() {
        return Ok(());
    }
    if !template.iter().any(|p| p == "DataBuckets") {
        bail!(
            "that release can't read your own buckets: choose a newer one, or leave out --data-buckets"
        );
    }
    for name in names.split(',') {
        if cas::s3_folder(&format!("s3://{name}/")) != Some(format!("s3://{name}/"))
            || name.contains(['/', '*', '?'])
        {
            bail!(
                "{name} is not a bucket's name: give names such as lab-data, and choose folders when you connect a bucket to a project"
            );
        }
        if store == Some(name) {
            bail!("{name} is where elrio keeps its own files: give only buckets with your data");
        }
    }
    Ok(())
}

/// What a change to the install's own buckets means. None if they stay.
fn data_buckets_words(was: Option<&str>, params: &BTreeMap<String, Value>) -> Option<String> {
    let Some(Value::Set(now)) = params.get("DataBuckets") else {
        return None;
    };
    let was = was.unwrap_or_default();
    if now == was {
        return None;
    }
    if now.is_empty() {
        return Some(format!(
            "  Its machines can no longer read {}. Runs that still need files from there fail.\n",
            was.replace(',', ", ")
        ));
    }
    Some(format!(
        "  Its machines may read, and never change, these buckets of yours: {}.\n\
         \x20 An AWS admin has to open them to elrio too, and nobody can use one until an elrio\n\
         \x20 admin connects it to a project: https://elrio.io/your-buckets.html\n",
        now.replace(',', ", ")
    ))
}

/// What the list holds for an install open to anywhere: the setup's template
/// then has AWS check sign-ins (deploy/aws/lib/elrio-stack.ts, `ANYWHERE`).
const ANYWHERE: &str = "0.0.0.0/0";

/// Each address as a CIDR block: `203.0.113.7` is `203.0.113.7/32`.
fn cidrs(list: &str) -> String {
    if list.trim().eq_ignore_ascii_case("anywhere") {
        return ANYWHERE.to_owned();
    }
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.contains('/') {
                s.to_owned()
            } else {
                format!("{s}/32")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Refuses a list that lets in everyone, or nearly, without saying
/// "anywhere": AWS would not check sign-ins then.
fn no_wide_ranges(list: &str) -> Result<()> {
    if list == ANYWHERE {
        return Ok(());
    }
    for entry in list.split(',').map(str::trim) {
        let bits = entry
            .split_once('/')
            .and_then(|(_, b)| b.parse::<u32>().ok());
        if entry.to_ascii_lowercase().starts_with("anywhere") || bits.is_some_and(|b| b < 8) {
            bail!(
                "{entry} in the list lets in far more than the people who use the install. Give the addresses they use, or open it to everyone who signs in: --allow-from anywhere, with nothing else in the list"
            );
        }
    }
    Ok(())
}

/// Whether a template has AWS check sign-ins once its list is `ANYWHERE`.
fn checks_sign_ins(template: &[u8]) -> Result<bool> {
    let t: serde_json::Value =
        serde_json::from_slice(template).context("the setup's template is not JSON")?;
    Ok(!t["Conditions"]["Anywhere"].is_null())
}

/// Whether an install set up from `template` with these settings is open to
/// anywhere. An error if it would be and the template, one of an older
/// release, has no check of sign-ins.
fn open_to_anywhere(
    template: &[u8],
    params: &BTreeMap<String, Value>,
    current: Option<&BTreeMap<String, String>>,
) -> Result<bool> {
    let now = |k: &str| match params.get(k) {
        Some(Value::Set(v)) => Some(v.as_str()),
        _ => current.and_then(|c| c.get(k)).map(String::as_str),
    };
    if now("AllowFrom") != Some(ANYWHERE) || now("PublicAddress").is_none_or(str::is_empty) {
        return Ok(false);
    }
    if !checks_sign_ins(template)? {
        bail!(
            "that release can't check sign-ins at the load balancer, so it can't be open to anywhere: choose a newer one, or give --allow-from the addresses that people use"
        );
    }
    Ok(true)
}

/// What going back to a list means.
const CLOSES: &str = "  Only the addresses in the list can reach it then, and AWS no longer asks for an\n\
     \x20 authenticator app. AWS stops asking some minutes before it closes the other\n\
     \x20 addresses; until then a password alone is enough.\n";

/// What opening an install to anywhere, or closing it again, means for the
/// people who use it. None if neither happens.
fn anywhere_words(was: bool, is: bool) -> Option<&'static str> {
    match (was, is) {
        (false, true) => Some(
            "  It is open to every internet address. AWS then asks everyone to sign in before they\n\
             \x20 reach elrio, with an authenticator app, such as one on a phone. People set it up\n\
             \x20 at their next sign-in, and run elrio login again on each computer.\n",
        ),
        (true, false) => Some(CLOSES),
        _ => None,
    }
}

/// Where AWS says which address a request came from, unless
/// `ELRIO_ADDRESS_CHECK` names another.
const ADDRESS_CHECK: &str = "https://checkip.amazonaws.com";

/// The internet address this computer is seen at. Only IPv4: that is what the
/// install's load balancer has.
async fn address_here() -> Result<String> {
    let url = std::env::var("ELRIO_ADDRESS_CHECK").unwrap_or_else(|_| ADDRESS_CHECK.to_owned());
    let said = async {
        reqwest::Client::builder()
            .local_address(std::net::IpAddr::from(std::net::Ipv4Addr::UNSPECIFIED))
            .timeout(Duration::from_secs(30))
            .build()?
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await
    }
    .await
    .with_context(|| {
        format!("cannot find your internet address at {url}: give it, such as elrio cloud allow 203.0.113.7")
    })?;
    listed(said.trim()).with_context(|| format!("{url} did not say your internet address"))
}

/// One address or range as the list holds it: `203.0.113.7/32`.
fn listed(given: &str) -> Result<String> {
    let given = given.trim();
    let (ip, bits) = given.split_once('/').unwrap_or((given, "32"));
    let (Ok(ip), Ok(bits @ 0..=32)) = (ip.parse::<std::net::Ipv4Addr>(), bits.parse::<u32>())
    else {
        bail!("{given:?} is not an internet address, such as 203.0.113.7 or 198.51.100.0/24");
    };
    if ip.is_private() || ip.is_loopback() || ip.is_link_local() {
        bail!(
            "{given} is an address inside your own network, which the install never sees. Without an address, elrio cloud allow finds the right one"
        );
    }
    if bits < 8 {
        bail!(
            "{given} is {} internet: list only the addresses that people use, or open the install to everyone who signs in with elrio cloud upgrade --allow-from anywhere",
            if bits == 0 {
                "the whole"
            } else {
                "a large part of the"
            }
        );
    }
    Ok(format!("{}/{bits}", network(ip, bits)))
}

/// The first address of the range that `ip` is in. `bits` is 1 to 32.
fn network(ip: std::net::Ipv4Addr, bits: u32) -> std::net::Ipv4Addr {
    std::net::Ipv4Addr::from_bits(ip.to_bits() & (u32::MAX << (32 - bits)))
}

/// Whether an entry of the list lets in all of another.
fn covers(entry: &str, other: &str) -> bool {
    let parts = |s: &str| -> Option<(std::net::Ipv4Addr, u32)> {
        let (ip, bits) = s.split_once('/')?;
        Some((ip.parse().ok()?, bits.parse().ok().filter(|b| *b <= 32)?))
    };
    match (parts(entry), parts(other)) {
        (Some((_, 0)), Some(_)) => true,
        (Some((a, n)), Some((b, m))) => n <= m && network(a, n) == network(b, n),
        _ => entry == other,
    }
}

/// A change to the list of addresses that may reach an install.
#[derive(Debug, PartialEq, Eq)]
struct NewList {
    add: Vec<String>,
    remove: Vec<String>,
    stay: Vec<String>,
}

impl NewList {
    fn of(current: &str, add: &[String], remove: &[String]) -> Result<Self> {
        let current: Vec<String> = current
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let remove = remove
            .iter()
            .map(|r| {
                // As it is in the list, even if `listed` would refuse it there.
                let wanted = cidrs(r);
                current
                    .iter()
                    .find(|c| **c == wanted || listed(r).is_ok_and(|l| l == **c))
                    .cloned()
                    .ok_or_else(|| {
                        anyhow!("{} is not in the list: {}", r.trim(), current.join(", "))
                    })
            })
            .collect::<Result<Vec<_>>>()?;
        let stay: Vec<String> = current
            .into_iter()
            .filter(|c| !remove.contains(c))
            .collect();
        let mut new: Vec<String> = Vec::new();
        for a in add {
            let a = listed(a)?;
            if !stay.iter().chain(&new).any(|s| covers(s, &a)) {
                new.push(a);
            }
        }
        if stay.is_empty() && new.is_empty() {
            bail!("that leaves no address that may reach the install: add one in the same command");
        }
        Ok(Self {
            add: new,
            remove,
            stay,
        })
    }

    fn all(&self) -> Vec<&str> {
        self.stay
            .iter()
            .chain(&self.add)
            .map(String::as_str)
            .collect()
    }

    fn preview(&self, at: &Install, here: Option<&str>) -> String {
        let mut s = format!(
            "Change who can reach {} (called {} in AWS, in {}):\n",
            at.api, at.stack, at.region
        );
        let lines = |sign: &str, list: &[String]| -> String {
            list.iter()
                .map(|a| {
                    let you = if here == Some(a) { "  (you, now)" } else { "" };
                    format!("  {sign} {a}{you}\n")
                })
                .collect()
        };
        s.push_str(&lines("[+] Add    ", &self.add));
        s.push_str(&lines("[-] Remove ", &self.remove));
        s.push_str(&lines("    Stays  ", &self.stay));
        if self.remove == [ANYWHERE] {
            s.push_str(CLOSES);
            s.push_str("  Runs carry on.\n");
        } else {
            s.push_str("  Nothing else changes, and runs carry on.\n");
        }
        s
    }
}

/// The setup as it is, with each machine image that AWS looks up again at
/// every change, in the words of the template, named as it is now. Otherwise
/// a newer image would replace the server machine, and end its runs. The next
/// upgrade brings the lookup back with its own template.
fn same_images(template: &[u8], resolved: &BTreeMap<String, String>) -> Result<Vec<u8>> {
    fn name(v: &mut serde_json::Value, resolved: &BTreeMap<String, String>) {
        let image = v
            .as_object()
            .filter(|o| o.len() == 1)
            .and_then(|o| resolved.get(o.get("Ref")?.as_str()?));
        if let Some(image) = image {
            *v = serde_json::Value::String(image.clone());
            return;
        }
        match v {
            serde_json::Value::Object(o) => o.values_mut().for_each(|v| name(v, resolved)),
            serde_json::Value::Array(a) => a.iter_mut().for_each(|v| name(v, resolved)),
            _ => {}
        }
    }
    let mut t: serde_json::Value =
        serde_json::from_slice(template).context("the install's setup is not JSON")?;
    if let Some(r) = t.get_mut("Resources") {
        name(r, resolved);
    }
    Ok(serde_json::to_vec(&t)?)
}

/// The names that the setup's `Fn::ForEach` gives one address's two firewall
/// rules: `&{Cidr}` keeps only its digits.
fn rules_of(address: &str) -> [String; 2] {
    let digits: String = address
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    ["AddressHttps", "AddressHttp"].map(|r| format!("{r}{digits}"))
}

/// How a change that AWS previews differs from the new list: what it would do
/// besides, and what it would leave undone.
fn beside_the_list(changes: &[Change], list: &NewList) -> Vec<String> {
    const RULE: &str = "AWS::EC2::SecurityGroupIngress";
    let rules = |l: &[String]| -> Vec<String> { l.iter().flat_map(|a| rules_of(a)).collect() };
    let (add, remove) = (rules(&list.add), rules(&list.remove));
    let wanted = |c: &Change| {
        c.kind == RULE
            && match c.action.as_str() {
                "Add" => add.contains(&c.id),
                "Remove" => remove.contains(&c.id),
                _ => false,
            }
    };
    let mut wrong: Vec<String> = changes
        .iter()
        .filter(|c| c.kind != "AWS::CDK::Metadata" && !wanted(c))
        .map(|c| {
            format!(
                "It would also {} {} ({})",
                c.action.to_lowercase(),
                c.id,
                c.kind
            )
        })
        .collect();
    for (action, rules) in [("Add", add), ("Remove", remove)] {
        for id in rules {
            if !changes.iter().any(|c| c.id == id && c.action == action) {
                wrong.push(format!(
                    "It would not {} {id} ({RULE})",
                    action.to_lowercase()
                ));
            }
        }
    }
    wrong
}

/// The same for going from `ANYWHERE` back to a list. That also takes away the
/// load balancer's check, so here only what matters is refused: another
/// firewall rule, a new server machine, and anything else going away or any
/// loss of data.
fn beside_the_closing(changes: &[Change], list: &NewList) -> Vec<String> {
    const RULE: &str = "AWS::EC2::SecurityGroupIngress";
    const GOES: [&str; 2] = [
        "AWS::ElasticLoadBalancingV2::ListenerRule",
        "AWS::EC2::SecurityGroupEgress",
    ];
    let (rules, others): (Vec<Change>, Vec<Change>) =
        changes.iter().cloned().partition(|c| c.kind == RULE);
    let mut wrong = beside_the_list(&rules, list);
    wrong.extend(refusals(&others));
    if replaces_server(&others) {
        wrong.push("It would also replace the server machine".to_owned());
    }
    wrong.extend(
        others
            .iter()
            .filter(|c| c.action == "Remove" && !GOES.contains(&c.kind.as_str()))
            .map(|c| format!("It would also remove {} ({})", c.id, c.kind)),
    );
    wrong
}

/// A parameter for a change to the setup: a new value, or the one it has.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Set(String),
    Keep,
}

/// The parameters for the template's next version: every setting the
/// install has is kept unless it is given, and Running is always said.
const LARGEST: &str = "LargestWorkerGb";

fn parameters(
    template: &[String],
    current: Option<&BTreeMap<String, String>>,
    settings: &Settings,
    zone_id: Option<&str>,
    zones: Option<&str>,
    running: bool,
) -> Result<BTreeMap<String, Value>> {
    let given = settings.given();
    if given.contains_key(LARGEST) && !template.iter().any(|p| p == LARGEST) {
        bail!(
            "that release has worker machines of one size, 32 GB: choose a newer one, or leave out --largest-worker-gb"
        );
    }
    let mut out = BTreeMap::new();
    let mut missing = Vec::new();
    for p in template {
        let value = if p == "Running" {
            Some(Value::Set(running.to_string()))
        } else if let Some(v) = given.get(p.as_str()) {
            Some(Value::Set(v.clone()))
        } else if p == "ZoneId" && settings.address.is_some() {
            Some(Value::Set(zone_id.unwrap_or_default().to_owned()))
        } else if current.is_some_and(|c| c.contains_key(p)) {
            Some(Value::Keep)
        } else if let (true, Some(z)) = (p == "Zones", zones) {
            Some(Value::Set(z.to_owned()))
        } else if let Some((_, flag)) = REQUIRED.iter().find(|(name, _)| name == p) {
            missing.push(*flag);
            None
        } else {
            // Its default, in the template.
            None
        };
        if let Some(v) = value {
            out.insert(p.clone(), v);
        }
    }
    if !missing.is_empty() {
        bail!(
            "the install has no {} yet: give {} once",
            if missing.len() == 1 {
                "setting for it"
            } else {
                "settings for these"
            },
            missing.join(", ")
        );
    }
    let address = given.get("PublicAddress").cloned().or_else(|| {
        current
            .and_then(|c| c.get("PublicAddress"))
            .filter(|_| out.get("PublicAddress") == Some(&Value::Keep))
            .cloned()
    });
    if address.as_deref().is_some_and(|a| !a.is_empty()) {
        let allow = given
            .get("AllowFrom")
            .or_else(|| current.and_then(|c| c.get("AllowFrom")));
        if allow.is_none_or(|a| a.is_empty()) {
            bail!(
                "a public address needs the internet addresses that may reach it: give --allow-from, such as 203.0.113.7"
            );
        }
        no_wide_ranges(allow.map_or("", String::as_str))?;
    }
    Ok(out)
}

/// One resource's change in a change set.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    id: String,
    kind: String,
    /// Add, Modify or Remove.
    action: String,
    /// True, False or Conditional, for a Modify.
    replacement: String,
    what: Vec<String>,
    /// Only display-safe details, never raw CloudFormation property values.
    details: Vec<String>,
}

impl Change {
    fn from_resource(r: &aws_sdk_cloudformation::types::ResourceChange) -> Self {
        // AWS can report a parameter change twice, once without the cause.
        // Match by path so separate entries in a list keep their own values.
        #[derive(Default)]
        struct Target<'a> {
            name: &'a str,
            path: Option<&'a str>,
            before: Option<&'a str>,
            after: Option<&'a str>,
            cause: Option<&'a str>,
        }
        let mut targets: Vec<Target> = Vec::new();
        for d in r.details() {
            let Some(t) = d.target() else { continue };
            let name = t
                .name()
                .or_else(|| t.attribute().map(|a| a.as_str()))
                .unwrap_or("Property");
            let cause = match d.change_source().map(|x| x.as_str()) {
                Some("ResourceReference" | "ResourceAttribute" | "ParameterReference") => {
                    d.causing_entity()
                }
                _ => None,
            };
            let target = if let Some(existing) = targets.iter_mut().find(|x| {
                x.name == name
                    && x.path == t.path()
                    && (x.cause.is_none() || cause.is_none() || x.cause == cause)
                    && (x.before.is_none()
                        || t.before_value().is_none()
                        || x.before == t.before_value())
                    && (x.after.is_none()
                        || t.after_value().is_none()
                        || x.after == t.after_value())
            }) {
                existing
            } else {
                targets.push_mut(Target {
                    name,
                    path: t.path(),
                    ..Default::default()
                })
            };
            target.before = target.before.or(t.before_value());
            target.after = target.after.or(t.after_value());
            target.cause = target.cause.or(cause);
        }
        let mut details: Vec<_> = targets
            .iter()
            .map(|t| detail(t.name, t.before, t.after, t.cause))
            .collect();
        // Adds and removals can have no property targets. Read only the
        // fields needed to identify a firewall rule, never the whole context.
        let kind = r.resource_type().unwrap_or_default();
        let action = r.action().map(|a| a.as_str()).unwrap_or_default();
        if matches!(
            kind,
            "AWS::EC2::SecurityGroupIngress" | "AWS::EC2::SecurityGroupEgress"
        ) && matches!(action, "Add" | "Remove")
        {
            let adding = action == "Add";
            let context = if adding {
                r.after_context()
            } else {
                r.before_context()
            };
            if let Some(data) =
                context.and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
            {
                for key in [
                    "IpProtocol",
                    "FromPort",
                    "ToPort",
                    "CidrIp",
                    "CidrIpv6",
                    "SourceSecurityGroupId",
                    "DestinationSecurityGroupId",
                    "SourcePrefixListId",
                    "DestinationPrefixListId",
                    "SourceSecurityGroupName",
                ] {
                    if let Some(value) = data["Properties"].get(key) {
                        let raw = value.to_string();
                        let v = value.as_str().unwrap_or(&raw);
                        let line = detail(key, (!adding).then_some(v), adding.then_some(v), None);
                        if !details.contains(&line) {
                            details.push(line);
                        }
                    }
                }
            }
        }
        Self {
            id: r.logical_resource_id().unwrap_or_default().to_owned(),
            kind: kind.to_owned(),
            action: action.to_owned(),
            replacement: r
                .replacement()
                .map(|v| v.as_str().to_owned())
                .unwrap_or_default(),
            what: targets.iter().map(|t| t.name.to_owned()).collect(),
            details,
        }
    }

    fn replaces(&self) -> bool {
        self.action == "Remove" || matches!(self.replacement.as_str(), "True" | "Conditional")
    }
}

/// Why a change to the setup must not go ahead: it would replace or remove
/// something that holds the install's data.
fn refusals(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .filter(|c| KEPT.iter().any(|k| c.id.starts_with(k)) && c.replaces())
        .map(|c| {
            format!(
                "{} ({}) would be {}",
                c.id,
                c.kind,
                if c.action == "Remove" {
                    "removed"
                } else {
                    "replaced"
                }
            )
        })
        .collect()
}

/// The server machine's kind, the only one of its kind in the setup.
const SERVER: &str = "AWS::EC2::Instance";
const LOAD_BALANCER: &str = "AWS::ElasticLoadBalancingV2::LoadBalancer";

/// Whether the change gives the install a new server machine.
fn replaces_server(changes: &[Change]) -> bool {
    changes
        .iter()
        .any(|c| c.kind == SERVER && (c.action == "Add" || c.replaces()))
}

/// Whether the change gives the server machine that stays other settings,
/// which it then has to read (deploy/aws/scripts/elrio-settings.sh).
fn changes_settings(changes: &[Change]) -> bool {
    !replaces_server(changes) && changes.iter().any(|c| c.kind == SERVER)
}

/// Whether the change makes the bucket keep deleted and replaced files, which
/// it did not until now. The template is the one it changes to: an older one
/// stops keeping them, and that needs no wait.
fn starts_keeping_files(changes: &[Change], template: &[u8]) -> bool {
    let Some(c) = changes.iter().find(|c| {
        c.kind == "AWS::S3::Bucket" && c.what.iter().any(|w| w == "VersioningConfiguration")
    }) else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(template).is_ok_and(|t| {
        t["Resources"][&c.id]["Properties"]["VersioningConfiguration"]["Status"] == "Enabled"
    })
}

/// How long S3 may take to be ready once a bucket starts keeping deleted and
/// replaced files. Until then it can answer that a file just written is not
/// there, which would fail a step, or the start of a new server machine. AWS
/// says to write nothing meanwhile
/// (<https://docs.aws.amazon.com/AmazonS3/latest/userguide/manage-versioning-examples.html>).
const BUCKET_READY: Duration = Duration::from_secs(15 * 60);

/// How long until the bucket of an install made at `created` is ready: it was
/// made then, and keeps deleted files from the start. Nothing for one that
/// has been there longer.
fn new_bucket_ready_in(
    created: Option<std::time::SystemTime>,
    now: std::time::SystemTime,
) -> Duration {
    // A clock that is behind AWS's counts as "just made".
    created.map_or(Duration::ZERO, |c| {
        BUCKET_READY.saturating_sub(now.duration_since(c).unwrap_or_default())
    })
}

/// How long the steps before a change to the setup wait. The tests wait less.
#[derive(Debug, Clone, Copy)]
struct Waits {
    bucket: Duration,
    /// For `until_no_runs`.
    every: Duration,
    apart: Duration,
}

const WAITS: Waits = Waits {
    bucket: BUCKET_READY,
    every: Duration::from_secs(60),
    apart: Duration::from_secs(30),
};

/// What an upgrade does to the server machine and the bucket, which decides
/// whether runs can carry on through it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Effect {
    new_server: bool,
    keeps_files: bool,
}

impl Effect {
    fn of(changes: Option<&[Change]>, template: Option<&[u8]>) -> Self {
        let changes = changes.unwrap_or_default();
        Self {
            new_server: replaces_server(changes),
            keeps_files: template.is_some_and(|t| starts_keeping_files(changes, t)),
        }
    }

    /// Whether the upgrade holds new runs and waits for those in progress: it
    /// never stops one. Otherwise they carry on through the upgrade.
    fn runs_wait(self) -> bool {
        self.new_server || self.keeps_files
    }

    /// The same, but on a machine that cannot be reached there is nothing to
    /// wait for.
    fn waits_on(self, machine: &Machine) -> bool {
        self.runs_wait() && *machine != Machine::Unseen
    }

    /// Whether runs may start again on the held machine once the change
    /// ended: always if it stays. If it was to be replaced, only when that
    /// did not work, and not while AWS may still be doing it, because a run
    /// started there would end with it.
    fn lets_runs_start(self, changed: &Result<()>) -> bool {
        !self.new_server || changed.as_ref().is_err_and(|e| !still_changing(e))
    }
}

/// What `up` finds in AWS.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UpPlan {
    /// Nothing yet: set it up.
    Create,
    /// Taken down with `elrio cloud down`: bring the machines back to its
    /// kept data.
    BringBack,
    /// Already running.
    AlreadyUp,
    /// A setup that failed half-way, which a person removes by hand.
    Broken(String),
}

fn up_plan(found: Option<&Stack>) -> UpPlan {
    match found {
        None => UpPlan::Create,
        Some(s) if s.status.ends_with("_FAILED") || s.status == "ROLLBACK_COMPLETE" => {
            UpPlan::Broken(s.status.clone())
        }
        Some(s) if s.running() => UpPlan::AlreadyUp,
        Some(_) => UpPlan::BringBack,
    }
}

/// What an install costs, from AWS's prices in eu-west-1 in December 2026;
/// other regions differ a little.
const COSTS: &str = "\
  What it costs (eu-west-1 prices; other regions differ a little):
    the database             about $12 a month, kept even after elrio cloud down
    the server machine       about $35 a month, with its 200 GB disk
    the public address       about $20 a month, for its load balancer
    each worker              about $0.25 an hour while it runs, nothing when idle
                             (up to $0.50 for a step that needs 128 GB)
    files in the bucket      $0.023 per GB a month
";

/// What `up` will do, before it does anything.
fn up_preview(
    plan: &UpPlan,
    stack: &str,
    region: &str,
    version: &str,
    params: &BTreeMap<String, Value>,
) -> String {
    let set = |k: &str| match params.get(k) {
        Some(Value::Set(v)) => Some(v.as_str()),
        _ => None,
    };
    let address = set("PublicAddress").filter(|a| !a.is_empty());
    let mut s = match plan {
        UpPlan::BringBack => format!(
            "Bring back the install {stack} in {region}, on elrio {version}:\n\
             \x20 Its bucket, database and accounts are there, as they were left;\n\
             \x20 the server machine{} start again.\n",
            if address.is_some() || params.get("PublicAddress") == Some(&Value::Keep) {
                " and its public address"
            } else {
                ""
            }
        ),
        _ => {
            let mut s = format!(
                "Set up elrio {version} as the install {stack} in {region}:\n\
                 \x20 a private network, a bucket for every input, result and log,\n\
                 \x20 a database for every run's history (backed up daily),\n\
                 \x20 sign-ins for people, a server machine, and workers that start\n\
                 \x20 as work arrives (at most {}, of up to {} GB each) and end themselves\n\
                 \x20 when idle.\n",
                set("MaxWorkers").unwrap_or("4"),
                set(LARGEST).unwrap_or("128")
            );
            if let Some(a) = address {
                let from = set("AllowFrom").unwrap_or_default();
                if from == ANYWHERE {
                    s.push_str(&format!(
                        "  A public address, https://{a}, open to every internet address: AWS asks\n\
                         \x20 everyone to sign in, with an authenticator app, before they reach elrio.\n"
                    ));
                } else {
                    s.push_str(&format!(
                        "  A public address, https://{a}, reached only from {}.\n",
                        from.replace(',', ", ")
                    ));
                }
            } else {
                s.push_str(
                    "  No public address: people reach it through a Session Manager tunnel.\n",
                );
            }
            if let Some(e) = set("AdminEmail") {
                s.push_str(&format!(
                    "  The first admin, {e}, gets an email with a first password.\n"
                ));
            }
            if let Some(e) = set("AlertEmail") {
                s.push_str(&format!(
                    "  Budget alerts at ${} a month go to {e}.\n",
                    set("BudgetUsd").unwrap_or("50")
                ));
            }
            s.push_str("  It takes about 20 minutes, most of it for the database.\n");
            s
        }
    };
    s.push_str(COSTS);
    s
}

/// What `down` will do, before it does anything.
fn down_preview(stack: &str, address: Option<&str>) -> String {
    format!(
        "Take down the install {stack}:\n\
         \x20 Goes: the server machine, any workers{}.\n\
         \x20 Stays: the bucket with every input, result and log, the database\n\
         \x20 with every run's history, the people's accounts, and the network.\n\
         \x20 Afterwards it costs about $12 a month, for the database, and $0.023 per\n\
         \x20 GB a month for the bucket. elrio cloud up brings it back as it was.\n",
        if address.is_some() {
            ", the load balancer"
        } else {
            ""
        }
    )
}

/// Which install a preview is about.
struct Install<'a> {
    api: &'a str,
    stack: &'a str,
    region: &'a str,
}

/// What a resource of the setup is, in words, or None for one nobody needs
/// to know about.
fn thing(c: &Change) -> Option<String> {
    let by_prefix = |pairs: &[(&str, &'static str)], other: &'static str| {
        pairs
            .iter()
            .find(|(p, _)| c.id.starts_with(p))
            .map_or(other, |(_, t)| t)
    };
    let kind = c.kind.as_str();
    let t = match kind {
        "AWS::CDK::Metadata" => return None,
        "AWS::EC2::Instance" => "the server machine",
        "AWS::IAM::Role" | "AWS::IAM::Policy" | "AWS::IAM::InstanceProfile" => "the machines' role",
        "AWS::EC2::LaunchTemplate" => by_prefix(
            &[("Worker", "the template workers start from")],
            "the server machine's template",
        ),
        "AWS::EC2::SecurityGroup"
        | "AWS::EC2::SecurityGroupIngress"
        | "AWS::EC2::SecurityGroupEgress" => by_prefix(
            &[
                ("Address", "the public address's firewall"),
                ("Serve", "the server machine's firewall"),
                ("Db", "the database's firewall"),
                ("Machine", "the machines' firewall"),
            ],
            "a firewall",
        ),
        "AWS::S3::Bucket" => "the bucket",
        "AWS::S3::BucketPolicy" => "who may use the bucket",
        "AWS::RDS::DBInstance" => "the database",
        "AWS::RDS::DBSubnetGroup" => "the network",
        "AWS::SecretsManager::Secret" | "AWS::SecretsManager::SecretTargetAttachment" => {
            "the database's password"
        }
        "AWS::Cognito::UserPool" | "AWS::Cognito::UserPoolUser" => "people's accounts",
        "AWS::Cognito::UserPoolClient" | "AWS::Cognito::UserPoolDomain" => "the sign-in page",
        "AWS::ElasticLoadBalancingV2::LoadBalancer"
        | "AWS::ElasticLoadBalancingV2::Listener"
        | "AWS::ElasticLoadBalancingV2::TargetGroup" => "the public address's load balancer",
        "AWS::Route53::RecordSet" => "the public address's name",
        "AWS::CertificateManager::Certificate" => "the public address's certificate",
        "AWS::Budgets::Budget" => "the budget alerts",
        "AWS::SNS::Topic" | "AWS::SNS::Subscription" => "the alert emails",
        "AWS::SSM::Parameter" => "the record of its version",
        k if k.starts_with("AWS::EC2::") => "the network",
        other => other,
    };
    Some(t.to_owned())
}

// Never display arbitrary property values (including tags, scripts and policies).
fn detail(name: &str, before: Option<&str>, after: Option<&str>, cause: Option<&str>) -> String {
    let mut line = name.to_owned();
    let safe = |v: &&str| {
        let v = v.trim_matches('"');
        match name {
            "InstanceType" | "DBInstanceClass" => {
                v.contains('.')
                    && v.len() < 64
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            }
            "SourceSecurityGroupId" | "DestinationSecurityGroupId" => {
                v.strip_prefix("sg-").is_some_and(|id| {
                    matches!(id.len(), 8 | 17) && id.bytes().all(|b| b.is_ascii_hexdigit())
                })
            }
            "FromPort" | "ToPort" => v.parse::<u16>().is_ok(),
            "IpProtocol" => matches!(v, "tcp" | "udp" | "icmp" | "icmpv6" | "-1"),
            "CidrIp" | "CidrIpv6" => v.split_once('/').is_some_and(|(ip, bits)| {
                ip.parse::<std::net::IpAddr>().is_ok() && bits.parse::<u8>().is_ok()
            }),
            _ => false,
        }
    };
    match (before.filter(safe), after.filter(safe)) {
        (Some(a), Some(b)) => line.push_str(&format!("  {a} → {b}")),
        (Some(a), None) => line.push_str(&format!("  previous: {a}")),
        (None, Some(b)) => line.push_str(&format!("  proposed: {b}")),
        _ => line.push_str("  (values hidden or unavailable)"),
    }
    if let Some(id) = cause {
        line.push_str(&format!("  ← {id}"));
    }
    line
}

fn resource_diff(changes: &[&Change]) -> String {
    let mut out = String::new();
    let mut totals = BTreeMap::new();
    for c in changes {
        let action = match c.action.as_str() {
            "Add" => "[+] Add",
            "Remove" => "[-] Remove",
            "Modify" => match c.replacement.as_str() {
                "True" => "[!] Replace",
                "Conditional" => "[~] Update (may replace)",
                "False" => "[~] Update in place",
                _ => "[~] Update (replacement unknown)",
            },
            "" => "[?] Unknown action",
            other => other,
        };
        *totals.entry(action).or_insert(0usize) += 1;
        let access = if c.kind.starts_with("AWS::IAM::")
            || c.kind.contains("SecurityGroup")
            || c.kind.ends_with("Policy")
            || c.what.iter().any(|d| {
                matches!(
                    d.as_str(),
                    "IamInstanceProfile"
                        | "SecurityGroups"
                        | "SecurityGroupIds"
                        | "SecurityGroupIngress"
                        | "SecurityGroupEgress"
                        | "VPCSecurityGroups"
                        | "DBSecurityGroups"
                        | "PubliclyAccessible"
                        | "NetworkInterfaces"
                        | "SourceSecurityGroupId"
                        | "DestinationSecurityGroupId"
                        | "AssociatePublicIpAddress"
                        | "PublicAccessBlockConfiguration"
                )
            }) {
            "  [review access]"
        } else {
            ""
        };
        out.push_str(&format!("    {action}  {}  {}{access}\n", c.kind, c.id));
        if c.details.is_empty() {
            out.push_str("        Property details unavailable\n");
        }
        for d in &c.details {
            out.push_str(&format!("        {d}\n"));
        }
    }
    let summary = totals
        .iter()
        .map(|(action, n)| format!("{action} {n}"))
        .collect::<Vec<_>>()
        .join("   ");
    format!(
        "  AWS resource changes ({})   {summary}\n{out}",
        changes.len()
    )
}

/// The lines said while AWS changes the setup: each part in words, once
/// for each thing that happens to it.
struct Progress {
    stack: String,
    said: Vec<(String, &'static str)>,
}

impl Progress {
    fn new(stack: &str) -> Self {
        Self {
            stack: stack.to_owned(),
            said: Vec::new(),
        }
    }

    /// The line for one of AWS's events, if there is anything to say.
    fn line(&mut self, id: &str, kind: &str, status: &str, reason: Option<&str>) -> Option<String> {
        if id == self.stack {
            return None;
        }
        let part = thing(&Change {
            id: id.to_owned(),
            kind: kind.to_owned(),
            action: String::new(),
            replacement: String::new(),
            what: Vec::new(),
            details: Vec::new(),
        })?;
        let known = self.said.iter().any(|(t, _)| *t == part);
        let doing = status.split('_').next().unwrap_or_default();
        if status.ends_with("_FAILED") {
            let what = match doing {
                "CREATE" => "made",
                "DELETE" => "removed",
                _ => "changed",
            };
            return Some(format!(
                "  {part}: could not be {what} ({id}){}",
                reason.map(|r| format!(": {r}")).unwrap_or_default()
            ));
        }
        if !status.ends_with("_COMPLETE") {
            return None;
        }
        let verb = match (doing, known) {
            ("CREATE", false) => "made",
            ("CREATE", true) => "added to",
            ("UPDATE", _) => "changed",
            ("DELETE", true) => "the old one is removed",
            ("DELETE", false) => "removed",
            _ => return None,
        };
        if self.said.iter().any(|(t, v)| *t == part && *v == verb) {
            return None;
        }
        self.said.push((part.clone(), verb));
        Some(format!("  {part}: {verb}"))
    }
}

/// What the upgrade will do, before it does anything.
fn preview(
    at: &Install,
    from: Option<&str>,
    to: &str,
    running: &[String],
    setup: Option<&[Change]>,
    effect: Effect,
) -> String {
    let from = from.unwrap_or("the version its last deploy installed");
    let version = if from == to {
        format!("elrio {to} stays")
    } else {
        format!("elrio {from} → {to}")
    };
    let changes = setup.unwrap_or_default();
    let runs = match (running.len(), effect.runs_wait()) {
        (0, _) => "No runs are in progress.".to_owned(),
        (n, false) => format!(
            "{n} {} in progress ({}): {} on {from}.",
            if n == 1 { "run is" } else { "runs are" },
            running.join(", "),
            if n == 1 { "it finishes" } else { "they finish" }
        ),
        (n, true) => format!(
            "{n} {} in progress ({}): the upgrade waits for {} to finish first.",
            if n == 1 { "run is" } else { "runs are" },
            running.join(", "),
            if n == 1 { "it" } else { "them" }
        ),
    };
    let mut s = format!(
        "Upgrade {} (called {} in AWS, in {}):\n  {version}\n",
        at.api, at.stack, at.region
    );
    let visible: Vec<_> = changes
        .iter()
        .filter(|c| c.kind != "AWS::CDK::Metadata")
        .collect();
    if visible.is_empty() {
        s.push_str("  The setup in AWS stays as it is.\n");
    } else {
        s.push_str(&resource_diff(&visible));
        let kept: Vec<&str> = [
            "the bucket",
            "the database",
            "people's accounts",
            "the network",
        ]
        .into_iter()
        .filter(|k| !changes.iter().any(|c| thing(c).as_deref() == Some(*k)))
        .collect();
        if let Some((last, rest)) = kept.split_last() {
            let list = if rest.is_empty() {
                (*last).to_owned()
            } else {
                format!("{} and {last}", rest.join(", "))
            };
            s.push_str(&format!("  Stays as it is: {list}.\n"));
        }
    }
    if effect.keeps_files {
        s.push_str(
            "  The bucket starts keeping deleted and replaced files. AWS needs 15 minutes for\n\
             \x20 that, this once, and runs started until the upgrade is done wait.\n",
        );
    }
    if effect.new_server
        && !changes.iter().any(|c| {
            c.kind == SERVER
                && (c.action == "Add" || c.action == "Remove" || c.replacement == "True")
        })
    {
        s.push_str("  AWS may replace the server machine. If replaced, its pages are away for about a minute.\n  New runs wait until the upgrade finishes.\n");
    } else if effect.new_server {
        s.push_str(
            "  The server machine is replaced. The old one stays until the new one answers,\n\
             \x20 so its pages are away for about a minute. Runs started until then wait, and\n\
             \x20 start on the new one.\n",
        );
    } else {
        s.push_str("  The server machine stays; its pages are away for about 10 seconds.\n");
    }
    s.push_str(&format!("  {runs}\n"));
    s
}

// ---------------------------------------------------------------------------
// The commands.

#[derive(Debug, Clone, clap::Args)]
pub struct UpArgs {
    #[command(flatten)]
    pub at: Where,
    #[command(flatten)]
    pub settings: Settings,
    /// The release, such as 0.1.234; the newest unless given.
    #[arg(long)]
    pub version: Option<String>,
    /// Go ahead without asking.
    #[arg(long)]
    pub yes: bool,
}

#[derive(Debug, Clone, clap::Args)]
pub struct UpgradeArgs {
    #[command(flatten)]
    pub at: Where,
    #[command(flatten)]
    pub settings: Settings,
    /// The release, such as 0.1.234; the newest unless given.
    #[arg(long)]
    pub version: Option<String>,
    /// Where you reach it, if it has no public address.
    #[arg(long)]
    pub api: Option<String>,
    /// Repair a server that does not answer. It cannot say who is an admin
    /// then, so your rights in AWS are enough. One that answers is upgraded
    /// as usual, by an admin only.
    #[arg(long)]
    pub repair: bool,
    /// Go ahead without asking.
    #[arg(long)]
    pub yes: bool,
}

#[derive(Debug, Clone, clap::Args)]
pub struct AllowArgs {
    #[command(flatten)]
    pub at: Where,
    /// The internet addresses to let in, such as 203.0.113.7 or
    /// 198.51.100.0/24. Without one, and without --remove, it is the one you
    /// are at.
    pub addresses: Vec<String>,
    /// Addresses to take off the list, separated by commas.
    #[arg(long, value_delimiter = ',')]
    pub remove: Vec<String>,
    /// Go ahead without asking.
    #[arg(long)]
    pub yes: bool,
}

#[derive(Debug, Clone, clap::Args)]
pub struct DownArgs {
    #[command(flatten)]
    pub at: Where,
    /// Where you reach it, if it has no public address.
    #[arg(long)]
    pub api: Option<String>,
    /// Go ahead without asking.
    #[arg(long)]
    pub yes: bool,
}

pub async fn up(a: &UpArgs) -> Result<ExitCode> {
    check_name(&a.at.stack)?;
    let aws = Aws::connect(&a.at).await?;
    let found = aws.stack(&a.at.stack).await?;
    let plan = up_plan(found.as_ref());
    match &plan {
        UpPlan::AlreadyUp => {
            eprintln!(
                "The install {} in {} is already up. To move it to a newer release, or change a setting: elrio cloud upgrade.",
                a.at.stack, aws.region
            );
            return Ok(ExitCode::SUCCESS);
        }
        UpPlan::Broken(status) => bail!(
            "the install {} is a setup that did not finish ({status}). Someone with admin rights deletes it in the CloudFormation console (its data is kept), then elrio cloud up can start again",
            a.at.stack
        ),
        UpPlan::Create | UpPlan::BringBack => {}
    }
    let releases = Releases::new();
    let target = match &a.version {
        Some(v) => v.trim_start_matches('v').to_owned(),
        None => releases.latest().await?,
    };
    eprintln!("Downloading elrio {target}.");
    let files = releases.download(&target).await?;
    let template = files.template.as_deref().ok_or_else(|| {
        anyhow!("release {target} has no setup template: choose a newer one with --version")
    })?;
    let names = template_parameters(template)?;
    let own = match &found {
        Some(s) => Some(s.setup(&a.at.stack)?.bucket),
        None => None,
    };
    check_data_buckets(a.settings.data_buckets.as_deref(), &names, own.as_deref())?;
    let zone = aws.zone_for(&a.settings).await?;
    let current = found.as_ref().map(|s| &s.params);
    // A new install is made without machines first, so that its bucket
    // exists to load the program from; then the machines start.
    let first = parameters(
        &names,
        current,
        &a.settings,
        zone.as_deref(),
        None,
        plan == UpPlan::BringBack,
    )?;
    open_to_anywhere(template, &first, current)?;
    eprint!(
        "{}",
        up_preview(&plan, &a.at.stack, &aws.region, &target, &first)
    );
    let had = current.and_then(|c| c.get("DataBuckets"));
    if let Some(words) = data_buckets_words(had.map(String::as_str), &first) {
        eprint!("{words}");
    }
    if !a.yes && !confirmed("setting up")? {
        eprintln!("Nothing was changed.");
        return Ok(ExitCode::from(1));
    }
    if plan == UpPlan::Create {
        eprintln!("Setting up the network, the bucket, the database and the sign-ins.");
        aws.create(&a.at.stack, template, &first).await?;
    }
    let stack = aws
        .stack(&a.at.stack)
        .await?
        .ok_or_else(|| anyhow!("the install {} is not there", a.at.stack))?;
    let setup = stack.setup(&a.at.stack)?;
    // Also when an `up` that was stopped here is run again.
    let left = new_bucket_ready_in(stack.created, std::time::SystemTime::now());
    if !left.is_zero() {
        eprintln!(
            "Waiting until the new bucket is ready: about {} minutes.",
            left.as_secs().div_ceil(60)
        );
        tokio::time::sleep(left).await;
    }
    let running = parameters(
        &names,
        Some(&stack.params),
        &a.settings,
        zone.as_deref(),
        None,
        true,
    )?;
    let changes = aws.change_set(&a.at.stack, template, &running).await?;
    if let Some(changes) = &changes {
        let refused = refusals(&changes.changes);
        if !refused.is_empty() {
            aws.drop_change_set(&changes.arn).await;
            bail!(
                "not bringing it back: the setup would change its data.\n  {}",
                refused.join("\n  ")
            );
        }
    }
    // An install taken down by an elrio from before its bucket kept deleted
    // files starts doing so now. It has no machines, so no runs either.
    let effect = Effect::of(
        changes.as_ref().map(|c| c.changes.as_slice()),
        Some(template),
    );
    let no_runs = async || Ok(Vec::new());
    aws.before_the_change(&setup, &target, &files, effect, None, no_runs, WAITS)
        .await?;
    eprintln!("Starting the server machine.");
    if let Some(changes) = &changes {
        aws.execute(&a.at.stack, &changes.arn).await?;
    }
    let stack = aws
        .stack(&a.at.stack)
        .await?
        .ok_or_else(|| anyhow!("the install {} is not there", a.at.stack))?;
    let setup = stack.setup(&a.at.stack)?;
    match &setup.address {
        Some(api) => {
            eprintln!("Waiting for {api} to answer; a new server machine takes a few minutes.");
            let answered = wait_for(api, &target, Duration::from_secs(20 * 60)).await?;
            if answered == Answered::SignIn {
                eprintln!("{}", sign_in_again(api));
            } else if plan == UpPlan::BringBack {
                record_change(api, engine::launch::Change::Up, &target).await;
            }
            eprintln!("elrio {target} is up at {api}.");
        }
        None => eprintln!(
            "elrio {target} is up. Reach it through the tunnel: deploy/aws/scripts/ui.sh, then http://localhost:8080."
        ),
    }
    if plan == UpPlan::Create
        && let Some(Value::Set(e)) = first.get("AdminEmail")
    {
        eprintln!(
            "{e} gets an email from AWS with a first password, to sign in with `elrio login`."
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn upgrade(u: &UpgradeArgs) -> Result<ExitCode> {
    // The admin check comes first, before anything in AWS is read, when the
    // address is given; otherwise the setup names it.
    let given_api = u.api.as_deref().map(|a| a.trim_end_matches('/').to_owned());
    let mut silent = false;
    if let Some(api) = &given_api {
        silent = !admin_or_silent(api, u.repair).await?;
    }
    let aws = Aws::connect(&u.at).await?;
    eprintln!("Reading the install {} in {}.", u.at.stack, aws.region);
    let stack = aws.stack(&u.at.stack).await?.ok_or_else(|| {
        anyhow!(
            "there is no install named {} in {}: elrio cloud up sets one up",
            u.at.stack,
            aws.region
        )
    })?;
    if !stack.running() {
        bail!(
            "the install {} is down: elrio cloud up --stack {} brings it back",
            u.at.stack,
            u.at.stack
        );
    }
    let setup = stack.setup(&u.at.stack)?;
    let api = match (given_api, &setup.address) {
        (Some(api), Some(address)) if silent && api != *address => {
            // Its own address decides whether it answers, not one given.
            silent = !admin_or_silent(address, u.repair).await?;
            address.clone()
        }
        (Some(api), _) => api,
        (None, Some(address)) => {
            silent = !admin_or_silent(address, u.repair).await?;
            address.clone()
        }
        (None, None) => bail!(
            "the install {} has no public address: give the one you reach it at with --api, such as http://localhost:8080 through scripts/ui.sh",
            u.at.stack
        ),
    };
    let ssm = aws_sdk_ssm::Client::new(&aws.conf);
    let server = setup
        .orchestrator
        .clone()
        .ok_or_else(|| anyhow!("the install has no server machine"))?;
    // A server that does not answer is looked at on its own machine: whether
    // it really does not, and which runs are going there.
    let machine = if silent {
        eprintln!("{api} does not answer: looking at its machine.");
        match look(&ssm, &server).await {
            Ok(l) if l.answers => bail!(
                "the server answers on its own machine, so it needs no repair, and upgrading it needs an admin who can reach it. {}",
                if setup.address.is_some() {
                    "If your internet address changed, run elrio cloud allow, and then upgrade again. If you can't pass AWS's sign-in, elrio cloud allow with your address, such as 203.0.113.7, goes back to a list"
                } else {
                    "Open the tunnel (deploy/aws/scripts/ui.sh), and give --api http://localhost:8080"
                }
            ),
            Ok(l) => Machine::Seen(l.runs),
            Err(e) => {
                eprintln!("Its machine cannot be reached either: {e:#}");
                Machine::Unseen
            }
        }
    } else {
        Machine::NotLooked
    };
    let current = current_version(&ssm, &setup.version_parameter).await?;
    let releases = Releases::new();
    let target = match &u.version {
        Some(v) => v.trim_start_matches('v').to_owned(),
        None => releases.latest().await?,
    };
    eprintln!("Downloading elrio {target}.");
    let files = releases.download(&target).await?;
    // The setup's next version, if the release carries one: previewed as a
    // change set, which is only carried out after a yes.
    // Open, and with AWS checking sign-ins: a setup from before that check
    // can have the same list.
    let was_open = stack.params.get("AllowFrom").map(String::as_str) == Some(ANYWHERE)
        && setup.address.is_some()
        && checks_sign_ins(&aws.template(&u.at.stack).await?)?;
    let mut open = was_open;
    let mut own_buckets = None;
    let changes = match files.template.as_deref() {
        Some(template) => {
            let names = template_parameters(template)?;
            check_data_buckets(
                u.settings.data_buckets.as_deref(),
                &names,
                Some(&setup.bucket),
            )?;
            let zone = aws.zone_for(&u.settings).await?;
            // An install made before elrio cloud up names its zones: they
            // are kept, the first time, from its setup as it is.
            let zones = if names.iter().any(|n| n == "Zones") && !stack.params.contains_key("Zones")
            {
                zones_named(&aws.template(&u.at.stack).await?)
            } else {
                None
            };
            let params = parameters(
                &names,
                Some(&stack.params),
                &u.settings,
                zone.as_deref(),
                zones.as_deref(),
                true,
            )?;
            open = open_to_anywhere(template, &params, Some(&stack.params))?;
            let had = stack.params.get("DataBuckets").map(String::as_str);
            own_buckets = data_buckets_words(had, &params);
            aws.change_set(&u.at.stack, template, &params).await?
        }
        None => None,
    };
    let setup_changes = changes.as_ref().map(|c| c.changes.as_slice());
    if current.as_deref() == Some(target.as_str()) && changes.is_none() && !silent {
        eprintln!("{api} already runs elrio {target}, and its setup is up to date.");
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(c) = &changes {
        let refused = refusals(&c.changes);
        if !refused.is_empty() {
            aws.drop_change_set(&c.arn).await;
            bail!(
                "not upgrading: the setup would change the install's data.\n  {}",
                refused.join("\n  ")
            );
        }
    }
    let running = match &machine {
        Machine::NotLooked => match runs_in_progress(&api).await {
            Ok(runs) => runs,
            // Not taken for "none": a new server machine would end them.
            Err(e) => {
                if let Some(c) = &changes {
                    aws.drop_change_set(&c.arn).await;
                }
                return Err(e.context(format!(
                    "nothing was changed: cannot read which runs are in progress from {api}"
                )));
            }
        },
        Machine::Seen(runs) => runs.clone(),
        Machine::Unseen => Vec::new(),
    };
    let effect = Effect::of(setup_changes, files.template.as_deref());
    eprint!(
        "{}",
        preview(
            &Install {
                api: &api,
                stack: &u.at.stack,
                region: &aws.region,
            },
            current.as_deref(),
            &target,
            &running,
            setup_changes,
            effect
        )
    );
    if let Some(words) = anywhere_words(was_open, open) {
        eprint!("{words}");
    }
    if let Some(words) = own_buckets {
        eprint!("{words}");
    }
    let new_server = effect.new_server;
    if silent {
        eprint!("{}", repair_words(&machine, new_server));
    }
    if !u.yes && !confirmed("upgrading")? {
        if let Some(c) = &changes {
            aws.drop_change_set(&c.arn).await;
        }
        eprintln!("Nothing was changed.");
        return Ok(ExitCode::from(1));
    }
    // Before a new server machine: no run may be on the old one, and none
    // may start there, until it is gone. Nor may one write files while the
    // bucket gets ready to keep deleted ones.
    let mut hold = None;
    let changed = async {
        if effect.waits_on(&machine) {
            hold = Some(Hold::start(&ssm, &server).await?);
        }
        if hold.is_some() && !running.is_empty() {
            eprintln!("Runs started from now on wait until the upgrade is done.");
        }
        let list = async || match &machine {
            Machine::NotLooked => runs_in_progress(&api).await,
            _ => Ok(look(&ssm, &server).await?.runs),
        };
        aws.before_the_change(&setup, &target, &files, effect, hold.as_mut(), list, WAITS)
            .await?;
        if let Some(c) = &changes {
            if let Some(h) = hold.as_mut().filter(|_| new_server) {
                // Long enough for AWS to be done with the machine, even if
                // this command does not live to see it.
                h.ahead(crate::machine::HELD_FOR_THE_CHANGE).await?;
            }
            eprintln!("Changing the setup.");
            aws.change_setup(&u.at.stack, &setup, &c.arn, current.as_deref())
                .await?;
        }
        anyhow::Ok(())
    }
    .await;
    let unknown = changed.as_ref().is_err_and(still_changing);
    if let Some(h) = hold {
        h.end(effect.lets_runs_start(&changed)).await;
        if unknown && new_server {
            eprintln!(
                "Runs started from now on wait for the new server machine. If AWS puts the old one back, they start there within 2 hours."
            );
        }
    }
    if let (Err(_), Some(c), false) = (&changed, &changes, unknown) {
        aws.drop_change_set(&c.arn).await;
    }
    changed?;
    let mut answered = Answered::Elrio;
    if new_server {
        eprintln!("A new server machine is starting on {target}; waiting for it to answer.");
        answered = wait_for(&api, &target, Duration::from_secs(20 * 60)).await?;
    } else if silent
        || current.as_deref() != Some(target.as_str())
        || setup_changes.is_some_and(changes_settings)
    {
        restart_server(&ssm, &setup, &target, &aws.region).await?;
        eprintln!("Restarted the server on {target}; waiting for it to answer.");
        answered = wait_for(&api, &target, Duration::from_secs(120)).await?;
    }
    if answered == Answered::SignIn {
        eprintln!("{}", sign_in_again(&api));
    } else if current.as_deref() != Some(target.as_str()) {
        let kept = record(&api, current.as_deref(), &target).await;
        match kept {
            // Whoever repaired it may be no admin, or not signed in.
            Err(e) if silent => eprintln!("{e:#}"),
            kept => kept?,
        }
    }
    eprintln!(
        "{api} runs elrio {target}. Runs in progress finish on the version they started with."
    );
    Ok(ExitCode::SUCCESS)
}

/// Changes the list of addresses that may reach the install, and nothing else.
/// It never asks the server: whoever needs this can't reach it. So the rights
/// in AWS decide, as they do for a repair (ARCHITECTURE.md §14.7).
pub async fn allow(a: &AllowArgs) -> Result<ExitCode> {
    // Said before anything in AWS is asked.
    for given in &a.addresses {
        listed(given)?;
    }
    let here = if a.addresses.is_empty() && a.remove.is_empty() {
        Some(address_here().await?)
    } else {
        None
    };
    let aws = Aws::connect(&a.at).await?;
    change_the_list(&aws, a, here.as_deref(), || confirmed("changing the list")).await
}

async fn change_the_list(
    aws: &Aws,
    a: &AllowArgs,
    here: Option<&str>,
    ask: impl FnOnce() -> Result<bool>,
) -> Result<ExitCode> {
    let name = &a.at.stack;
    let stack = aws
        .stack(name)
        .await?
        .ok_or_else(|| anyhow!("there is no install named {name} in {}", aws.region))?;
    let Some(api) = stack.setup(name)?.address else {
        bail!(
            "the install {name} has no public address, so it has no list of addresses: people reach it through the tunnel (deploy/aws/scripts/ui.sh)"
        );
    };
    let current = stack.params.get("AllowFrom").ok_or_else(|| {
        anyhow!(
            "the install {name} was made before elrio cloud: run elrio cloud upgrade --allow-from once first"
        )
    })?;
    // From anywhere to a list, for the addresses given. By the rights in AWS
    // alone, as here always: someone who lost their authenticator app can't
    // pass the sign-in that `elrio cloud upgrade` needs.
    let closing = current == ANYWHERE;
    if closing && (a.addresses.is_empty() || !a.remove.is_empty()) {
        eprintln!(
            "{api} is open to every internet address, so there is no list to change.\n\
             If it doesn't let you in, sign in again: elrio login {api}\n\
             To let in only some addresses from now on, give them: elrio cloud allow 203.0.113.7"
        );
        return Ok(ExitCode::SUCCESS);
    }
    let add: Vec<String> = match here {
        Some(h) => vec![h.to_owned()],
        None => a.addresses.clone(),
    };
    let list = if closing {
        NewList {
            remove: vec![ANYWHERE.to_owned()],
            ..NewList::of("", &add, &[])?
        }
    } else {
        NewList::of(current, &add, &a.remove)?
    };
    if list.add.is_empty() && list.remove.is_empty() {
        eprintln!(
            "{api} already lets {} in. The list is {}.",
            here.unwrap_or("them"),
            list.all().join(", ")
        );
        if here.is_some() {
            eprintln!(
                "If it still doesn't answer you, the server may be broken: elrio cloud upgrade --repair looks at it."
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut params: BTreeMap<String, Value> = stack
        .params
        .keys()
        .map(|k| (k.clone(), Value::Keep))
        .collect();
    params.insert("AllowFrom".to_owned(), Value::Set(list.all().join(",")));
    let template = same_images(&aws.template(name).await?, &stack.resolved)?;
    let Some(changes) = aws.change_set(name, &template, &params).await? else {
        bail!("AWS says that the new list changes nothing in {name}, so nothing was changed");
    };
    let wrong = if closing {
        beside_the_closing(&changes.changes, &list)
    } else {
        beside_the_list(&changes.changes, &list)
    };
    if !wrong.is_empty() {
        aws.drop_change_set(&changes.arn).await;
        bail!(
            "nothing was changed: what AWS would do is not the change to the list.\n  {}",
            wrong.join("\n  ")
        );
    }
    let at = Install {
        api: &api,
        stack: name,
        region: &aws.region,
    };
    eprint!("{}", list.preview(&at, here));
    let yes = if a.yes { Ok(true) } else { ask() };
    if !matches!(yes, Ok(true)) {
        aws.drop_change_set(&changes.arn).await;
        yes?;
        eprintln!("Nothing was changed.");
        return Ok(ExitCode::from(1));
    }
    aws.execute(name, &changes.arn).await?;
    eprintln!("{api} can be reached from {}.", list.all().join(", "));
    if here.is_some() && !list.stay.is_empty() {
        eprintln!(
            "If nobody uses an old address any more, take it off: elrio cloud allow --remove {}",
            list.stay[0].trim_end_matches("/32")
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn down(d: &DownArgs) -> Result<ExitCode> {
    let given_api = d.api.as_deref().map(|a| a.trim_end_matches('/').to_owned());
    if let Some(api) = &given_api {
        admin_check(api, "take it down").await?;
    }
    let aws = Aws::connect(&d.at).await?;
    take_down(&aws, d, given_api, || confirmed("taking it down")).await
}

async fn take_down(
    aws: &Aws,
    d: &DownArgs,
    given_api: Option<String>,
    ask: impl FnOnce() -> Result<bool>,
) -> Result<ExitCode> {
    check_name(&d.at.stack)?;
    let read = async || {
        aws.stack(&d.at.stack)
            .await?
            .ok_or_else(|| anyhow!("there is no install named {} in {}", d.at.stack, aws.region))
    };
    let mut stack = read().await?;
    // An earlier `down` was stopped, and AWS carried on without it.
    if !stack.running() && stack.status.ends_with("_IN_PROGRESS") {
        eprintln!("AWS is still taking it down.");
        aws.wait(&d.at.stack, Instant::now()).await?;
        stack = read().await?;
    }
    // An elrio up to 0.4.0 could set it to down and leave the machines there.
    if !stack.running() && !stack.outputs.contains_key("OrchestratorId") {
        let ends = aws.ends(&d.at.stack, true).await?;
        let left = ends.into_iter().filter(|(_, (_, gone))| !gone);
        nothing_left(left.map(|(id, (what, _))| (id, what)), &aws.region)?;
        eprintln!(
            "The install {} is already down; its data is kept. elrio cloud up --stack {} brings it back.",
            d.at.stack, d.at.stack
        );
        return Ok(ExitCode::SUCCESS);
    }
    if !stack.params.contains_key("Running") {
        bail!(
            "the install {} was made before elrio cloud: run elrio cloud upgrade once first, giving its settings, such as --alert-email, --admin-email and --admin-name",
            d.at.stack
        );
    }
    let setup = stack.setup(&d.at.stack)?;
    let api = match (given_api, &setup.address) {
        (Some(api), _) => api,
        (None, Some(address)) => {
            admin_check(address, "take it down").await?;
            address.clone()
        }
        (None, None) => bail!(
            "the install {} has no public address: give the one you reach it at with --api, such as http://localhost:8080 through scripts/ui.sh",
            d.at.stack
        ),
    };
    no_runs_to_end(&api).await?;
    eprint!("{}", down_preview(&d.at.stack, setup.address.as_deref()));
    if !d.yes && !ask()? {
        eprintln!("Nothing was changed.");
        return Ok(ExitCode::from(1));
    }
    let ssm = aws_sdk_ssm::Client::new(&aws.conf);
    let version = current_version(&ssm, &setup.version_parameter)
        .await?
        .unwrap_or_default();
    let mut params: BTreeMap<String, Value> = stack
        .params
        .keys()
        .map(|k| (k.clone(), Value::Keep))
        .collect();
    params.insert("Running".to_owned(), Value::Set("false".to_owned()));
    // Previewed before the workers end, so that a change that would not stop
    // the server is found while everything still works.
    let template = aws.template(&d.at.stack).await?;
    let Some(changes) = aws.change_set(&d.at.stack, &template, &params).await? else {
        bail!(LEAVES_THE_SERVER);
    };
    let checked = match machines_that_go(&changes.changes) {
        // One may have started during the preview.
        Ok(machines) => no_runs_to_end(&api).await.map(|()| machines),
        Err(e) => Err(e),
    };
    let machines = match checked {
        Ok(m) => m,
        Err(e) => {
            aws.drop_change_set(&changes.arn).await;
            return Err(e);
        }
    };
    record_change(&api, engine::launch::Change::Down, &version).await;
    if let Some(server) = &setup.orchestrator
        && let Err(e) = run_on(
            &ssm,
            server,
            vec!["/usr/local/bin/elrio-pool set 0".to_owned()],
            "elrio cloud down: end the workers",
        )
        .await
    {
        eprintln!("Could not end the workers ({e:#}); they end themselves after 15 idle minutes.");
    }
    eprintln!("Taking down the machines.");
    aws.execute(&d.at.stack, &changes.arn).await?;
    let ends = aws.ends(&d.at.stack, false).await.with_context(|| {
        format!(
            "cannot see whether the machines of {} are gone: run elrio cloud down again, or look in the EC2 console in {}",
            d.at.stack, aws.region
        )
    })?;
    let left = machines
        .into_iter()
        .filter(|(id, _)| !ends.get(id).is_some_and(|(_, gone)| *gone));
    nothing_left(left, &aws.region)?;
    eprintln!(
        "The install {} is down; its data is kept. elrio cloud up --stack {} --region {} brings it back.",
        d.at.stack, d.at.stack, aws.region
    );
    Ok(ExitCode::SUCCESS)
}

/// An error that names the machines, by ID and in words, that AWS did not say
/// it ended.
fn nothing_left(left: impl Iterator<Item = (String, String)>, region: &str) -> Result<()> {
    let left: Vec<String> = left.map(|(id, what)| format!("{what} ({id})")).collect();
    if !left.is_empty() {
        bail!(
            "AWS did not say that it ended {}, so it may still run and cost money. Look for it in the EC2 console in {region}, and end it there; if it is gone already, the install is down. Its data is kept",
            left.join(" and ")
        );
    }
    Ok(())
}

/// Refuses to take an install down while its runs are going.
async fn no_runs_to_end(api: &str) -> Result<()> {
    let running = runs_in_progress(api).await?;
    if !running.is_empty() {
        bail!(
            "not taking it down: {} in progress ({}). Try again once {} finished, or cancel {}",
            if running.len() == 1 {
                "a run is"
            } else {
                "runs are"
            },
            running.join(", "),
            if running.len() == 1 {
                "it has"
            } else {
                "they have"
            },
            if running.len() == 1 { "it" } else { "them" }
        );
    }
    Ok(())
}

const LEAVES_THE_SERVER: &str = "nothing was changed: AWS says that this change would leave the server machine running. elrio cloud upgrade gives AWS the whole setup again: run it, then try again";

/// The machines that cost money for as long as they are there, and that a
/// change takes away: each one's ID, and what it is in words. An error if the
/// change would leave the server machine, or touch the data.
fn machines_that_go(changes: &[Change]) -> Result<Vec<(String, String)>> {
    let refused = refusals(changes);
    if !refused.is_empty() {
        bail!(
            "nothing was changed: taking it down would change its data.\n  {}",
            refused.join("\n  ")
        );
    }
    let gone = |c: &&Change| c.action == "Remove" && [SERVER, LOAD_BALANCER].contains(&&*c.kind);
    let machines: Vec<&Change> = changes.iter().filter(gone).collect();
    if !machines.iter().any(|c| c.kind == SERVER) {
        bail!(LEAVES_THE_SERVER);
    }
    Ok(machines
        .into_iter()
        .filter_map(|c| Some((c.id.clone(), thing(c)?)))
        .collect())
}

/// An install's name: CloudFormation's rules, and starting with elrio, the
/// only stacks the elrio-install role may change.
fn check_name(stack: &str) -> Result<()> {
    let ok = stack.to_lowercase().starts_with("elrio")
        && stack.len() <= 30
        && stack.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !ok {
        bail!(
            "an install's name starts with elrio, has at most 30 letters, digits and hyphens, such as elrio-lab: {stack:?} does not"
        );
    }
    Ok(())
}

/// The parameters a template declares.
fn template_parameters(template: &[u8]) -> Result<Vec<String>> {
    let t: serde_json::Value =
        serde_json::from_slice(template).context("the release's template is not JSON")?;
    Ok(t["Parameters"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default())
}

/// The zones a setup's subnets name, in order, such as
/// `eu-west-1a,eu-west-1b`; none if it leaves them to the region.
fn zones_named(template: &[u8]) -> Option<String> {
    let t: serde_json::Value = serde_json::from_slice(template).ok()?;
    let subnets: BTreeMap<&String, &serde_json::Value> = t["Resources"]
        .as_object()?
        .iter()
        .filter(|(_, r)| r["Type"] == "AWS::EC2::Subnet")
        .map(|(id, r)| (id, &r["Properties"]["AvailabilityZone"]))
        .collect();
    let zones: Option<Vec<&str>> = subnets.values().map(|z| z.as_str()).collect();
    zones.filter(|z| !z.is_empty()).map(|z| z.join(","))
}

// ---------------------------------------------------------------------------
// AWS.

/// The person's AWS login, working through the elrio-install role.
struct Aws {
    conf: aws_config::SdkConfig,
    role_arn: String,
    region: String,
}

/// How often a change that AWS is making is looked at, and for how long.
/// The tests' fake AWS is quicker.
const LOOK_EVERY: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 10_000 });
const LOOK_FOR: Duration = Duration::from_secs(if cfg!(test) { 12 } else { 90 * 60 });

/// How a change ended is not known: AWS may still be making it. So nothing
/// may be undone, unlike after a change that AWS says did not work.
#[derive(Debug)]
struct StillChanging(String);

impl std::fmt::Display for StillChanging {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}. AWS carries on without this command, so nothing was put back. Look at the stack in the CloudFormation console, and once it says UPDATE_COMPLETE or UPDATE_ROLLBACK_COMPLETE, try again",
            self.0
        )
    }
}

impl std::error::Error for StillChanging {}

fn still_changing(e: &anyhow::Error) -> bool {
    e.is::<StillChanging>()
}

/// A change set made and described, not yet carried out.
struct ChangeSet {
    arn: String,
    changes: Vec<Change>,
}

/// An install as CloudFormation describes it.
#[derive(Debug, Clone, Default)]
struct Stack {
    created: Option<std::time::SystemTime>,
    status: String,
    params: BTreeMap<String, String>,
    /// What AWS found for each parameter that it looks up, such as the newest
    /// machine image.
    resolved: BTreeMap<String, String>,
    outputs: BTreeMap<String, String>,
}

impl Stack {
    /// Whether its machines are up: true unless `elrio cloud down` set
    /// Running to false. A setup from before has no such setting, and runs.
    fn running(&self) -> bool {
        self.params.get("Running").map(String::as_str) != Some("false")
    }

    fn setup(&self, stack: &str) -> Result<Setup> {
        let get = |k: &str| {
            self.outputs
                .get(k)
                .cloned()
                .ok_or_else(|| anyhow!("the install {stack} has no {k}"))
        };
        Ok(Setup {
            bucket: get("BucketName")?,
            orchestrator: self.outputs.get("OrchestratorId").cloned(),
            version_parameter: self
                .outputs
                .get("VersionParameter")
                .cloned()
                .unwrap_or_else(|| format!("/elrio/{stack}/version")),
            address: self
                .outputs
                .get("Address")
                .filter(|a| a.starts_with("https://"))
                .cloned(),
        })
    }
}

/// The install's setup, as its CloudFormation outputs describe it.
#[derive(Debug, Clone, Default)]
struct Setup {
    bucket: String,
    /// None while the install is down.
    orchestrator: Option<String>,
    version_parameter: String,
    address: Option<String>,
}

impl Aws {
    async fn connect(at: &Where) -> Result<Self> {
        let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
        if let Some(r) = &at.region {
            loader = loader.region(aws_config::Region::new(r.clone()));
        }
        let base = loader.load().await;
        let region = base.region().map(|r| r.to_string()).ok_or_else(|| {
            anyhow!(
                "no AWS region: set one in your AWS profile, or give --region, such as eu-west-1"
            )
        })?;
        let me = aws_sdk_sts::Client::new(&base)
            .get_caller_identity()
            .send()
            .await
            .context(
                "cannot read your AWS login: is it current (aws sso login), and AWS_PROFILE set?",
            )?;
        let account = me
            .account()
            .ok_or_else(|| anyhow!("AWS did not say which account you are in"))?;
        let role_arn = format!("arn:aws:iam::{account}:role/{}", at.role);
        let provider = aws_config::sts::AssumeRoleProvider::builder(&role_arn)
            .session_name("elrio-cloud")
            .configure(&base)
            .build()
            .await;
        let conf = base
            .to_builder()
            .credentials_provider(aws_sdk_sts::config::SharedCredentialsProvider::new(
                provider,
            ))
            .build();
        aws_sdk_sts::Client::new(&conf)
            .get_caller_identity()
            .send()
            .await
            .with_context(|| {
                format!(
                    "cannot work through the role {role_arn}. Someone with admin rights in the AWS account makes it once, from deploy/aws/install-role.json (https://elrio.io/aws.html, step 1), and lets you use it"
                )
            })?;
        Ok(Self {
            conf,
            role_arn,
            region,
        })
    }

    fn cfn(&self) -> aws_sdk_cloudformation::Client {
        aws_sdk_cloudformation::Client::new(&self.conf)
    }

    async fn stack(&self, name: &str) -> Result<Option<Stack>> {
        let out = match self.cfn().describe_stacks().stack_name(name).send().await {
            Ok(o) => o,
            Err(e) if format!("{e:?}").contains("does not exist") => return Ok(None),
            Err(e) => {
                return Err(anyhow!(e).context(format!("cannot read the install {name} in AWS")));
            }
        };
        let Some(s) = out.stacks().first() else {
            return Ok(None);
        };
        if s.stack_status().map(|x| x.as_str()) == Some("DELETE_COMPLETE") {
            return Ok(None);
        }
        Ok(Some(Stack {
            created: s.creation_time().and_then(|t| (*t).try_into().ok()),
            status: s
                .stack_status()
                .map(|x| x.as_str().to_owned())
                .unwrap_or_default(),
            params: s
                .parameters()
                .iter()
                .filter_map(|p| {
                    Some((
                        p.parameter_key()?.to_owned(),
                        p.parameter_value().unwrap_or_default().to_owned(),
                    ))
                })
                .collect(),
            resolved: s
                .parameters()
                .iter()
                .filter_map(|p| {
                    Some((
                        p.parameter_key()?.to_owned(),
                        p.resolved_value().filter(|v| !v.is_empty())?.to_owned(),
                    ))
                })
                .collect(),
            outputs: s
                .outputs()
                .iter()
                .filter_map(|o| Some((o.output_key()?.to_owned(), o.output_value()?.to_owned())))
                .collect(),
        }))
    }

    /// The hosted zone of the public address the settings give, if any.
    async fn zone_for(&self, settings: &Settings) -> Result<Option<String>> {
        let Some(address) = settings
            .address
            .as_deref()
            .map(bare_address)
            .filter(|a| !a.is_empty())
        else {
            return Ok(None);
        };
        let r53 = aws_sdk_route53::Client::new(&self.conf);
        let labels: Vec<&str> = address.split('.').collect();
        for i in 1..labels.len().saturating_sub(1) {
            let name = format!("{}.", labels[i..].join("."));
            let got = r53
                .list_hosted_zones_by_name()
                .dns_name(&name)
                .max_items(1)
                .send()
                .await
                .context("cannot read the account's Route 53 hosted zones")?;
            if let Some(z) = got.hosted_zones().first()
                && z.name() == name
                && !z.config().is_some_and(|c| c.private_zone())
            {
                return Ok(Some(z.id().trim_start_matches("/hostedzone/").to_owned()));
            }
        }
        bail!(
            "no Route 53 hosted zone in this account holds {address}: make one for its domain first (https://elrio.io/aws.html, step 2)"
        )
    }

    fn parameters(params: &BTreeMap<String, Value>) -> Vec<Parameter> {
        params
            .iter()
            .map(|(k, v)| match v {
                Value::Set(s) => Parameter::builder()
                    .parameter_key(k)
                    .parameter_value(s)
                    .build(),
                Value::Keep => Parameter::builder()
                    .parameter_key(k)
                    .use_previous_value(true)
                    .build(),
            })
            .collect()
    }

    const CAPABILITIES: [Capability; 3] = [
        Capability::CapabilityIam,
        Capability::CapabilityNamedIam,
        Capability::CapabilityAutoExpand,
    ];

    async fn create(
        &self,
        stack: &str,
        template: &[u8],
        params: &BTreeMap<String, Value>,
    ) -> Result<()> {
        let started = Instant::now();
        self.cfn()
            .create_stack()
            .stack_name(stack)
            .template_body(String::from_utf8_lossy(template))
            .set_parameters(Some(Self::parameters(params)))
            .set_capabilities(Some(Self::CAPABILITIES.to_vec()))
            .role_arn(&self.role_arn)
            .tags(Tag::builder().key("project").value("elrio").build())
            .send()
            .await
            .with_context(|| format!("cannot set up {stack}"))?;
        self.wait(stack, started).await
    }

    /// Makes a change set for the template with these parameters, and
    /// describes it; None when it changes nothing.
    async fn change_set(
        &self,
        stack: &str,
        template: &[u8],
        params: &BTreeMap<String, Value>,
    ) -> Result<Option<ChangeSet>> {
        let name = format!(
            "elrio-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        );
        let made = self
            .cfn()
            .create_change_set()
            .stack_name(stack)
            .change_set_name(&name)
            .template_body(String::from_utf8_lossy(template))
            .set_parameters(Some(Self::parameters(params)))
            .set_capabilities(Some(Self::CAPABILITIES.to_vec()))
            .role_arn(&self.role_arn)
            .send()
            .await
            .with_context(|| format!("cannot preview the change to {stack}"))?;
        let arn = made
            .id()
            .ok_or_else(|| anyhow!("CloudFormation gave no change set ID"))?
            .to_owned();
        eprintln!("Asking AWS what the change would do: about a minute.");
        let started = Instant::now();
        let mut said = 0;
        let deadline = started + Duration::from_secs(300);
        loop {
            let waited = started.elapsed().as_secs();
            if waited >= said + 30 {
                said = waited - waited % 30;
                eprintln!("  still waiting for AWS ({said} s)");
            }
            let mut changes = Vec::new();
            let mut token = None;
            let mut status;
            loop {
                let d = self
                    .cfn()
                    .describe_change_set()
                    .change_set_name(&arn)
                    .include_property_values(true)
                    .set_next_token(token)
                    .send()
                    .await
                    .context("cannot read the change's preview")?;
                status = d
                    .status()
                    .map(|s| s.as_str().to_owned())
                    .unwrap_or_default();
                if status == "FAILED" {
                    let why = d.status_reason().unwrap_or_default();
                    if why.contains("didn't contain changes") || why.contains("No updates") {
                        self.drop_change_set(&arn).await;
                        return Ok(None);
                    }
                    bail!("the change to {stack} cannot be made: {why}");
                }
                for c in d.changes() {
                    if let Some(r) = c.resource_change() {
                        changes.push(Change::from_resource(r));
                    }
                }
                token = d.next_token().map(str::to_owned);
                if token.is_none() {
                    break;
                }
            }
            if status == "CREATE_COMPLETE" {
                return Ok(Some(ChangeSet { arn, changes }));
            }
            if Instant::now() > deadline {
                bail!("the preview of the change to {stack} took over 5 minutes");
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    /// The install's setup as it is, as AWS was given it. Unless asked for the
    /// original, AWS gives the one it made of it, in which `Fn::ForEach` has
    /// already run for the old list of addresses, so a new list does nothing.
    async fn template(&self, stack: &str) -> Result<Vec<u8>> {
        let out = self
            .cfn()
            .get_template()
            .stack_name(stack)
            .template_stage(aws_sdk_cloudformation::types::TemplateStage::Original)
            .send()
            .await
            .with_context(|| format!("cannot read the setup of {stack}"))?;
        Ok(out.template_body().unwrap_or_default().as_bytes().to_vec())
    }

    async fn drop_change_set(&self, arn: &str) {
        let _ = self
            .cfn()
            .delete_change_set()
            .change_set_name(arn)
            .send()
            .await;
    }

    async fn execute(&self, stack: &str, arn: &str) -> Result<()> {
        let started = Instant::now();
        let asked = self
            .cfn()
            .execute_change_set()
            .change_set_name(arn)
            .send()
            .await;
        // AWS may have taken the request, and its answer been lost.
        if let Err(e) = asked
            && !self.began(stack, arn, started).await?
        {
            return Err(anyhow!(e).context(format!("cannot change {stack}")));
        }
        self.wait(stack, started).await
    }

    /// Whether AWS began to carry out a change set, asked until it says.
    async fn began(&self, stack: &str, arn: &str, started: Instant) -> Result<bool> {
        loop {
            let got = self
                .cfn()
                .describe_change_set()
                .change_set_name(arn)
                .send()
                .await;
            match got {
                Ok(d) => {
                    return Ok(d
                        .execution_status()
                        .is_some_and(|s| s.as_str().starts_with("EXECUTE_")));
                }
                Err(e) if started.elapsed() > LOOK_FOR => {
                    let e = anyhow!(e);
                    bail!(StillChanging(format!(
                        "cannot tell whether AWS began the change to {stack} ({e:#})"
                    )));
                }
                Err(_) => tokio::time::sleep(LOOK_EVERY).await,
            }
        }
    }

    /// Carries out an upgrade's change set. If AWS put the old setup back,
    /// the machines that are there still run the old version, so machines
    /// that start from now on load that one again.
    async fn change_setup(
        &self,
        stack: &str,
        setup: &Setup,
        arn: &str,
        old_version: Option<&str>,
    ) -> Result<()> {
        let changed = self.execute(stack, arn).await;
        if let (Err(e), Some(v)) = (&changed, old_version)
            && !still_changing(e)
        {
            // Why the change did not work matters more, and is returned.
            if let Err(e) = self.set_version(setup, v).await {
                eprintln!("Could not make elrio {v} the version of new machines again: {e:#}");
            }
        }
        changed
    }

    /// The machines that cost money and that AWS began to delete: each one's ID,
    /// what it is in words, and whether it is gone. CloudFormation gives up on
    /// a part that it can't delete after three tries: it takes the part out of
    /// the setup and still says `UPDATE_COMPLETE`. So only the event of its end
    /// shows that it is gone. Looks at the latest change to the setup, or at
    /// every one that AWS still remembers.
    async fn ends(&self, stack: &str, every: bool) -> Result<BTreeMap<String, (String, bool)>> {
        let mut ends = BTreeMap::new();
        let mut token = None;
        loop {
            let page = self
                .cfn()
                .describe_stack_events()
                .stack_name(stack)
                .set_next_token(token)
                .send()
                .await
                .with_context(|| format!("cannot read what AWS did to {stack}"))?;
            // The newest come first, so the first one of a machine counts.
            for e in page.stack_events() {
                let id = e.logical_resource_id().unwrap_or_default();
                let what = match e.resource_type() {
                    Some(SERVER) => "the server machine",
                    Some(LOAD_BALANCER) => "the public address's load balancer",
                    _ => "",
                };
                match e.resource_status().map(|s| s.as_str()) {
                    Some("UPDATE_IN_PROGRESS") if id == stack && !every => return Ok(ends),
                    Some(s) if !what.is_empty() && s.starts_with("DELETE_") => {
                        ends.entry(id.to_owned())
                            .or_insert_with(|| (what.to_owned(), s == "DELETE_COMPLETE"));
                    }
                    _ => {}
                }
            }
            token = page.next_token().map(str::to_owned);
            if token.is_none() {
                return Ok(ends);
            }
        }
    }

    /// Waits for a change to the setup to finish, printing each resource as
    /// it is done. Only AWS says that it did not work: when AWS cannot be
    /// reached, such as while a laptop's network is away, it keeps asking.
    async fn wait(&self, stack: &str, started: Instant) -> Result<()> {
        let since = aws_sdk_cloudformation::primitives::DateTime::from(
            std::time::SystemTime::now() - started.elapsed() - Duration::from_secs(5),
        );
        let mut seen = std::collections::BTreeSet::new();
        let mut progress = Progress::new(stack);
        let deadline = Instant::now() + LOOK_FOR;
        let mut away = None;
        loop {
            if Instant::now() > deadline {
                bail!(StillChanging(match away {
                    Some(e) => format!("cannot see how the change to {stack} ends ({e:#})"),
                    None => format!(
                        "the change to {stack} is still going after {} minutes",
                        LOOK_FOR.as_secs() / 60
                    ),
                }));
            }
            tokio::time::sleep(LOOK_EVERY).await;
            if let Ok(ev) = self
                .cfn()
                .describe_stack_events()
                .stack_name(stack)
                .send()
                .await
            {
                let mut fresh: Vec<_> = ev
                    .stack_events()
                    .iter()
                    .filter(|e| e.timestamp().is_some_and(|t| *t >= since))
                    .filter(|e| seen.insert(e.event_id().unwrap_or_default().to_owned()))
                    .collect();
                fresh.reverse();
                for e in fresh {
                    if let Some(line) = progress.line(
                        e.logical_resource_id().unwrap_or_default(),
                        e.resource_type().unwrap_or_default(),
                        e.resource_status().map(|s| s.as_str()).unwrap_or_default(),
                        e.resource_status_reason(),
                    ) {
                        eprintln!("{line}");
                    }
                }
            }
            let now = match self.stack(stack).await {
                Ok(s) => s.ok_or_else(|| anyhow!("the install {stack} is gone"))?,
                Err(e) => {
                    if away.is_none() {
                        eprintln!("{e:#}. AWS carries on with the change; still trying to see it.");
                    }
                    away = Some(e);
                    continue;
                }
            };
            if away.take().is_some() {
                eprintln!("AWS answers again.");
            }
            match now.status.as_str() {
                "CREATE_COMPLETE" | "UPDATE_COMPLETE" => return Ok(()),
                s if s.ends_with("ROLLBACK_COMPLETE") || s.ends_with("_FAILED") => bail!(
                    "the change to {stack} did not work ({s}); AWS put back what was there. The lines above say why"
                ),
                _ => {}
            }
        }
    }

    /// Copies the release into the bucket and makes it the install's
    /// version. Machines that start from now on load it.
    async fn install_release(&self, setup: &Setup, version: &str, files: &Files) -> Result<()> {
        let s3 = aws_sdk_s3::Client::new(&self.conf);
        let mut put = vec![("elrio", &files.program), ("elrio-pool", &files.pool)];
        if let Some(t) = &files.template {
            put.push((TEMPLATE, t));
        }
        for (name, bytes) in put {
            let key = format!("releases/{version}/{name}");
            s3.put_object()
                .bucket(&setup.bucket)
                .key(&key)
                .body(bytes.clone().into())
                .send()
                .await
                .with_context(|| format!("cannot copy {name} into s3://{}/{key}", setup.bucket))?;
        }
        eprintln!("Copied elrio {version} into the install's bucket.");
        self.set_version(setup, version).await
    }

    /// Everything between the yes and the change to the setup, in the only
    /// safe order: no run is going, the bucket is ready, and still no run is
    /// going, and only then is the release copied, which a new machine reads.
    #[allow(clippy::too_many_arguments)]
    async fn before_the_change(
        &self,
        setup: &Setup,
        version: &str,
        files: &Files,
        effect: Effect,
        mut hold: Option<&mut Hold>,
        mut list: impl AsyncFnMut() -> Result<Vec<String>>,
        waits: Waits,
    ) -> Result<()> {
        if hold.is_some() {
            until_no_runs(&mut list, waits.every, waits.apart).await?;
        }
        if effect.keeps_files {
            // The hold outlasts the wait without this command too: a laptop
            // may sleep, and a run would then write to the bucket too early.
            if let Some(h) = &mut hold {
                h.ahead(waits.bucket).await?;
            }
            self.keep_files(setup, waits.bucket).await?;
            // If it slept for longer, the hold lapsed and a run may have
            // started, which a new server machine would end.
            if let Some(h) = &mut hold {
                h.ahead(Duration::ZERO).await?;
                until_no_runs(&mut list, waits.every, waits.apart).await?;
            }
        }
        self.install_release(setup, version, files).await
    }

    /// Makes the bucket keep deleted and replaced files, and waits until S3 is
    /// `ready` for it. The setup's change says the same, but too late: by then
    /// a new machine reads the release, and runs start on it. Whoever stops
    /// this half-way waits again the next time, because the setup still says
    /// that the bucket does not keep them.
    async fn keep_files(&self, setup: &Setup, ready: Duration) -> Result<()> {
        use aws_sdk_s3::types::{BucketVersioningStatus, VersioningConfiguration};
        aws_sdk_s3::Client::new(&self.conf)
            .put_bucket_versioning()
            .bucket(&setup.bucket)
            .versioning_configuration(
                VersioningConfiguration::builder()
                    .status(BucketVersioningStatus::Enabled)
                    .build(),
            )
            .send()
            .await
            .with_context(|| format!("cannot make {} keep deleted files", setup.bucket))?;
        eprintln!(
            "The bucket now keeps deleted and replaced files. Waiting {} minutes until AWS is ready.",
            ready.as_secs() / 60
        );
        tokio::time::sleep(ready).await;
        Ok(())
    }

    /// Makes `version` the one machines that start from now on load.
    async fn set_version(&self, setup: &Setup, version: &str) -> Result<()> {
        aws_sdk_ssm::Client::new(&self.conf)
            .put_parameter()
            .name(&setup.version_parameter)
            .value(version)
            .r#type(aws_sdk_ssm::types::ParameterType::String)
            .overwrite(true)
            .send()
            .await
            .with_context(|| format!("cannot set {}", setup.version_parameter))?;
        Ok(())
    }
}

/// Who a server says is asking.
enum Asked {
    Admin,
    /// It does not say.
    Silent(Silence),
}

/// Why a server does not say who is asking, in words.
enum Silence {
    /// No answer came back.
    Nothing(String),
    /// It answers that it, or the server behind it, fails.
    Failing(String),
    /// AWS's load balancer asks for a sign-in first.
    Front,
}

/// Only an admin of the install, a person signed in with `elrio login`.
async fn admin_check(api: &str, what: &str) -> Result<()> {
    match ask_admin(api, what).await? {
        Asked::Admin => Ok(()),
        Asked::Silent(why) => bail!("{}", silent_words(api, &why)),
    }
}

/// True for an admin; with `repair`, false for a server that does not
/// answer, which leaves the rights in AWS (ARCHITECTURE.md §14.7).
async fn admin_or_silent(api: &str, repair: bool) -> Result<bool> {
    match ask_admin(api, "upgrade it").await? {
        Asked::Admin => {
            if repair {
                eprintln!("{api} answers, so this is an upgrade as usual.");
            }
            Ok(true)
        }
        Asked::Silent(_) if repair => Ok(false),
        Asked::Silent(why) => bail!(
            "{}. If the server is broken, elrio cloud upgrade --repair puts it right, with your rights in AWS",
            silent_words(api, &why)
        ),
    }
}

/// Why a server does not say who is asking. Nothing at all from a public
/// address is what someone sees whose own address is not in its list.
fn silent_words(api: &str, why: &Silence) -> String {
    match why {
        Silence::Failing(why) => format!("cannot reach {api}: {why}"),
        Silence::Front => format!(
            "AWS asks for a sign-in before {api}: sign this command line in with `elrio login {api}`, then try again"
        ),
        Silence::Nothing(why) if api.starts_with("https://") => format!(
            "cannot reach {api}: {why}. If your internet address changed, elrio cloud allow lets the new one in"
        ),
        Silence::Nothing(why) => format!("cannot reach {api}: {why}"),
    }
}

async fn ask_admin(api: &str, what: &str) -> Result<Asked> {
    let api = api.trim_end_matches('/');
    let sent = crate::login::signed_in(
        reqwest::Client::new()
            .get(format!("{api}/api/v1/permissions"))
            .timeout(Duration::from_secs(30)),
        api,
    )
    .await
    .send()
    .await;
    let res = match sent {
        Ok(r) => r,
        Err(e) => return Ok(Asked::Silent(Silence::Nothing(format!("{:#}", anyhow!(e))))),
    };
    // Its own failure, or the load balancer's word for a server that is away.
    if res.status().is_server_error() {
        return Ok(Asked::Silent(Silence::Failing(format!(
            "it answered {}",
            res.status()
        ))));
    }
    if res.status() == reqwest::StatusCode::UNAUTHORIZED {
        if from_the_front(res.status(), &res.text().await.unwrap_or_default()) {
            return Ok(Asked::Silent(Silence::Front));
        }
        bail!(
            "{api} has logins: sign this command line in with `elrio login {api}`, then try again"
        );
    }
    let p: engine::launch::Permissions = res
        .error_for_status()
        .with_context(|| format!("{api} did not say who you are"))?
        .json()
        .await?;
    match p.account {
        // A server without logins has no admins; the AWS login is the lock.
        None => Ok(Asked::Admin),
        Some(a) if a.role == core_types::account::Role::Admin => Ok(Asked::Admin),
        Some(a) => bail!(
            "only an admin of {api} can {what}, and {}'s role is {}",
            a.name,
            a.role.name()
        ),
    }
}

/// What `--repair` knows of the server machine.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Machine {
    /// Its server answers, so nobody looked.
    NotLooked,
    /// The runs going on it, by ID.
    Seen(Vec<String>),
    /// It cannot be reached.
    Unseen,
}

/// What a repair says before it asks, below the preview.
fn repair_words(machine: &Machine, new_server: bool) -> String {
    let mut s = "  The server does not answer, so it cannot say whether you are an admin: this\n\
         \x20 goes by your rights in AWS alone.\n"
        .to_owned();
    if *machine == Machine::Unseen {
        s.push_str(if new_server {
            "  Its machine cannot be reached either: a run still going there ends when it\n\
             \x20 is replaced. elrio run --resume carries on from its finished steps.\n"
        } else {
            "  Its machine cannot be reached either, so this is likely to fail. Restart the\n\
             \x20 machine in the EC2 console first, which ends any run still going there.\n"
        });
    }
    s
}

/// What the server machine says of itself.
#[derive(Debug, Default, PartialEq, Eq)]
struct Look {
    /// Whether elrio serve answers there.
    answers: bool,
    runs: Vec<String>,
}

/// Asks the machine itself: whether elrio serve can say who is asking, and
/// the processes that coordinate runs, each `elrio … run …` or
/// `elrio … runs take-over <run>`.
const LOOK: &str = r#"code=$(curl -s -o /dev/null --max-time 30 -w '%{http_code}' http://127.0.0.1:8080/api/v1/permissions || true)
if [ "${code:-000}" != 000 ] && [ "$code" -lt 500 ]; then echo answers; fi
ps -ww -eo args= | awk '$1 ~ /(^|\/)elrio$/ { run = 0; id = "a run started on the machine"; for (i = 2; i <= NF; i++) { if ($i == "run") run = 1; if ($i == "--run-id") id = $(i + 1); if ($i == "take-over" && $(i - 1) == "runs") { run = 1; if ($(i + 1) ~ /^[^-]/) id = $(i + 1) } } if (run) print "run " id }'"#;

fn looked(said: &str) -> Look {
    Look {
        answers: said.lines().any(|l| l == "answers"),
        runs: said
            .lines()
            .filter_map(|l| l.strip_prefix("run "))
            .map(str::to_owned)
            .collect(),
    }
}

async fn look(ssm: &aws_sdk_ssm::Client, server: &str) -> Result<Look> {
    let said = run_on(
        ssm,
        server,
        vec![LOOK.to_owned()],
        "elrio cloud upgrade: look at the server",
    )
    .await?;
    Ok(looked(&said))
}

/// Makes the file that holds new runs, dated `ahead` of now, which holds them
/// for that much longer than `HELD_FOR`.
fn hold_script(ahead: Duration) -> String {
    format!(
        "mkdir -p {0} && touch -d '+{1} seconds' {0}/{2}",
        crate::machine::RUN_DIR,
        ahead.as_secs(),
        crate::machine::HELD
    )
}

/// Holds new runs on the server machine while it is being replaced, or the
/// bucket gets ready to keep deleted files (`crate::machine`), until ended. It
/// lapses by itself after this command goes away: in 15 minutes, in 30 while
/// the bucket gets ready, or once AWS is replacing the machine, in 2 hours,
/// since AWS carries on without this command.
struct Hold {
    ssm: aws_sdk_ssm::Client,
    server: String,
    renewing: tokio::task::JoinHandle<()>,
}

impl Hold {
    async fn start(ssm: &aws_sdk_ssm::Client, server: &str) -> Result<Self> {
        let hold = hold_script(Duration::ZERO);
        Self::set(ssm, server, &hold).await?;
        Ok(Self {
            ssm: ssm.clone(),
            server: server.to_owned(),
            renewing: Self::renew(ssm, server, hold),
        })
    }

    /// Holds from now for `ahead` longer than `HELD_FOR`, even if this command
    /// goes away.
    async fn ahead(&mut self, ahead: Duration) -> Result<()> {
        self.renewing.abort();
        let hold = hold_script(ahead);
        Self::set(&self.ssm, &self.server, &hold).await?;
        self.renewing = Self::renew(&self.ssm, &self.server, hold);
        Ok(())
    }

    fn renew(ssm: &aws_sdk_ssm::Client, server: &str, hold: String) -> tokio::task::JoinHandle<()> {
        let (ssm, server) = (ssm.clone(), server.to_owned());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(crate::machine::HELD_FOR / 5).await;
                // It may be gone already, replaced. If not, the next one
                // is well before the hold lapses.
                if let Err(e) = Self::set(&ssm, &server, &hold).await {
                    tracing::warn!(error = %e, "could not renew the hold on new runs");
                }
            }
        })
    }

    async fn set(ssm: &aws_sdk_ssm::Client, server: &str, hold: &str) -> Result<()> {
        run_on(
            ssm,
            server,
            vec![hold.to_owned()],
            "elrio cloud upgrade: hold new runs",
        )
        .await
        .map(drop)
    }

    /// Stops renewing it, and with `release`, lets runs start again.
    async fn end(self, release: bool) {
        self.renewing.abort();
        if release
            && let Err(e) = run_on(
                &self.ssm,
                &self.server,
                vec![format!(
                    "rm -f {}/{}",
                    crate::machine::RUN_DIR,
                    crate::machine::HELD
                )],
                "elrio cloud upgrade: let runs start again",
            )
            .await
        {
            eprintln!("Runs may wait up to 2 hours before they start again: {e:#}");
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.renewing.abort();
    }
}

async fn current_version(ssm: &aws_sdk_ssm::Client, name: &str) -> Result<Option<String>> {
    match ssm.get_parameter().name(name).send().await {
        Ok(p) => Ok(p.parameter().and_then(|p| p.value()).map(str::to_owned)),
        Err(e)
            if e.as_service_error()
                .is_some_and(|s| s.is_parameter_not_found()) =>
        {
            Ok(None)
        }
        Err(e) => Err(anyhow!(e).context(format!("cannot read {name}"))),
    }
}

/// The runs in progress, by number, such as RNASEQ-14: of all runs, since a
/// long one can be older than many that ended.
async fn runs_in_progress(api: &str) -> Result<Vec<String>> {
    const PAGE: usize = 200;
    let mut running = Vec::new();
    let mut before = String::new();
    loop {
        let res = crate::login::signed_in(
            reqwest::Client::new().get(format!("{api}/api/v1/runs?limit={PAGE}{before}")),
            api,
        )
        .await
        .send()
        .await?
        .error_for_status()?;
        let runs: Vec<serde_json::Value> = res.json().await?;
        running.extend(
            runs.iter()
                // An interrupted one goes on as soon as it is taken over.
                .filter(|r| r["state"] == "running" || r["state"] == "interrupted")
                .filter_map(|r| r["number"].as_str().or(r["run_id"].as_str()))
                .map(str::to_owned),
        );
        match runs.last().and_then(|r| r["run_id"].as_str()) {
            Some(last) if runs.len() == PAGE => before = format!("&before={last}"),
            _ => return Ok(running),
        }
    }
}

/// Waits until no run is in progress, asking `list` again `every` so often,
/// so that one that started meanwhile is waited for too. Ends once two
/// answers in a row, `apart`, name none: a run shows a moment after it starts.
async fn until_no_runs(
    mut list: impl AsyncFnMut() -> Result<Vec<String>>,
    every: Duration,
    apart: Duration,
) -> Result<()> {
    let (mut said, mut none, mut failed) = (Vec::new(), false, 0);
    loop {
        match list().await {
            Ok(runs) if runs.is_empty() => {
                if none {
                    return Ok(());
                }
                (none, failed) = (true, 0);
                tokio::time::sleep(apart).await;
                continue;
            }
            Ok(runs) => {
                (none, failed) = (false, 0);
                if runs != said {
                    eprintln!(
                        "Waiting for {} to finish before changing the setup.",
                        runs.join(", ")
                    );
                    said = runs;
                }
            }
            // Never taken for "none"; a wait of hours outlasts a few.
            Err(e) => {
                (none, failed) = (false, failed + 1);
                if failed == 10 {
                    return Err(e.context("cannot read which runs are in progress"));
                }
                eprintln!("Could not read which runs are in progress ({e:#}); asking again.");
            }
        }
        tokio::time::sleep(every).await;
    }
}

pub(crate) fn confirmed(what: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("not {what} without a yes: run it in a terminal, or add --yes");
    }
    eprint!("Go ahead? [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// Runs a shell script on the server machine through SSM, waits, and gives
/// back what it printed.
async fn run_on(
    ssm: &aws_sdk_ssm::Client,
    machine: &str,
    script: Vec<String>,
    comment: &str,
) -> Result<String> {
    let sent = ssm
        .send_command()
        .document_name("AWS-RunShellScript")
        .instance_ids(machine)
        .parameters("commands", script)
        .comment(comment)
        .send()
        .await
        .context("cannot reach the server machine through SSM")?;
    let id = sent
        .command()
        .and_then(|c| c.command_id())
        .ok_or_else(|| anyhow!("SSM gave no command ID"))?
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let got = ssm
            .get_command_invocation()
            .command_id(&id)
            .instance_id(machine)
            .send()
            .await;
        if let Ok(inv) = got {
            use aws_sdk_ssm::types::CommandInvocationStatus as S;
            match inv.status() {
                Some(S::Success) => {
                    return Ok(inv.standard_output_content().unwrap_or_default().to_owned());
                }
                Some(S::Pending | S::InProgress | S::Delayed) | None => {}
                Some(other) => bail!(
                    "{comment} failed ({other:?}): {}{}",
                    inv.standard_output_content().unwrap_or_default(),
                    inv.standard_error_content().unwrap_or_default()
                ),
            }
        }
        if Instant::now() > deadline {
            bail!("{comment}: not finished within 5 minutes (SSM command {id})");
        }
    }
}

/// What the server machine does to move to `version`: fetch it, update the
/// database, then replace and restart the server.
fn restart_script(bucket: &str, version: &str, region: &str) -> Vec<String> {
    let from = format!("s3://{}/releases/{version}", bucket);
    vec![
        "set -euo pipefail".to_owned(),
        format!("aws s3 cp --quiet --region {region} {from}/elrio /usr/local/bin/elrio.new"),
        format!(
            "aws s3 cp --quiet --region {region} {from}/elrio-pool /usr/local/bin/elrio-pool.new"
        ),
        "chmod 0755 /usr/local/bin/elrio.new /usr/local/bin/elrio-pool.new".to_owned(),
        // Before anything is replaced: if it fails, the old version is still
        // running, on a database it knows. Going back to a release from
        // before numbered migrations has nothing to run.
        "if /usr/local/bin/elrio.new db --help | grep -qw migrate; then /usr/local/bin/elrio-env /usr/local/bin/elrio.new db migrate; fi".to_owned(),
        "mv /usr/local/bin/elrio.new /usr/local/bin/elrio".to_owned(),
        "mv /usr/local/bin/elrio-pool.new /usr/local/bin/elrio-pool".to_owned(),
        // A setting that changed is in the machine's tags. Setups from before
        // have none, and no elrio-settings.
        "if [ -x /usr/local/bin/elrio-settings ]; then /usr/local/bin/elrio-settings; fi".to_owned(),
        "systemctl restart elrio-serve".to_owned(),
        "sleep 2".to_owned(),
        "systemctl is-active elrio-serve".to_owned(),
        "elrio --version".to_owned(),
    ]
}

/// Restarts `elrio serve` on the server machine on `version`, through SSM.
/// Only the server restarts: runs it started keep going, on their own
/// version (elrio-serve.service has KillMode=process).
async fn restart_server(
    ssm: &aws_sdk_ssm::Client,
    setup: &Setup,
    version: &str,
    region: &str,
) -> Result<()> {
    let server = setup
        .orchestrator
        .as_deref()
        .ok_or_else(|| anyhow!("the install has no server machine"))?;
    let script = restart_script(&setup.bucket, version, region);
    run_on(
        ssm,
        server,
        script,
        &format!("elrio cloud upgrade to {version}"),
    )
    .await
    .map(drop)
}

/// Who answers at an install's address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answered {
    Elrio,
    /// AWS's load balancer, which asks for a sign-in this computer doesn't
    /// have.
    SignIn,
}

fn sign_in_again(api: &str) -> String {
    format!(
        "AWS asks for a sign-in before {api}, and this computer has none yet, so this was not kept in the install's history. Sign in: elrio login {api}"
    )
}

/// Whether a refusal is the load balancer's: elrio's own say why, in JSON.
fn from_the_front(status: reqwest::StatusCode, body: &str) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED
        && !serde_json::from_str::<serde_json::Value>(body).is_ok_and(|b| b["error"].is_string())
}

/// Waits until the server answers, running `version`. Where AWS checks
/// sign-ins and this computer has none, AWS's refusal has to do: the server
/// machine has said by then that elrio runs on it.
async fn wait_for(api: &str, version: &str, within: Duration) -> Result<Answered> {
    let deadline = Instant::now() + within;
    loop {
        let got = crate::login::signed_in(
            reqwest::Client::new().get(format!("{api}/api/v1/permissions")),
            api,
        )
        .await
        .send()
        .await;
        if let Ok(res) = got {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            if from_the_front(status, &body) {
                return Ok(Answered::SignIn);
            }
            if let Ok(p) = serde_json::from_str::<engine::launch::Permissions>(&body)
                && p.version == version
            {
                return Ok(Answered::Elrio);
            }
        }
        if Instant::now() > deadline {
            bail!(
                "{api} did not answer as elrio {version} within {} minutes",
                within.as_secs() / 60
            );
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Keeps the upgrade in the install's history, naming who upgraded.
async fn record(api: &str, from: Option<&str>, to: &str) -> Result<()> {
    let res = crate::login::signed_in(
        reqwest::Client::new().post(format!("{api}/api/v1/install/upgrades")),
        api,
    )
    .await
    .json(&engine::launch::NewUpgrade {
        from: from.map(str::to_owned),
        to: to.to_owned(),
    })
    .send()
    .await?;
    if !res.status().is_success() {
        bail!(
            "upgraded, but not recorded in the install's history: {}",
            res.text().await.unwrap_or_default()
        );
    }
    Ok(())
}

/// Keeps an up or a down in the install's history, when the person is
/// signed in as an admin; says so when it cannot.
async fn record_change(api: &str, change: engine::launch::Change, version: &str) {
    let sent = crate::login::signed_in(
        reqwest::Client::new().post(format!("{api}/api/v1/install/changes")),
        api,
    )
    .await
    .json(&engine::launch::NewInstallChange {
        change,
        version: version.to_owned(),
    })
    .send()
    .await;
    match sent {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => eprintln!(
            "Not kept in the install's history: {}",
            r.text().await.unwrap_or_default()
        ),
        Err(e) => eprintln!("Not kept in the install's history: {e}"),
    }
}

/// A release's files, checked against its checksums.
#[derive(Debug)]
struct Files {
    program: Vec<u8>,
    pool: Vec<u8>,
    /// Releases made before the template was added carry none.
    template: Option<Vec<u8>>,
}

/// Releases on GitHub, read with the person's GitHub login while the
/// repository is private (`GITHUB_TOKEN`, or `gh auth token`).
#[derive(Debug)]
struct Releases {
    api: String,
    token: Option<String>,
    http: reqwest::Client,
}

impl Releases {
    fn new() -> Self {
        let token = std::env::var("GITHUB_TOKEN").ok().or_else(|| {
            std::process::Command::new("gh")
                .args(["auth", "token"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        });
        Self {
            api: std::env::var("ELRIO_RELEASES_API").unwrap_or_else(|_| RELEASES_API.to_owned()),
            token,
            http: reqwest::Client::new(),
        }
    }

    fn get(&self, url: &str) -> reqwest::RequestBuilder {
        let r = self.http.get(url).header("User-Agent", "elrio");
        match &self.token {
            Some(t) => r.bearer_auth(t),
            None => r,
        }
    }

    async fn release(&self, path: &str) -> Result<serde_json::Value> {
        let res = self
            .get(&format!("{}/releases/{path}", self.api))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .context("cannot reach GitHub for elrio's releases")?;
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            bail!(
                "no such release ({path}); while elrio's repository is private, sign in to GitHub with `gh auth login`"
            );
        }
        Ok(res.error_for_status()?.json().await?)
    }

    async fn latest(&self) -> Result<String> {
        let r = self.release("latest").await?;
        Ok(r["tag_name"]
            .as_str()
            .ok_or_else(|| anyhow!("the latest release has no tag"))?
            .trim_start_matches('v')
            .to_owned())
    }

    async fn download(&self, version: &str) -> Result<Files> {
        let r = self.release(&format!("tags/v{version}")).await?;
        let asset = |name: &str| -> Option<String> {
            r["assets"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|a| a["name"] == name)
                .and_then(|a| a["url"].as_str())
                .map(str::to_owned)
        };
        let need =
            |name: &str| asset(name).ok_or_else(|| anyhow!("release {version} has no {name}"));
        let fetch = |url: String| async move {
            let res = self
                .get(&url)
                .header("Accept", "application/octet-stream")
                .send()
                .await?
                .error_for_status()?;
            anyhow::Ok(res.bytes().await?.to_vec())
        };
        let sums = String::from_utf8(fetch(need(SUMS)?).await?)?;
        let program = fetch(need(PROGRAM)?).await?;
        let pool = fetch(need(POOL)?).await?;
        check(&sums, PROGRAM, &program)?;
        check(&sums, POOL, &pool)?;
        let template = match asset(TEMPLATE) {
            Some(url) => {
                let t = fetch(url).await?;
                check(&sums, TEMPLATE, &t)?;
                Some(t)
            }
            None => None,
        };
        Ok(Files {
            program,
            pool,
            template,
        })
    }
}

/// Checks `bytes` against the line for `name` in a `sha256sum` listing.
fn check(sums: &str, name: &str, bytes: &[u8]) -> Result<()> {
    let want = sums
        .lines()
        .filter_map(|l| l.split_once("  "))
        .find(|(_, n)| n.trim() == name)
        .map(|(h, _)| h.trim().to_lowercase())
        .ok_or_else(|| anyhow!("the release's checksums do not list {name}"))?;
    let got: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != want {
        bail!("{name} does not match the release's checksum: not installing it");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        [
            "AlertEmail",
            "AdminEmail",
            "AdminName",
            "RequireLogins",
            "PublicAddress",
            "ZoneId",
            "AllowFrom",
            "MaxWorkers",
            "LargestWorkerGb",
            "BudgetUsd",
            "PublicDataBuckets",
            "DataBuckets",
            "Running",
            "Zones",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    use aws_sdk_cloudformation::types::{
        ChangeAction, Replacement, ResourceChange, ResourceChangeDetail, ResourceTargetDefinition,
    };
    fn change(id: &str, kind: &str, action: &str, replacement: &str) -> Change {
        Change::from_resource(
            &ResourceChange::builder()
                .logical_resource_id(id)
                .resource_type(kind)
                .action(ChangeAction::from(action))
                .set_replacement((!replacement.is_empty()).then(|| Replacement::from(replacement)))
                .build(),
        )
    }

    fn modify(id: &str, kind: &str, replacement: &str, what: &[&str]) -> Change {
        let mut r = ResourceChange::builder()
            .logical_resource_id(id)
            .resource_type(kind)
            .action(ChangeAction::Modify)
            .replacement(Replacement::from(replacement));
        for w in what {
            r = r.details(
                ResourceChangeDetail::builder()
                    .target(ResourceTargetDefinition::builder().name(*w).build())
                    .build(),
            );
        }
        Change::from_resource(&r.build())
    }

    #[test]
    fn an_upgrade_updates_the_database_before_it_replaces_the_program() {
        let script = restart_script("bucket", "0.1.9", "eu-west-1");
        let at = |what: &str| script.iter().position(|l| l.contains(what)).unwrap();
        assert_eq!(script[0], "set -euo pipefail");
        assert!(
            at("elrio-env /usr/local/bin/elrio.new db migrate") < at("mv /usr/local/bin/elrio.new")
        );
        assert!(at("mv /usr/local/bin/elrio.new") < at("systemctl restart"));
    }

    #[test]
    fn a_release_file_that_does_not_match_its_checksum_is_refused() {
        let sums = "1ff1ce6a74d6c5a7b0de0e1fcb88c0c27b98e2e1c5d93d9ad3e0d3a6eac4f4c4  elrio-pool\n";
        let err = check(sums, "elrio-pool", b"something else").unwrap_err();
        assert!(err.to_string().contains("does not match"), "{err}");
        let good: String = Sha256::digest(b"pool")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        check(&format!("{good}  elrio-pool\n"), "elrio-pool", b"pool").unwrap();
        assert!(check(&format!("{good}  other\n"), "elrio-pool", b"pool").is_err());
    }

    #[tokio::test]
    async fn preview_requests_property_values_and_preserves_the_bucket_wait() {
        let (aws, _) = fake_aws_request(|action, _, request| match action {
            "CreateChangeSet" => says(action,"<Id>arn:change</Id>"),
            "DescribeChangeSet" if request.contains("IncludePropertyValues=true") => says(action,
                "<Status>CREATE_COMPLETE</Status><Changes><member><ResourceChange>
                <LogicalResourceId>Store1D2A845B</LogicalResourceId><ResourceType>AWS::S3::Bucket</ResourceType>
                <Action>Modify</Action><Replacement>False</Replacement>
                <Details><member><Target><Attribute>Properties</Attribute><Name>VersioningConfiguration</Name></Target></member></Details>
                </ResourceChange></member></Changes>"),
            _ => says(action,"<Status>FAILED</Status><StatusReason>unexpected request</StatusReason>"),
        }).await;
        let template = bucket_template(true);
        let set = aws
            .change_set("Elrio", &template, &BTreeMap::new())
            .await
            .unwrap()
            .unwrap();
        let effect = Effect::of(Some(&set.changes), Some(&template));
        assert!(effect.keeps_files && effect.runs_wait());
        assert_eq!(WAITS.bucket, Duration::from_secs(900));
    }

    #[test]
    fn preview_merges_parameter_details_and_distinguishes_replacements() {
        use aws_sdk_cloudformation::types::{ChangeSource, ResourceAttribute};
        let tag = ResourceTargetDefinition::builder()
            .attribute(ResourceAttribute::Tags)
            .before_value("private")
            .build();
        let size = ResourceTargetDefinition::builder()
            .name("InstanceType")
            .before_value("t3.medium")
            .after_value("t3.large")
            .build();
        let parameter = |target, name: &str| {
            ResourceChangeDetail::builder()
                .target(target)
                .change_source(ChangeSource::ParameterReference)
                .causing_entity(name)
                .build()
        };
        let server = ResourceChange::builder()
            .logical_resource_id("Server")
            .resource_type(SERVER)
            .action(ChangeAction::Modify)
            .replacement(Replacement::Conditional)
            .details(ResourceChangeDetail::builder().target(tag.clone()).build())
            .details(parameter(tag, "MaxWorkers"))
            .details(
                ResourceChangeDetail::builder()
                    .target(
                        ResourceTargetDefinition::builder()
                            .name("IamInstanceProfile")
                            .build(),
                    )
                    .change_source(ChangeSource::ResourceReference)
                    .causing_entity("Role")
                    .build(),
            )
            .details(parameter(size.clone(), "MachineSize"))
            .details(ResourceChangeDetail::builder().target(size).build())
            .details(
                ResourceChangeDetail::builder()
                    .target(
                        ResourceTargetDefinition::builder()
                            .name("UserData")
                            .after_value("private script")
                            .build(),
                    )
                    .build(),
            )
            .build();
        let setup = [
            Change::from_resource(&server),
            modify("Role", "AWS::IAM::Role", "True", &[]),
            modify(
                "Db",
                "AWS::RDS::DBInstance",
                "False",
                &["VPCSecurityGroups"],
            ),
            change("New", "AWS::SNS::Topic", "Add", ""),
            change("Old", "AWS::SNS::Topic", "Remove", ""),
            change("Metadata", "AWS::CDK::Metadata", "Modify", ""),
        ];
        let here = Install {
            api: "example",
            stack: "Elrio",
            region: "eu-west-1",
        };
        let p = preview(
            &here,
            Some("1"),
            "2",
            &[],
            Some(&setup),
            Effect::of(Some(&setup), None),
        );
        assert_eq!(p, "Upgrade example (called Elrio in AWS, in eu-west-1):
  elrio 1 → 2
  AWS resource changes (5)   [!] Replace 1   [+] Add 1   [-] Remove 1   [~] Update (may replace) 1   [~] Update in place 1
    [~] Update (may replace)  AWS::EC2::Instance  Server  [review access]
        Tags  (values hidden or unavailable)  ← MaxWorkers
        IamInstanceProfile  (values hidden or unavailable)  ← Role
        InstanceType  t3.medium → t3.large  ← MachineSize
        UserData  (values hidden or unavailable)
    [!] Replace  AWS::IAM::Role  Role  [review access]
        Property details unavailable
    [~] Update in place  AWS::RDS::DBInstance  Db  [review access]
        VPCSecurityGroups  (values hidden or unavailable)
    [+] Add  AWS::SNS::Topic  New
        Property details unavailable
    [-] Remove  AWS::SNS::Topic  Old
        Property details unavailable
  Stays as it is: the bucket, people's accounts and the network.
  AWS may replace the server machine. If replaced, its pages are away for about a minute.
  New runs wait until the upgrade finishes.
  No runs are in progress.
");
    }

    #[test]
    fn access_markers_cover_network_settings_and_rule_peers() {
        for name in [
            "IamInstanceProfile",
            "VPCSecurityGroups",
            "DBSecurityGroups",
            "PubliclyAccessible",
            "NetworkInterfaces",
            "SecurityGroups",
            "SecurityGroupIds",
            "SecurityGroupIngress",
            "SecurityGroupEgress",
            "AssociatePublicIpAddress",
            "PublicAccessBlockConfiguration",
            "SourceSecurityGroupId",
            "DestinationSecurityGroupId",
        ] {
            let resource = modify("Machine", SERVER, "False", &[name]);
            assert!(
                resource_diff(&[&resource]).contains("[review access]"),
                "{name}"
            );
        }
        for (kind, key) in [
            ("Ingress", "SourceSecurityGroupId"),
            ("Egress", "DestinationSecurityGroupId"),
        ] {
            let rule = ResourceChange::builder()
                .resource_type(format!("AWS::EC2::SecurityGroup{kind}"))
                .action(ChangeAction::Add)
                .after_context(serde_json::json!({"Properties":{(key):"sg-1234abcd"}}).to_string())
                .build();
            let c = Change::from_resource(&rule);
            assert_eq!(c.details, [format!("{key}  proposed: sg-1234abcd")]);
        }
    }

    #[test]
    fn firewall_preview_reads_only_rule_fields_from_context() {
        let rule = ResourceChange::builder()
            .action(ChangeAction::Add)
            .resource_type("AWS::EC2::SecurityGroupIngress")
            .logical_resource_id("AllowHttps")
            .after_context(r#"{"Properties":{"FromPort":443,"CidrIp":"192.0.2.0/24","Description":"private text"}}"#)
            .build();
        let output = resource_diff(&[&Change::from_resource(&rule)]);
        assert!(output.contains("FromPort  proposed: 443"));
        assert!(output.contains("CidrIp  proposed: 192.0.2.0/24"));
        assert!(!output.contains("private text"));
    }

    #[test]
    fn the_largest_worker_is_a_setting_that_an_older_release_does_not_have() {
        let settings = Settings {
            largest_worker_gb: Some("256".into()),
            ..Settings::default()
        };
        let has = BTreeMap::from([("MaxWorkers".to_owned(), "4".to_owned())]);
        let of = |template: &[&str], settings: &Settings| {
            let template: Vec<String> = template.iter().map(|p| (*p).to_owned()).collect();
            parameters(&template, Some(&has), settings, None, None, true)
        };
        let p = of(&["MaxWorkers", LARGEST], &settings).unwrap();
        assert_eq!(p[LARGEST], Value::Set("256".into()));
        // An install from before it gets the setup's own.
        let p = of(&["MaxWorkers", LARGEST], &Settings::default()).unwrap();
        assert!(!p.contains_key(LARGEST));
        let e = of(&["MaxWorkers"], &settings).unwrap_err().to_string();
        assert!(e.contains("--largest-worker-gb"), "{e}");
    }

    #[test]
    fn preview_only_shows_safe_values() {
        assert_eq!(
            detail(
                "InstanceType",
                Some("t3.medium"),
                Some("t3.large"),
                Some("ServerSize")
            ),
            "InstanceType  t3.medium → t3.large  ← ServerSize"
        );
        for name in ["UserData", "Password", "Tags", "PolicyDocument", "FromPort"] {
            assert!(!detail(name, Some("secret"), Some("secret"), None).contains("secret"));
        }
        assert!(detail("Targets", None, None, Some("Server")).contains("← Server"));
    }

    #[test]
    fn upgrade_shows_what_changes_before_changing_anything() {
        let here = Install {
            api: "https://elrio.example.com",
            stack: "Elrio",
            region: "eu-west-1",
        };
        let p = preview(
            &here,
            Some("0.1.230"),
            "0.1.234",
            &["RNASEQ-14".to_owned(), "SAREK-3".to_owned()],
            None,
            Effect::of(None, None),
        );
        assert_eq!(
            p,
            "Upgrade https://elrio.example.com (called Elrio in AWS, in eu-west-1):
  elrio 0.1.230 → 0.1.234
  The setup in AWS stays as it is.
  The server machine stays; its pages are away for about 10 seconds.
  2 runs are in progress (RNASEQ-14, SAREK-3): they finish on 0.1.230.
"
        );
        let none = preview(&here, None, "0.1.234", &[], None, Effect::of(None, None));
        assert!(
            none.contains("the version its last deploy installed → 0.1.234"),
            "{none}"
        );
        assert!(none.contains("No runs are in progress."), "{none}");
        // The takeover of our test install: AWS's 16 changes,
        // said as what each thing is and why it changes.
        let setup = [
            change(
                "AddressHttp2030113732",
                "AWS::EC2::SecurityGroupIngress",
                "Add",
                "",
            ),
            change(
                "AddressHttps2030113732",
                "AWS::EC2::SecurityGroupIngress",
                "Add",
                "",
            ),
            modify(
                "AddressLb3E690BF7",
                "AWS::ElasticLoadBalancingV2::LoadBalancer",
                "False",
                &["SecurityGroups"],
            ),
            modify(
                "AddressLbHttpsServeGroupC2701447",
                "AWS::ElasticLoadBalancingV2::TargetGroup",
                "False",
                &["Targets"],
            ),
            modify(
                "AddressRecordE4B0FC4A",
                "AWS::Route53::RecordSet",
                "False",
                &[],
            ),
            modify(
                "AddressSg44A37AB4",
                "AWS::EC2::SecurityGroup",
                "False",
                &["SecurityGroupIngress"],
            ),
            modify(
                "AddressSgtoElrioServeSgC0E2375B8080C6F77F6A",
                "AWS::EC2::SecurityGroupEgress",
                "Conditional",
                &[],
            ),
            change("CDKMetadata", "AWS::CDK::Metadata", "Remove", ""),
            modify(
                "MachineRole7E10B2C3",
                "AWS::IAM::Role",
                "True",
                &["PermissionsBoundary", "RoleName"],
            ),
            modify(
                "MachineRoleDefaultPolicyFF0C7676",
                "AWS::IAM::Policy",
                "False",
                &[],
            ),
            change(
                "Orchestrator6EF1216F80b1051359e0a835",
                "AWS::EC2::Instance",
                "Add",
                "",
            ),
            change(
                "Orchestrator6EF1216Fd9e50038146cdc71",
                "AWS::EC2::Instance",
                "Remove",
                "",
            ),
            modify(
                "OrchestratorInstanceProfile81CC666C",
                "AWS::IAM::InstanceProfile",
                "False",
                &[],
            ),
            modify(
                "ServeSgfromElrioAddressSgF9F3DEA3808076F6A633",
                "AWS::EC2::SecurityGroupIngress",
                "Conditional",
                &[],
            ),
            modify(
                "WorkerTemplateC9B2C0C1",
                "AWS::EC2::LaunchTemplate",
                "False",
                &["LaunchTemplateData"],
            ),
            modify(
                "WorkerTemplateProfile81702F72",
                "AWS::IAM::InstanceProfile",
                "False",
                &[],
            ),
        ];
        let p = preview(
            &here,
            Some("0.1.327"),
            "0.1.333",
            &[],
            Some(&setup),
            Effect::of(Some(&setup), None),
        );
        assert!(
            p.contains("AWS resource changes (15)   [!] Replace 1   [+] Add 3   [-] Remove 1   [~] Update (may replace) 2   [~] Update in place 8"),
            "{p}"
        );
        assert!(!p.contains("CDKMetadata"));
        for c in setup.iter().filter(|c| c.id != "CDKMetadata") {
            assert!(p.contains(&format!("{}  {}", c.kind, c.id)), "{p}");
        }
        assert!(p.contains("[!] Replace  AWS::IAM::Role"), "{p}");
        assert!(p.contains("[+] Add  AWS::EC2::Instance"), "{p}");
        assert!(p.contains("[-] Remove  AWS::EC2::Instance"), "{p}");
        assert!(
            p.contains("[~] Update (may replace)  AWS::EC2::SecurityGroupIngress"),
            "{p}"
        );
        assert!(p.contains("[review access]"));
        assert!(p.contains("The server machine is replaced."));
        let possible = [modify("Server", SERVER, "Conditional", &["InstanceType"])];
        let maybe = preview(
            &here,
            Some("1"),
            "2",
            &[],
            Some(&possible),
            Effect::of(Some(&possible), None),
        );
        assert!(maybe.contains("AWS may replace the server machine"));
        assert!(!maybe.contains("The server machine is replaced"));
        // Runs in progress wait when the server machine is replaced.
        let p = preview(
            &here,
            Some("0.1.327"),
            "0.1.333",
            &["RNASEQ-14".to_owned()],
            Some(&setup),
            Effect::of(Some(&setup), None),
        );
        assert!(
            p.contains(
                "1 run is in progress (RNASEQ-14): the upgrade waits for it to finish first."
            ),
            "{p}"
        );
    }

    #[test]
    fn a_change_to_the_setup_says_each_part_as_it_is_done_in_words() {
        // The events of the takeover of our test install.
        let events = [
            (
                "AddressSg44A37AB4",
                "AWS::EC2::SecurityGroup",
                "UPDATE_COMPLETE",
            ),
            (
                "AddressHttps2030113732",
                "AWS::EC2::SecurityGroupIngress",
                "CREATE_COMPLETE",
            ),
            (
                "AddressHttp2030113732",
                "AWS::EC2::SecurityGroupIngress",
                "CREATE_COMPLETE",
            ),
            ("MachineRole7E10B2C3", "AWS::IAM::Role", "UPDATE_COMPLETE"),
            (
                "WorkerTemplateProfile81702F72",
                "AWS::IAM::InstanceProfile",
                "UPDATE_COMPLETE",
            ),
            (
                "OrchestratorInstanceProfile81CC666C",
                "AWS::IAM::InstanceProfile",
                "UPDATE_COMPLETE",
            ),
            (
                "MachineRoleDefaultPolicyFF0C7676",
                "AWS::IAM::Policy",
                "UPDATE_COMPLETE",
            ),
            (
                "WorkerTemplateC9B2C0C1",
                "AWS::EC2::LaunchTemplate",
                "UPDATE_COMPLETE",
            ),
            (
                "Orchestrator6EF1216F80b1051359e0a835",
                "AWS::EC2::Instance",
                "CREATE_COMPLETE",
            ),
            (
                "AddressLbHttpsServeGroupC2701447",
                "AWS::ElasticLoadBalancingV2::TargetGroup",
                "UPDATE_COMPLETE",
            ),
            ("CDKMetadata", "AWS::CDK::Metadata", "DELETE_COMPLETE"),
            (
                "Orchestrator6EF1216Fd9e50038146cdc71",
                "AWS::EC2::Instance",
                "DELETE_COMPLETE",
            ),
            ("MachineRole7E10B2C3", "AWS::IAM::Role", "DELETE_COMPLETE"),
            ("Elrio", "AWS::CloudFormation::Stack", "UPDATE_COMPLETE"),
        ];
        let mut progress = Progress::new("Elrio");
        let lines: Vec<String> = events
            .iter()
            .filter_map(|(id, kind, status)| progress.line(id, kind, status, None))
            .collect();
        assert_eq!(
            lines,
            [
                "  the public address's firewall: changed",
                "  the public address's firewall: added to",
                "  the machines' role: changed",
                "  the template workers start from: changed",
                "  the server machine: made",
                "  the public address's load balancer: changed",
                "  the server machine: the old one is removed",
                "  the machines' role: the old one is removed",
            ]
        );
        // A failure is always said, with AWS's name for the part and why.
        let mut progress = Progress::new("Elrio");
        assert_eq!(
            progress
                .line(
                    "Db5D02A0A9",
                    "AWS::RDS::DBInstance",
                    "UPDATE_FAILED",
                    Some("Resource handler returned message: invalid"),
                )
                .as_deref(),
            Some(
                "  the database: could not be changed (Db5D02A0A9): Resource handler returned message: invalid"
            )
        );
    }

    #[test]
    fn upgrade_refuses_a_change_that_replaces_the_data() {
        let changes = [
            change("Db5D02A0A9", "AWS::RDS::DBInstance", "Modify", "True"),
            change("Store1D2A845B", "AWS::S3::Bucket", "Modify", "False"),
            change(
                "Users0A0EEA89",
                "AWS::Cognito::UserPool",
                "Modify",
                "Conditional",
            ),
            change("FirstAdmin", "AWS::Cognito::UserPoolUser", "Remove", ""),
            change(
                "VpcpublicSubnet1Subnet2BB74ED7",
                "AWS::EC2::Subnet",
                "Modify",
                "True",
            ),
            change(
                "Orchestrator6EF1216Fd9e5",
                "AWS::EC2::Instance",
                "Remove",
                "",
            ),
            change("MachineRole7E10B2C3", "AWS::IAM::Role", "Modify", "True"),
        ];
        let why = refusals(&changes);
        assert_eq!(
            why,
            [
                "Db5D02A0A9 (AWS::RDS::DBInstance) would be replaced",
                "Users0A0EEA89 (AWS::Cognito::UserPool) would be replaced",
                "FirstAdmin (AWS::Cognito::UserPoolUser) would be removed",
                "VpcpublicSubnet1Subnet2BB74ED7 (AWS::EC2::Subnet) would be replaced",
            ]
        );
        // Changing the bucket in place, or replacing machines and roles, is fine.
        assert!(refusals(&changes[5..]).is_empty());
        assert!(refusals(&changes[1..2]).is_empty());
    }

    #[test]
    fn upgrade_waits_for_runs_when_the_server_machine_must_be_replaced() {
        let new_server = [
            change("Orchestrator6EF1216Fa47e", "AWS::EC2::Instance", "Add", ""),
            change(
                "Orchestrator6EF1216Fd9e5",
                "AWS::EC2::Instance",
                "Remove",
                "",
            ),
        ];
        let same_server = [change(
            "WorkerTemplateC9B2C0C1",
            "AWS::EC2::LaunchTemplate",
            "Modify",
            "False",
        )];
        assert!(replaces_server(&new_server));
        assert!(!replaces_server(&same_server));
        let effect = |changes: &[Change]| Effect::of(Some(changes), None);
        assert!(effect(&new_server).waits_on(&Machine::NotLooked));
        assert!(effect(&new_server).waits_on(&Machine::Seen(Vec::new())));
        // With the server machine staying, runs carry on through the upgrade.
        assert!(!effect(&same_server).waits_on(&Machine::NotLooked));
        assert!(!effect(&new_server).waits_on(&Machine::Unseen));
    }

    /// A template whose bucket keeps deleted files, or does not.
    fn bucket_template(keeps: bool) -> Vec<u8> {
        let versioning = if keeps {
            serde_json::json!({ "Status": "Enabled" })
        } else {
            serde_json::Value::Null
        };
        serde_json::json!({ "Resources": { "Store1D2A845B": {
            "Type": "AWS::S3::Bucket",
            "Properties": { "VersioningConfiguration": versioning },
        } } })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn upgrade_waits_for_runs_when_the_bucket_starts_keeping_deleted_files() {
        let changes = [
            modify(
                "Store1D2A845B",
                "AWS::S3::Bucket",
                "False",
                &["VersioningConfiguration", "LifecycleConfiguration"],
            ),
            modify(
                "Db5D02A0A9",
                "AWS::RDS::DBInstance",
                "False",
                &["DeletionProtection"],
            ),
        ];
        assert!(refusals(&changes).is_empty(), "changed in place");
        let effect = Effect::of(Some(&changes), Some(&bucket_template(true)));
        assert!(!effect.new_server);
        assert!(effect.waits_on(&Machine::NotLooked));
        // The machine stays, so its runs start again however the change ended.
        assert!(effect.lets_runs_start(&Ok(())));
        assert!(effect.lets_runs_start(&Err(anyhow!("no"))));
        let new_server = Effect {
            new_server: true,
            ..effect
        };
        assert!(!new_server.lets_runs_start(&Ok(())));
        assert!(new_server.lets_runs_start(&Err(anyhow!("no"))));
        let unknown = Err(anyhow!(StillChanging(String::new())));
        assert!(!new_server.lets_runs_start(&unknown));

        let here = Install {
            api: "https://elrio.example.com",
            stack: "Elrio",
            region: "eu-west-1",
        };
        let run = ["RNASEQ-14".to_owned()];
        let p = preview(&here, Some("0.3.0"), "0.4.0", &run, Some(&changes), effect);
        let want = "\
Upgrade https://elrio.example.com (called Elrio in AWS, in eu-west-1):
  elrio 0.3.0 → 0.4.0
  AWS resource changes (2)   [~] Update in place 2
    [~] Update in place  AWS::S3::Bucket  Store1D2A845B
        VersioningConfiguration  (values hidden or unavailable)
        LifecycleConfiguration  (values hidden or unavailable)
    [~] Update in place  AWS::RDS::DBInstance  Db5D02A0A9
        DeletionProtection  (values hidden or unavailable)
  Stays as it is: people's accounts and the network.
  The bucket starts keeping deleted and replaced files. AWS needs 15 minutes for
  that, this once, and runs started until the upgrade is done wait.
  The server machine stays; its pages are away for about 10 seconds.
  1 run is in progress (RNASEQ-14): the upgrade waits for it to finish first.
";
        assert_eq!(p, want);

        // Going back to a release that does not keep them, or changing only
        // for how long, needs no wait. Nor does any later upgrade.
        assert!(!Effect::of(Some(&changes), Some(&bucket_template(false))).keeps_files);
        let days = [modify(
            "Store1D2A845B",
            "AWS::S3::Bucket",
            "False",
            &["LifecycleConfiguration"],
        )];
        assert!(!Effect::of(Some(&days), Some(&bucket_template(true))).keeps_files);
        assert!(!Effect::of(Some(&changes[1..]), Some(&bucket_template(true))).keeps_files);
        assert!(!Effect::of(None, Some(&bucket_template(true))).keeps_files);
    }

    /// Runs `until_no_runs` over these answers, and says how many it took.
    async fn answers_needed(answers: &[Option<&[&str]>]) -> Result<usize> {
        let mut asked = 0;
        until_no_runs(
            async || {
                let a = answers.get(asked).copied().expect("asked too often");
                asked += 1;
                a.map(|runs| runs.iter().map(|r| (*r).to_owned()).collect())
                    .ok_or_else(|| anyhow!("no answer"))
            },
            Duration::ZERO,
            Duration::ZERO,
        )
        .await?;
        Ok(asked)
    }

    #[tokio::test]
    async fn a_run_started_while_an_upgrade_waits_is_waited_for_too() {
        // SAREK-3 starts while RNASEQ-14 is waited for, and RNASEQ-15 just
        // as nothing seems left.
        let answers: [Option<&[&str]>; 7] = [
            Some(&["RNASEQ-14"]),
            Some(&["RNASEQ-14", "SAREK-3"]),
            Some(&["SAREK-3"]),
            Some(&[]),
            Some(&["RNASEQ-15"]),
            Some(&[]),
            Some(&[]),
        ];
        assert_eq!(answers_needed(&answers).await.unwrap(), 7);
    }

    #[tokio::test]
    async fn an_upgrade_never_takes_no_answer_for_no_runs() {
        let answers: [Option<&[&str]>; 5] = [Some(&[]), None, Some(&[]), None, None];
        let mut all = answers.to_vec();
        all.extend([Some(&[] as &[&str]), Some(&[])]);
        assert_eq!(answers_needed(&all).await.unwrap(), 7);
        assert!(answers_needed(&[None; 10]).await.is_err());
    }

    #[test]
    fn a_changed_setting_is_applied_to_the_server_machine_that_stays() {
        let tags = [modify("Orchestrator6E", SERVER, "False", &["Tags"])];
        assert!(changes_settings(&tags) && !replaces_server(&tags));
        let here = Install {
            api: "https://elrio.example.com",
            stack: "Elrio",
            region: "eu-west-1",
        };
        let p = preview(
            &here,
            Some("0.1.9"),
            "0.1.9",
            &["RNASEQ-14".to_owned()],
            Some(&tags),
            Effect::of(Some(&tags), None),
        );
        assert!(p.contains("Tags"), "{p}");
        assert!(p.contains("The server machine stays"), "{p}");
        assert!(p.contains("it finishes on 0.1.9"), "{p}");
        // A new machine reads them as it starts.
        assert!(!changes_settings(&[change("O", SERVER, "Add", "")]));
        // The machine reads them before its server starts again.
        let script = restart_script("bucket", "0.1.9", "eu-west-1");
        let at = |what: &str| script.iter().position(|l| l.contains(what)).unwrap();
        assert!(at("elrio-settings") < at("systemctl restart"));
    }

    #[test]
    fn a_repair_sees_whether_the_server_answers_and_which_runs_are_going() {
        // The script itself, with the machine's commands replaced.
        let dir = tempfile::tempdir().unwrap();
        let put = |name: &str, says: &str| {
            use std::os::unix::fs::PermissionsExt;
            let f = dir.path().join(name);
            std::fs::write(&f, format!("#!/bin/sh\ncat <<'EOF'\n{says}\nEOF\n")).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let look = |code: &str| {
            put("curl", code);
            let path = format!("{}:/usr/bin:/bin", dir.path().display());
            let out = std::process::Command::new("bash")
                .args(["-c", LOOK])
                .env("PATH", path)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            looked(&String::from_utf8(out.stdout).unwrap())
        };
        put(
            "ps",
            "/usr/local/bin/elrio --store /var/lib/elrio-serve serve --listen 0.0.0.0:8080\n\
             /usr/local/bin/elrio --store /var/lib/elrio run /x/lock.json --lockfile --json --run-id 01RUN --workers\n\
             elrio run --workers rnaseq\n\
             /usr/local/bin/elrio --store /var/lib/elrio --json runs take-over 01TAKEN\n\
             elrio runs take-over -j 8 RNASEQ-14\n\
             elrio --json runs --limit 5\n\
             bash -c elrio run something",
        );
        let l = look("000");
        assert!(!l.answers);
        let unnamed = "a run started on the machine";
        assert_eq!(l.runs, ["01RUN", unnamed, "01TAKEN", unnamed]);
        // Not even a refusal is silence; an error of its own is.
        assert!(look("401").answers);
        assert!(!look("503").answers);
        put("ps", "/sbin/init");
        assert_eq!(look("000"), Look::default());
    }

    #[test]
    fn a_repair_says_what_it_goes_by_and_what_it_may_end() {
        let seen = repair_words(&Machine::Seen(Vec::new()), true);
        assert!(seen.contains("your rights in AWS alone"), "{seen}");
        assert!(!seen.contains("ends"), "{seen}");
        let unseen = repair_words(&Machine::Unseen, true);
        assert!(
            unseen.contains("a run still going there ends when it"),
            "{unseen}"
        );
        assert!(repair_words(&Machine::Unseen, false).contains("EC2 console"));
    }

    #[test]
    fn upgrade_keeps_every_setting_it_is_not_told_to_change() {
        let current: BTreeMap<String, String> = [
            ("AlertEmail", "alerts@example.com"),
            ("AdminEmail", "admin@example.com"),
            ("AdminName", "Admin"),
            ("PublicAddress", "elrio.example.com"),
            ("ZoneId", "Z1"),
            ("AllowFrom", "203.0.113.7/32"),
            ("Running", "true"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into_iter()
        .collect();
        let settings = Settings {
            allow_from: Some("203.0.113.7, 198.51.100.0/24".to_owned()),
            ..Settings::default()
        };
        let p = parameters(&names(), Some(&current), &settings, None, None, true).unwrap();
        assert_eq!(
            p["AllowFrom"],
            Value::Set("203.0.113.7/32,198.51.100.0/24".to_owned())
        );
        for k in [
            "AlertEmail",
            "AdminEmail",
            "AdminName",
            "PublicAddress",
            "ZoneId",
        ] {
            assert_eq!(p[k], Value::Keep, "{k}");
        }
        assert_eq!(p["Running"], Value::Set("true".to_owned()));
        // Settings it has never had take the template's defaults.
        assert!(!p.contains_key("MaxWorkers"));
        // An install made before the settings were parameters needs the
        // required ones once.
        let err = parameters(
            &names(),
            Some(&BTreeMap::new()),
            &Settings::default(),
            None,
            None,
            true,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("--alert-email, --admin-email, --admin-name"),
            "{err}"
        );
        // A new address comes with its zone, and needs the addresses allowed.
        let moved = Settings {
            address: Some("https://elrio.example.org/".to_owned()),
            ..Settings::default()
        };
        let p = parameters(&names(), Some(&current), &moved, Some("Z2"), None, true).unwrap();
        assert_eq!(
            p["PublicAddress"],
            Value::Set("elrio.example.org".to_owned())
        );
        assert_eq!(p["ZoneId"], Value::Set("Z2".to_owned()));
        assert_eq!(p["AllowFrom"], Value::Keep);
        let fresh = Settings {
            alert_email: Some("a@example.com".to_owned()),
            admin_email: Some("b@example.com".to_owned()),
            admin_name: Some("B".to_owned()),
            address: Some("elrio.example.org".to_owned()),
            ..Settings::default()
        };
        let err = parameters(&names(), None, &fresh, Some("Z2"), None, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--allow-from"), "{err}");
    }

    #[test]
    fn your_own_buckets_are_given_by_name_and_the_preview_says_what_that_opens() {
        let with = |list: &str| {
            let settings = Settings {
                data_buckets: Some(list.to_owned()),
                ..Settings::default()
            };
            check_data_buckets(Some(list), &names(), Some("elrio-store1"))?;
            let current = BTreeMap::from(
                ["AlertEmail", "AdminEmail", "AdminName"].map(|k| (k.to_owned(), "x".to_owned())),
            );
            parameters(&names(), Some(&current), &settings, None, None, true)
        };
        let p = with("s3://lab-data/, raw-data").unwrap();
        assert_eq!(p["DataBuckets"], Value::Set("lab-data,raw-data".to_owned()));
        let words = data_buckets_words(None, &p).unwrap();
        assert!(words.contains("lab-data, raw-data"), "{words}");
        assert!(words.contains("AWS admin"), "{words}");
        // The same list again changes nothing.
        assert_eq!(data_buckets_words(Some("lab-data,raw-data"), &p), None);
        let none = with("").unwrap();
        let words = data_buckets_words(Some("lab-data"), &none).unwrap();
        assert!(words.contains("can no longer read lab-data"), "{words}");
        // A star would open every bucket of the account, and everyone's
        // results are in elrio's own.
        for bad in ["*", "lab-*", "s3://lab-data/client-a/", "elrio-store1"] {
            assert!(with(bad).is_err(), "{bad}");
        }
        // An older release would leave the setting out without a word.
        let older: Vec<String> = names().into_iter().filter(|n| n != "DataBuckets").collect();
        assert!(check_data_buckets(Some("lab-data"), &older, None).is_err());
        assert!(check_data_buckets(None, &older, None).is_ok());
    }

    #[test]
    fn an_install_opens_to_anywhere_only_by_that_word_and_with_sign_ins_checked() {
        let with = |allow: &str| {
            let settings = Settings {
                alert_email: Some("a@example.com".to_owned()),
                admin_email: Some("b@example.com".to_owned()),
                admin_name: Some("B".to_owned()),
                address: Some("elrio.example.com".to_owned()),
                allow_from: Some(allow.to_owned()),
                ..Settings::default()
            };
            parameters(&names(), None, &settings, Some("Z1"), None, false)
        };
        let p = with("anywhere").unwrap();
        assert_eq!(p["AllowFrom"], Value::Set("0.0.0.0/0".to_owned()));
        // The template's condition is this one value: anything wider than a
        // list, but not it, would be open with no check.
        for wide in [
            "0.0.0.0/0,203.0.113.7",
            "0.0.0.0/1,128.0.0.0/1",
            "anywhere,203.0.113.7",
            "203.0.113.7,Anywhere",
            "203.0.113.7,0.0.0.0/7",
        ] {
            let err = with(wide).unwrap_err().to_string();
            assert!(err.contains("--allow-from anywhere"), "{wide}: {err}");
        }
        assert_eq!(with("Anywhere").unwrap()["AllowFrom"], p["AllowFrom"]);
        let checks = br#"{"Conditions": {"Anywhere": {}}}"#;
        let older = br#"{"Conditions": {}}"#;
        assert!(open_to_anywhere(checks, &p, None).unwrap());
        let err = open_to_anywhere(older, &p, None).unwrap_err().to_string();
        assert!(err.contains("can't check sign-ins"), "{err}");
        assert!(!open_to_anywhere(older, &with("203.0.113.7").unwrap(), None).unwrap());
        // Going back to an older release keeps the setting, and is refused.
        let open: BTreeMap<String, String> = [
            ("AllowFrom", ANYWHERE),
            ("PublicAddress", "elrio.example.com"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
        let keep = BTreeMap::from([("AllowFrom".to_owned(), Value::Keep)]);
        assert!(open_to_anywhere(older, &keep, Some(&open)).is_err());

        let text = up_preview(&UpPlan::Create, "Elrio", "us-east-1", "0.5.0", &p);
        assert!(text.contains("with an authenticator app"), "{text}");
        assert!(
            anywhere_words(false, true)
                .unwrap()
                .contains("authenticator")
        );
        assert_eq!(anywhere_words(true, true), None);
    }

    /// What the load balancer answers when it has nobody's sign-in.
    async fn refuses_at_the_front() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(|| async {
            (
                axum::http::StatusCode::UNAUTHORIZED,
                "<html>401 Authorization Required</html>",
            )
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        address
    }

    #[tokio::test]
    async fn a_sign_in_that_aws_asks_for_is_told_from_elrios_own() {
        let api = refuses_at_the_front().await;
        // After an upgrade that opened it: the new version can't be seen.
        let answered = wait_for(&api, "0.5.0", Duration::ZERO).await.unwrap();
        assert_eq!(answered, Answered::SignIn);
        let err = admin_or_silent(&api, false).await.unwrap_err().to_string();
        assert!(err.contains(&format!("elrio login {api}")), "{err}");
        // A server that is broken behind it can still be repaired: whether it
        // is, its own machine says.
        assert!(!admin_or_silent(&api, true).await.unwrap());
        assert!(!from_the_front(
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"error":"sign in first"}"#
        ));
    }

    #[test]
    fn taking_over_an_install_keeps_the_zones_its_network_is_in() {
        // Our test install, made with scripts/deploy.sh, names its zones;
        // "the region's first zones" would make AWS replace its subnets, and
        // the database in them.
        let old = r#"{"Resources": {
            "VpcpublicSubnet2SubnetE34B022A": {"Type": "AWS::EC2::Subnet", "Properties": {"AvailabilityZone": "eu-west-1b"}},
            "VpcpublicSubnet1Subnet2BB74ED7": {"Type": "AWS::EC2::Subnet", "Properties": {"AvailabilityZone": "eu-west-1a"}},
            "Store1D2A845B": {"Type": "AWS::S3::Bucket", "Properties": {}}
        }}"#;
        assert_eq!(
            zones_named(old.as_bytes()).as_deref(),
            Some("eu-west-1a,eu-west-1b")
        );
        // A template that leaves the zones to the region names none.
        let new = r#"{"Resources": {
            "VpcpublicSubnet1Subnet2BB74ED7": {"Type": "AWS::EC2::Subnet", "Properties": {"AvailabilityZone": {"Fn::Select": [0, {"Fn::GetAZs": ""}]}}}
        }}"#;
        assert_eq!(zones_named(new.as_bytes()), None);
        let settings = Settings {
            alert_email: Some("a@example.com".to_owned()),
            admin_email: Some("b@example.com".to_owned()),
            admin_name: Some("B".to_owned()),
            ..Settings::default()
        };
        let none = BTreeMap::new();
        let p = parameters(
            &names(),
            Some(&none),
            &settings,
            None,
            Some("eu-west-1a,eu-west-1b"),
            true,
        )
        .unwrap();
        assert_eq!(p["Zones"], Value::Set("eu-west-1a,eu-west-1b".to_owned()));
        // Once it has them, every later upgrade keeps them.
        let kept: BTreeMap<String, String> = [("Zones", "eu-west-1a,eu-west-1b")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into_iter()
            .collect();
        let p = parameters(&names(), Some(&kept), &settings, None, None, true).unwrap();
        assert_eq!(p["Zones"], Value::Keep);
        // A new install leaves them to the region.
        let p = parameters(&names(), None, &settings, None, None, false).unwrap();
        assert!(!p.contains_key("Zones"));
    }

    #[test]
    fn cloud_up_shows_what_it_creates_and_its_cost_before_creating_anything() {
        let settings = Settings {
            alert_email: Some("alerts@example.com".to_owned()),
            admin_email: Some("admin@example.com".to_owned()),
            admin_name: Some("Admin".to_owned()),
            address: Some("elrio.example.com".to_owned()),
            allow_from: Some("203.0.113.7".to_owned()),
            ..Settings::default()
        };
        let p = parameters(&names(), None, &settings, Some("Z1"), None, false).unwrap();
        assert_eq!(
            p["Running"],
            Value::Set("false".to_owned()),
            "machines come second"
        );
        let text = up_preview(&UpPlan::Create, "elrio-lab", "us-east-1", "0.1.400", &p);
        for want in [
            "Set up elrio 0.1.400 as the install elrio-lab in us-east-1",
            "https://elrio.example.com, reached only from 203.0.113.7/32",
            "admin@example.com, gets an email with a first password",
            "Budget alerts at $50 a month go to alerts@example.com",
            "the database             about $12 a month",
            "each worker              about $0.25 an hour while it runs",
            "at most 4, of up to 128 GB each",
        ] {
            assert!(text.contains(want), "{want:?} in\n{text}");
        }
        let err = parameters(&names(), None, &Settings::default(), None, None, false).unwrap_err();
        assert!(err.to_string().contains("--alert-email"), "{err}");
        assert!(check_name("elrio-lab").is_ok());
        assert!(check_name("Elrio").is_ok());
        assert!(check_name("lab").is_err());
        assert!(check_name("elrio lab").is_err());
    }

    #[test]
    fn cloud_up_brings_back_an_install_from_its_kept_data() {
        let down = Stack {
            status: "UPDATE_COMPLETE".to_owned(),
            params: [("Running".to_owned(), "false".to_owned())].into(),
            ..Stack::default()
        };
        assert_eq!(up_plan(None), UpPlan::Create);
        assert_eq!(up_plan(Some(&down)), UpPlan::BringBack);
        let up = Stack {
            params: [("Running".to_owned(), "true".to_owned())].into(),
            ..down.clone()
        };
        assert_eq!(up_plan(Some(&up)), UpPlan::AlreadyUp);
        // An install from before the settings: running.
        assert_eq!(up_plan(Some(&Stack::default())), UpPlan::AlreadyUp);
        let failed = Stack {
            status: "ROLLBACK_COMPLETE".to_owned(),
            ..down.clone()
        };
        assert!(matches!(up_plan(Some(&failed)), UpPlan::Broken(_)));
        // Bringing it back keeps every setting, and starts the machines.
        let current: BTreeMap<String, String> = [
            ("AlertEmail", "alerts@example.com"),
            ("AdminEmail", "admin@example.com"),
            ("AdminName", "Admin"),
            ("Running", "false"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into_iter()
        .collect();
        let p = parameters(
            &names(),
            Some(&current),
            &Settings::default(),
            None,
            None,
            true,
        )
        .unwrap();
        assert_eq!(p["AlertEmail"], Value::Keep);
        assert_eq!(p["Running"], Value::Set("true".to_owned()));
        let text = up_preview(&UpPlan::BringBack, "Elrio", "eu-west-1", "0.1.400", &p);
        assert!(
            text.contains("Its bucket, database and accounts are there"),
            "{text}"
        );
        let gone = down_preview("Elrio", Some("https://elrio.example.com"));
        assert!(gone.contains("Stays: the bucket"), "{gone}");
        assert!(gone.contains("the load balancer"), "{gone}");
    }

    /// AWS's answers for a change to the setup, from this machine:
    /// `answer(action, n)` is the body for the nth request of an action, or
    /// none to drop the connection. Also every action asked for.
    async fn fake_aws(
        answer: impl Fn(&str, usize) -> Option<String> + Send + 'static,
    ) -> (Aws, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        fake_aws_request(move |action, n, _| answer(action, n)).await
    }

    async fn fake_aws_request(
        answer: impl Fn(&str, usize, &str) -> Option<String> + Send + 'static,
    ) -> (Aws, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let all = asked.clone();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let mut s = s.unwrap();
                s.set_read_timeout(Some(Duration::from_millis(500)))
                    .unwrap();
                let (mut text, mut buf) = (String::new(), [0; 65536]);
                let action = loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    text.push_str(&String::from_utf8_lossy(&buf[..n]));
                    // CloudFormation names it in the body, SSM in a header.
                    let after = |mark: &str, end: char| {
                        let rest = text.split_once(mark)?.1;
                        Some(rest.split_once(end)?.0.trim().to_owned())
                    };
                    // S3 has only the address. The whole body is read, or the
                    // connection breaks off before the answer arrives.
                    if text.starts_with("PUT ") || text.starts_with("POST ") {
                        let length = text.to_lowercase();
                        let whole = text.split_once("\r\n\r\n").is_some_and(|(_, body)| {
                            let n = length
                                .split_once("\r\ncontent-length:")
                                .and_then(|(_, r)| r.split_once("\r\n")?.0.trim().parse().ok());
                            body.len() >= n.unwrap_or(0)
                        });
                        if !whole && n > 0 {
                            continue;
                        }
                    }
                    if text.starts_with("PUT ") {
                        let put = if text.contains("?versioning") {
                            "PutBucketVersioning"
                        } else {
                            "PutObject"
                        };
                        break put.to_owned();
                    }
                    if let Some(a) = after("AmazonSSM.", '\n').or_else(|| after("Action=", '&')) {
                        break a;
                    }
                    if n == 0 {
                        break String::new();
                    }
                };
                let n = {
                    let mut all = all.lock().unwrap();
                    all.push(action.clone());
                    all.iter().filter(|a| **a == action).count()
                };
                if let Some(body) = answer(&action, n, &text) {
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        });
        let conf = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new("eu-west-1"))
            .credentials_provider(aws_sdk_ssm::config::Credentials::new(
                "test", "test", None, None, "test",
            ))
            .endpoint_url(url)
            .load()
            .await;
        let aws = Aws {
            conf,
            role_arn: "arn:aws:iam::1:role/elrio-install".to_owned(),
            region: "eu-west-1".to_owned(),
        };
        (aws, asked)
    }

    fn says(action: &str, result: &str) -> Option<String> {
        Some(format!(
            "<{action}Response xmlns=\"http://cloudformation.amazonaws.com/doc/2010-05-15/\"><{action}Result>{result}</{action}Result></{action}Response>"
        ))
    }

    fn stack_is(status: &str) -> Option<String> {
        says(
            "DescribeStacks",
            &format!(
                "<Stacks><member><StackName>Elrio</StackName><CreationTime>2026-01-01T00:00:00Z</CreationTime><StackStatus>{status}</StackStatus></member></Stacks>"
            ),
        )
    }

    async fn upgrade_from_0_1(aws: &Aws) -> Result<()> {
        let setup = Setup {
            version_parameter: "/elrio/version".to_owned(),
            ..Setup::default()
        };
        aws.change_setup("Elrio", &setup, "arn:change", Some("0.1.0"))
            .await
    }

    /// AWS's answers to the steps before a change to the setup.
    fn steps_before_the_change(action: &str, _: usize) -> Option<String> {
        Some(
            match action {
                "SendCommand" => "{\"Command\":{\"CommandId\":\"c\"}}",
                "GetCommandInvocation" => "{\"Status\":\"Success\"}",
                "PutParameter" => "{\"Version\":2}",
                _ => "",
            }
            .to_owned(),
        )
    }

    fn a_release() -> (Setup, Files) {
        let setup = Setup {
            bucket: "elrio-store".to_owned(),
            version_parameter: "/elrio/version".to_owned(),
            ..Setup::default()
        };
        let files = Files {
            program: b"program".to_vec(),
            pool: b"pool".to_vec(),
            template: None,
        };
        (setup, files)
    }

    const QUICK: Waits = Waits {
        bucket: Duration::from_secs(1),
        every: Duration::from_millis(10),
        apart: Duration::from_millis(10),
    };

    #[tokio::test]
    async fn the_bucket_has_time_to_get_ready_before_the_release_is_copied_to_it() {
        let (setup, files) = a_release();
        let release = ["PutObject", "PutObject", "PutParameter"];
        for keeps_files in [true, false] {
            let effect = Effect {
                new_server: false,
                keeps_files,
            };
            let (aws, asked) = fake_aws(steps_before_the_change).await;
            let started = Instant::now();
            let no_runs = async || Ok(Vec::new());
            aws.before_the_change(&setup, "0.4.0", &files, effect, None, no_runs, QUICK)
                .await
                .unwrap();
            let asked = asked.lock().unwrap();
            if keeps_files {
                assert!(started.elapsed() >= QUICK.bucket);
                assert_eq!(asked[0], "PutBucketVersioning", "{asked:?}");
                assert_eq!(asked[1..], release, "{asked:?}");
            } else {
                assert_eq!(asked[..], release, "{asked:?}");
            }
        }
        // Nothing goes on if the bucket cannot keep them.
        let effect = Effect {
            new_server: false,
            keeps_files: true,
        };
        let (aws, asked) = fake_aws(|_, _| None).await;
        let no_runs = async || Ok(Vec::new());
        let e = aws
            .before_the_change(&setup, "0.4.0", &files, effect, None, no_runs, QUICK)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("elrio-store"), "{e:#}");
        assert!(!asked.lock().unwrap().iter().any(|a| a == "PutObject"));
    }

    #[tokio::test]
    async fn a_run_that_started_while_the_bucket_got_ready_is_waited_for() {
        // The laptop slept through the wait: the hold lapsed, and a run that
        // was waiting started.
        let (setup, files) = a_release();
        let (aws, asked) = fake_aws(steps_before_the_change).await;
        let ssm = aws_sdk_ssm::Client::new(&aws.conf);
        let mut hold = Hold::start(&ssm, "i-1").await.unwrap();
        let effect = Effect {
            new_server: true,
            keeps_files: true,
        };
        let mut after = 0;
        let list = async || {
            let mut asked = asked.lock().unwrap();
            let runs = if asked.iter().any(|a| a == "PutBucketVersioning") {
                after += 1;
                if after <= 3 {
                    vec!["COUNT-1".to_owned()]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            asked.push(format!("{} runs", runs.len()));
            Ok(runs)
        };
        aws.before_the_change(
            &setup,
            "0.4.0",
            &files,
            effect,
            Some(&mut hold),
            list,
            QUICK,
        )
        .await
        .unwrap();
        let mut asked = asked.lock().unwrap().clone();
        asked.retain(|a| a != "GetCommandInvocation");
        assert_eq!(
            asked,
            [
                "SendCommand", // held
                "0 runs",
                "0 runs",
                "SendCommand", // for as long as the bucket takes
                "PutBucketVersioning",
                "SendCommand", // held again
                "1 runs",
                "1 runs",
                "1 runs",
                "0 runs",
                "0 runs",
                "PutObject",
                "PutObject",
                "PutParameter",
            ]
        );
    }

    #[test]
    fn setting_up_again_after_stopping_half_way_still_waits_for_the_new_bucket() {
        let now = std::time::SystemTime::now();
        let minutes = |m: u64| Duration::from_secs(m * 60);
        let left = |ago| new_bucket_ready_in(Some(now - minutes(ago)), now);
        assert_eq!(left(0), minutes(15));
        assert_eq!(left(9), minutes(6));
        assert_eq!(left(60 * 24), Duration::ZERO);
        assert_eq!(
            new_bucket_ready_in(Some(now + minutes(2)), now),
            minutes(15)
        );
    }

    #[tokio::test]
    async fn a_lost_connection_does_not_end_an_upgrade_that_aws_carries_on_with() {
        let (aws, asked) = fake_aws(|action, n| match action {
            "ExecuteChangeSet" => says(action, ""),
            // Away for longer than one request is tried again for.
            "DescribeStacks" if n <= 4 => None,
            "DescribeStacks" if n == 5 => stack_is("UPDATE_IN_PROGRESS"),
            "DescribeStacks" => stack_is("UPDATE_COMPLETE"),
            _ => None,
        })
        .await;
        upgrade_from_0_1(&aws).await.unwrap();
        let asked = asked.lock().unwrap();
        assert!(!asked.iter().any(|a| a == "PutParameter"), "{asked:?}");
    }

    #[tokio::test]
    async fn a_change_that_aws_took_without_its_answer_arriving_is_waited_for() {
        let (aws, _) = fake_aws(|action, _| match action {
            "DescribeChangeSet" => says(
                action,
                "<ExecutionStatus>EXECUTE_IN_PROGRESS</ExecutionStatus>",
            ),
            "DescribeStacks" => stack_is("UPDATE_COMPLETE"),
            _ => None,
        })
        .await;
        upgrade_from_0_1(&aws).await.unwrap();
    }

    #[tokio::test]
    async fn an_upgrade_that_cannot_see_how_it_ends_undoes_nothing() {
        for gone in [true, false] {
            let (aws, asked) = fake_aws(move |action, _| match action {
                "ExecuteChangeSet" => says(action, ""),
                "DescribeStacks" if !gone => stack_is("UPDATE_IN_PROGRESS"),
                _ => None,
            })
            .await;
            let e = upgrade_from_0_1(&aws).await.unwrap_err();
            assert!(still_changing(&e), "{e:#}");
            assert!(e.to_string().contains("nothing was put back"), "{e:#}");
            let asked = asked.lock().unwrap();
            assert!(!asked.iter().any(|a| a == "PutParameter"), "{asked:?}");
        }
    }

    #[tokio::test]
    async fn an_upgrade_that_aws_put_back_puts_the_version_back_too() {
        // AWS put the old setup back, or never began the change.
        for began in [true, false] {
            let (aws, asked) = fake_aws(move |action, _| match action {
                "ExecuteChangeSet" if began => says(action, ""),
                "DescribeChangeSet" => says(action, "<ExecutionStatus>AVAILABLE</ExecutionStatus>"),
                "DescribeStacks" => stack_is("UPDATE_ROLLBACK_COMPLETE"),
                "PutParameter" => Some("{\"Version\":2}".to_owned()),
                _ => None,
            })
            .await;
            let e = upgrade_from_0_1(&aws).await.unwrap_err();
            assert!(!still_changing(&e), "{e:#}");
            let asked = asked.lock().unwrap();
            assert!(asked.iter().any(|a| a == "PutParameter"), "{asked:?}");
        }
    }

    #[cfg(target_os = "linux")] // `touch -d` as on the server machine
    #[test]
    fn a_hold_for_the_change_outlasts_the_laptop_that_asked_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let held_for = |ahead| {
            let script =
                hold_script(ahead).replace(crate::machine::RUN_DIR, dir.path().to_str().unwrap());
            let ok = std::process::Command::new("sh")
                .args(["-c", &script])
                .status();
            assert!(ok.unwrap().success());
            let made = std::fs::metadata(dir.path().join(crate::machine::HELD)).unwrap();
            let after = |t| crate::machine::holds(&made, std::time::SystemTime::now() + t);
            (0..300)
                .take_while(|m| after(Duration::from_secs(m * 60)))
                .count()
        };
        assert_eq!(held_for(Duration::ZERO), 15);
        // Without this command, it still holds when the bucket is ready.
        assert_eq!(held_for(BUCKET_READY), 30);
        // Longer than this command looks at a change, and AWS's 20 minutes
        // for a new machine.
        assert_eq!(held_for(crate::machine::HELD_FOR_THE_CHANGE), 135);
    }

    const IMAGE: &str = "SsmParameterValueamilatest";

    /// An install that 203.0.113.7 may reach, whose change set holds `changes`.
    fn an_install(changes: &'static str) -> impl Fn(&str, usize, &str) -> Option<String> + Send {
        move |action, n, request| match action {
            "DescribeStacks" => {
                let status = if n == 1 {
                    "CREATE_COMPLETE"
                } else {
                    "UPDATE_COMPLETE"
                };
                says(action, &format!(
                    "<Stacks><member><StackName>Elrio</StackName><CreationTime>2026-01-01T00:00:00Z</CreationTime><StackStatus>{status}</StackStatus>
                    <Parameters>
                    <member><ParameterKey>AllowFrom</ParameterKey><ParameterValue>203.0.113.7/32</ParameterValue></member>
                    <member><ParameterKey>MaxWorkers</ParameterKey><ParameterValue>8</ParameterValue></member>
                    <member><ParameterKey>{IMAGE}</ParameterKey><ParameterValue>/aws/latest</ParameterValue><ResolvedValue>ami-now</ResolvedValue></member>
                    </Parameters>
                    <Outputs>
                    <member><OutputKey>BucketName</OutputKey><OutputValue>b</OutputValue></member>
                    <member><OutputKey>Address</OutputKey><OutputValue>https://elrio.example.com</OutputValue></member>
                    </Outputs></member></Stacks>"
                ))
            }
            // As AWS does: the loop has already run, unless the original is asked for.
            "GetTemplate" => {
                let rules = if request.contains("TemplateStage=Original") {
                    "\"Fn::ForEach::AllowedAddresses\":[\"Cidr\",{\"Ref\":\"AllowFrom\"},{}]"
                } else {
                    "\"AddressHttps2030113732\":{}"
                };
                says(
                    action,
                    &format!(
                        "<TemplateBody>{{\"Parameters\":{{\"{IMAGE}\":{{}}}},\"Resources\":{{{rules},\"Server\":{{\"ImageId\":{{\"Ref\":\"{IMAGE}\"}}}}}}}}</TemplateBody>"
                    ),
                )
            }
            // Anything but this one change to the setup as it is gets no answer.
            "CreateChangeSet"
                if request.contains("ParameterKey=AllowFrom&")
                    && request.contains("ParameterValue=203.0.113.7%2F32%2C198.51.100.9%2F32")
                    && request.matches("UsePreviousValue=true").count() == 2
                    && request.contains("ami-now")
                    && request.contains("ForEach") =>
            {
                says(action, "<Id>arn:change</Id>")
            }
            "DescribeChangeSet" => says(
                action,
                &format!("<Status>CREATE_COMPLETE</Status><Changes>{changes}</Changes>"),
            ),
            "ExecuteChangeSet" | "DeleteChangeSet" => says(action, ""),
            "DescribeStackEvents" => says(action, "<StackEvents></StackEvents>"),
            _ => None,
        }
    }

    const ITS_RULES: &str = "<member><ResourceChange><LogicalResourceId>AddressHttps19851100932</LogicalResourceId><ResourceType>AWS::EC2::SecurityGroupIngress</ResourceType><Action>Add</Action></ResourceChange></member><member><ResourceChange><LogicalResourceId>AddressHttp19851100932</LogicalResourceId><ResourceType>AWS::EC2::SecurityGroupIngress</ResourceType><Action>Add</Action></ResourceChange></member>";

    fn let_in(addresses: &[&str]) -> AllowArgs {
        AllowArgs {
            at: Where {
                stack: "Elrio".to_owned(),
                region: None,
                role: "elrio-install".to_owned(),
            },
            addresses: addresses.iter().map(|a| (*a).to_owned()).collect(),
            remove: Vec::new(),
            yes: true,
        }
    }

    fn never_asked() -> Result<bool> {
        panic!("--yes was given")
    }

    fn times(asked: &std::sync::Mutex<Vec<String>>, action: &str) -> usize {
        let asked = asked.lock().unwrap();
        asked.iter().filter(|a| *a == action).count()
    }

    #[tokio::test]
    async fn a_new_address_is_let_in_without_asking_the_server_that_blocks_it() {
        let (aws, asked) = fake_aws_request(an_install(ITS_RULES)).await;
        change_the_list(&aws, &let_in(&[]), Some("198.51.100.9/32"), never_asked)
            .await
            .unwrap();
        assert_eq!(times(&asked, "ExecuteChangeSet"), 1);
        // Already in the list: nothing to change.
        let (aws, asked) = fake_aws_request(an_install(ITS_RULES)).await;
        change_the_list(&aws, &let_in(&["203.0.113.7"]), None, never_asked)
            .await
            .unwrap();
        assert_eq!(times(&asked, "CreateChangeSet"), 0);
    }

    /// What closing an install that is open to anywhere changes, for
    /// 198.51.100.9.
    fn closing() -> Vec<Change> {
        let [https, http] = rules_of(ANYWHERE);
        let rule =
            |id: &str, action: &str| change(id, "AWS::EC2::SecurityGroupIngress", action, "");
        vec![
            rule("AddressHttps19851100932", "Add"),
            rule("AddressHttp19851100932", "Add"),
            rule(&https, "Remove"),
            rule(&http, "Remove"),
            change(
                "AddressLbHttps1652EDD1",
                "AWS::ElasticLoadBalancingV2::Listener",
                "Modify",
                "False",
            ),
            change(
                "AgentsSignIn",
                "AWS::ElasticLoadBalancingV2::ListenerRule",
                "Remove",
                "",
            ),
            change("ToCognito", "AWS::EC2::SecurityGroupEgress", "Remove", ""),
            change("Users0A0EEA89", "AWS::Cognito::UserPool", "Modify", "False"),
            change("Orchestrator", SERVER, "Modify", "False"),
        ]
    }

    #[tokio::test]
    async fn someone_who_cannot_pass_awss_sign_in_goes_back_to_a_list() {
        let changes: String = closing()
            .iter()
            .map(|c| {
                format!(
                    "<member><ResourceChange><LogicalResourceId>{}</LogicalResourceId><ResourceType>{}</ResourceType><Action>{}</Action>{}</ResourceChange></member>",
                    c.id,
                    c.kind,
                    c.action,
                    if c.action == "Modify" {
                        "<Replacement>False</Replacement>"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        let install = an_install(changes.leak());
        let (aws, asked) = fake_aws_request(move |action, n, request| match action {
            "DescribeStacks" => {
                install(action, n, request).map(|s| s.replace("203.0.113.7/32", ANYWHERE))
            }
            "CreateChangeSet"
                if request.contains("ParameterValue=198.51.100.9%2F32&")
                    && request.contains("ami-now") =>
            {
                says(action, "<Id>arn:change</Id>")
            }
            _ => install(action, n, request),
        })
        .await;
        // Without an address it only says how: whoever runs that wants in.
        change_the_list(&aws, &let_in(&[]), Some("192.0.2.4/32"), never_asked)
            .await
            .unwrap();
        assert_eq!(times(&asked, "CreateChangeSet"), 0);
        // `DescribeStacks` answers as after a change from its second call on.
        change_the_list(&aws, &let_in(&["198.51.100.9"]), None, never_asked)
            .await
            .unwrap();
        assert_eq!(times(&asked, "ExecuteChangeSet"), 1);
    }

    #[test]
    fn going_back_to_a_list_changes_only_what_that_takes() {
        let list = NewList {
            add: vec!["198.51.100.9/32".to_owned()],
            remove: vec![ANYWHERE.to_owned()],
            stay: Vec::new(),
        };
        assert_eq!(beside_the_closing(&closing(), &list), Vec::<String>::new());
        for other in [
            change("Orchestrator", SERVER, "Modify", "True"),
            change("Users0A0EEA89", "AWS::Cognito::UserPool", "Modify", "True"),
            change("AddressRecord", "AWS::Route53::RecordSet", "Remove", ""),
            change(
                "AddressHttps19202432",
                "AWS::EC2::SecurityGroupIngress",
                "Add",
                "",
            ),
        ] {
            let mut changes = closing();
            changes.push(other);
            assert_eq!(beside_the_closing(&changes, &list).len(), 1, "{changes:?}");
        }
        // The rest of the internet is not shut out.
        let mut changes = closing();
        changes.retain(|c| c.id != rules_of(ANYWHERE)[0]);
        assert_eq!(beside_the_closing(&changes, &list).len(), 1);
        let shown = list.preview(
            &Install {
                api: "https://elrio.example.com",
                stack: "Elrio",
                region: "eu-west-1",
            },
            None,
        );
        assert!(shown.contains("[-] Remove  0.0.0.0/0"), "{shown}");
        assert!(shown.contains("a password alone is enough"), "{shown}");
    }

    #[tokio::test]
    async fn a_change_that_is_not_the_one_to_the_list_is_never_made() {
        // Nothing at all: the person would be told that they are let in.
        let (aws, asked) = fake_aws_request(an_install("")).await;
        let err = change_the_list(&aws, &let_in(&["198.51.100.9"]), None, never_asked)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("nothing was changed"), "{err}");
        assert!(err.contains("not add AddressHttps19851100932"), "{err}");
        assert_eq!(times(&asked, "ExecuteChangeSet"), 0);
        assert_eq!(times(&asked, "DeleteChangeSet"), 1);

        let list = NewList::of(
            "203.0.113.7/32",
            &["198.51.100.9".to_owned()],
            &["203.0.113.7".to_owned()],
        )
        .unwrap();
        let rule =
            |id: &str, action: &str| change(id, "AWS::EC2::SecurityGroupIngress", action, "");
        let right = || {
            vec![
                rule("AddressHttps19851100932", "Add"),
                rule("AddressHttp19851100932", "Add"),
                rule("AddressHttps2030113732", "Remove"),
                rule("AddressHttp2030113732", "Remove"),
            ]
        };
        assert!(beside_the_list(&right(), &list).is_empty());
        for other in [
            change("Orchestrator", SERVER, "Modify", "True"),
            rule("ServeSgfromElrioAddressSg", "Add"),
            // Someone else's address, and this one's rule taken away.
            rule("AddressHttps19202432", "Add"),
            rule("AddressHttps19851100932", "Remove"),
        ] {
            let mut changes = right();
            changes.push(other);
            assert_eq!(beside_the_list(&changes, &list).len(), 1, "{changes:?}");
        }
        for left_out in 0..4 {
            let mut changes = right();
            changes.remove(left_out);
            assert_eq!(beside_the_list(&changes, &list).len(), 1, "{changes:?}");
        }
    }

    #[tokio::test]
    async fn the_list_of_addresses_never_changes_without_a_yes() {
        let (aws, asked) = fake_aws_request(an_install(ITS_RULES)).await;
        let unasked = AllowArgs {
            yes: false,
            ..let_in(&["198.51.100.9"])
        };
        change_the_list(&aws, &unasked, None, || Ok(false))
            .await
            .unwrap();
        assert_eq!(times(&asked, "ExecuteChangeSet"), 0);
        assert_eq!(times(&asked, "DeleteChangeSet"), 1);
    }

    /// An install that `elrio cloud down` stops, and the server it asks.
    #[derive(Clone, Copy)]
    struct Running {
        /// The setting that AWS has, from an earlier `down` if "false".
        running: &'static str,
        /// What AWS previews for the change that `down` should ask for.
        changes: &'static str,
        /// What AWS says about the load balancer's end, and the server's.
        ends: [&'static str; 2],
        /// From which question on the server says that a run is going.
        run_from: usize,
        /// An earlier `down` already changed the setup.
        changed: bool,
        /// How often AWS says that it is still at a change.
        busy: usize,
        /// The list of addresses changed since.
        later: bool,
    }

    const GOES: &str = "<member><ResourceChange><LogicalResourceId>Orchestrator1</LogicalResourceId><PhysicalResourceId>i-1</PhysicalResourceId><ResourceType>AWS::EC2::Instance</ResourceType><Action>Remove</Action></ResourceChange></member><member><ResourceChange><LogicalResourceId>AddressLb</LogicalResourceId><ResourceType>AWS::ElasticLoadBalancingV2::LoadBalancer</ResourceType><Action>Remove</Action></ResourceChange></member>";

    const UP: Running = Running {
        running: "true",
        changes: GOES,
        ends: ["DELETE_COMPLETE"; 2],
        run_from: usize::MAX,
        changed: false,
        busy: 0,
        later: false,
    };

    /// As AWS documents it: the template it keeps has the settings' old values
    /// written into it, so a new `Running` does nothing unless the change
    /// comes with the original. Also the server's own answers.
    async fn running_install(at: Running) -> (Aws, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::cell::Cell;
        let (changed, previewed, lists) = (Cell::new(at.changed), Cell::new(""), Cell::new(0));
        let (aws, asked) = fake_aws_request(move |action, n, request| {
            let event = |id: &str, kind: &str, status: &str| {
                format!("<member><EventId>{id}{status}</EventId><LogicalResourceId>{id}</LogicalResourceId><ResourceType>{kind}</ResourceType><ResourceStatus>{status}</ResourceStatus><Timestamp>2026-01-02T00:00:00Z</Timestamp></member>")
            };
            match action {
                "" if request.contains("/api/v1/permissions") => {
                    Some("{\"actions\":[],\"can_change\":true}".to_owned())
                }
                "" if request.contains("/api/v1/runs") => {
                    lists.set(lists.get() + 1);
                    Some(if lists.get() >= at.run_from {
                        "[{\"run_id\":\"r\",\"number\":\"RNASEQ-14\",\"state\":\"running\"}]".to_owned()
                    } else {
                        "[]".to_owned()
                    })
                }
                "" => Some("{}".to_owned()),
                "GetParameter" => Some("{\"Parameter\":{\"Value\":\"0.4.0\"}}".to_owned()),
                "SendCommand" => Some("{\"Command\":{\"CommandId\":\"c\"}}".to_owned()),
                "GetCommandInvocation" => Some("{\"Status\":\"Success\"}".to_owned()),
                "DescribeStacks" => says(action, &format!(
                    "<Stacks><member><StackName>Elrio</StackName><CreationTime>2026-01-01T00:00:00Z</CreationTime><StackStatus>{}</StackStatus>
                    <Parameters>
                    <member><ParameterKey>MaxWorkers</ParameterKey><ParameterValue>8</ParameterValue></member>
                    <member><ParameterKey>Running</ParameterKey><ParameterValue>{}</ParameterValue></member>
                    </Parameters>
                    <Outputs>
                    <member><OutputKey>BucketName</OutputKey><OutputValue>b</OutputValue></member>
                    {}
                    </Outputs></member></Stacks>",
                    if n <= at.busy { "UPDATE_COMPLETE_CLEANUP_IN_PROGRESS" } else { "UPDATE_COMPLETE" },
                    if changed.get() { "false" } else { at.running },
                    if changed.get() { "" } else { "<member><OutputKey>OrchestratorId</OutputKey><OutputValue>i-1</OutputValue></member>" },
                )),
                "GetTemplate" => {
                    let running = if request.contains("TemplateStage=Original") {
                        "{\"Ref\":\"Running\"}"
                    } else {
                        "\"true\""
                    };
                    says(action, &format!("<TemplateBody>{{\"Conditions\":{{\"IsRunning\":{running}}}}}</TemplateBody>"))
                }
                // Accepted, and nothing stops.
                "UpdateStack" => {
                    changed.set(true);
                    says(action, "<StackId>s</StackId>")
                }
                "CreateChangeSet" => {
                    previewed.set(if request.contains("%7B%22Ref%22%3A%22Running%22%7D")
                        && request.contains("ParameterKey=Running&")
                        && request.contains("ParameterValue=false")
                        && request.matches("UsePreviousValue=true").count() == 1
                    {
                        at.changes
                    } else {
                        ""
                    });
                    says(action, "<Id>arn:change</Id>")
                }
                "DescribeChangeSet" if previewed.get().is_empty() => says(
                    action,
                    "<Status>FAILED</Status><StatusReason>The submitted information didn't contain changes.</StatusReason>",
                ),
                "DescribeChangeSet" => says(
                    action,
                    &format!("<Status>CREATE_COMPLETE</Status><Changes>{}</Changes>", previewed.get()),
                ),
                "ExecuteChangeSet" => {
                    changed.set(true);
                    says(action, "")
                }
                "DeleteChangeSet" => says(action, ""),
                // The newest first, on two pages. The last one is from an
                // earlier `down`, when everything went.
                "DescribeStackEvents" => {
                    let (page, token) = if request.contains("NextToken=") {
                        let page = [
                            event("Orchestrator1", SERVER, at.ends[1]),
                            event("Elrio", "AWS::CloudFormation::Stack", "UPDATE_IN_PROGRESS"),
                            event("Orchestrator1", SERVER, "DELETE_COMPLETE"),
                            event("AddressLb", LOAD_BALANCER, "DELETE_COMPLETE"),
                        ];
                        (page.concat(), "")
                    } else {
                        let later = if at.later {
                            event("Elrio", "AWS::CloudFormation::Stack", "UPDATE_IN_PROGRESS")
                        } else {
                            String::new()
                        };
                        (later + &event("AddressLb", LOAD_BALANCER, at.ends[0]), "<NextToken>t</NextToken>")
                    };
                    says(action, &format!("<StackEvents>{page}</StackEvents>{token}"))
                }
                _ => None,
            }
        })
        .await;
        (aws, asked)
    }

    async fn run_down(aws: &Aws, yes: bool) -> Result<ExitCode> {
        let api = aws.conf.endpoint_url().unwrap().to_owned();
        let down = DownArgs {
            at: let_in(&[]).at,
            api: None,
            yes,
        };
        take_down(aws, &down, Some(api), || Ok(false)).await
    }

    async fn take_it_down(
        at: Running,
        yes: bool,
    ) -> (
        Result<ExitCode>,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        let (aws, asked) = running_install(at).await;
        (run_down(&aws, yes).await, asked)
    }

    #[tokio::test]
    async fn taking_an_install_down_stops_its_server_machine() {
        // Also one that an older elrio said was down, and that still runs.
        for running in ["true", "false"] {
            let (done, asked) = take_it_down(Running { running, ..UP }, true).await;
            done.unwrap();
            assert_eq!(times(&asked, "UpdateStack"), 0);
            assert_eq!(times(&asked, "ExecuteChangeSet"), 1, "Running={running}");
        }
    }

    #[tokio::test]
    async fn an_install_is_never_called_down_while_a_machine_may_still_run() {
        // After three tries AWS leaves what it could not end, out of the setup.
        for (ends, left) in [
            (["DELETE_COMPLETE", "DELETE_FAILED"], "the server machine"),
            (["DELETE_FAILED", "DELETE_COMPLETE"], "load balancer"),
        ] {
            let (aws, asked) = running_install(Running { ends, ..UP }).await;
            // Asked again, it still doesn't say that the install is down.
            for _ in 0..2 {
                let err = run_down(&aws, true).await.unwrap_err().to_string();
                assert!(err.contains(left), "{err}");
                assert!(err.contains("may still run"), "{err}");
            }
            assert_eq!(times(&asked, "ExecuteChangeSet"), 1);
            // Also after another change to the setup, such as to the list.
            let later = Running {
                ends,
                changed: true,
                later: true,
                ..UP
            };
            let err = take_it_down(later, true).await.0.unwrap_err().to_string();
            assert!(err.contains(left), "{err}");
        }
    }

    #[tokio::test]
    async fn an_install_that_is_down_is_said_to_be_once_aws_is_done() {
        let (aws, asked) = running_install(UP).await;
        run_down(&aws, true).await.unwrap();
        run_down(&aws, true).await.unwrap();
        assert_eq!(times(&asked, "CreateChangeSet"), 1);
        // An earlier `down` was stopped while AWS still deletes.
        let busy = Running {
            changed: true,
            busy: 3,
            ..UP
        };
        let (done, asked) = take_it_down(busy, true).await;
        done.unwrap();
        assert!(times(&asked, "DescribeStacks") > 3);
        assert_eq!(times(&asked, "CreateChangeSet"), 0);
    }

    #[tokio::test]
    async fn taking_down_needs_the_installs_name() {
        let (aws, asked) = running_install(UP).await;
        let mut down = DownArgs {
            at: let_in(&[]).at,
            api: None,
            yes: true,
        };
        down.at.stack = "arn:aws:cloudformation:eu-west-1:1:stack/Elrio/1".to_owned();
        let err = take_down(&aws, &down, None, || Ok(false)).await;
        assert!(err.unwrap_err().to_string().contains("install's name"));
        assert!(asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn taking_an_install_down_changes_nothing_unless_it_stops_the_server_and_keeps_the_data()
    {
        const LOSES: &str = "<member><ResourceChange><LogicalResourceId>Orchestrator1</LogicalResourceId><ResourceType>AWS::EC2::Instance</ResourceType><Action>Remove</Action></ResourceChange></member><member><ResourceChange><LogicalResourceId>Db5D02A0A9</LogicalResourceId><ResourceType>AWS::RDS::DBInstance</ResourceType><Action>Modify</Action><Replacement>True</Replacement></ResourceChange></member>";
        const STAYS: &str = "<member><ResourceChange><LogicalResourceId>AddressLb</LogicalResourceId><ResourceType>AWS::ElasticLoadBalancingV2::LoadBalancer</ResourceType><Action>Remove</Action></ResourceChange></member>";
        for (at, yes, why) in [
            (
                Running { changes: "", ..UP },
                true,
                "server machine running",
            ),
            (
                Running {
                    changes: STAYS,
                    ..UP
                },
                true,
                "server machine running",
            ),
            (
                Running {
                    changes: LOSES,
                    ..UP
                },
                true,
                "Db5D02A0A9",
            ),
            // A run that started while AWS made the preview.
            (Running { run_from: 2, ..UP }, true, "RNASEQ-14"),
            (UP, false, ""),
        ] {
            let (done, asked) = take_it_down(at, yes).await;
            match done {
                Ok(_) => assert_eq!(why, "", "it went ahead"),
                Err(e) => assert!(!why.is_empty() && e.to_string().contains(why), "{e:#}"),
            }
            for change in ["UpdateStack", "ExecuteChangeSet", "SendCommand"] {
                assert_eq!(times(&asked, change), 0, "{change} ({why})");
            }
            let left = times(&asked, "CreateChangeSet") - times(&asked, "DeleteChangeSet");
            assert_eq!(left, 0, "a change set is left behind ({why})");
        }
    }

    #[test]
    fn the_list_of_addresses_keeps_what_it_is_not_told_to_change() {
        let list = |add: &[&str], remove: &[&str]| {
            let own = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
            NewList::of("203.0.113.7/32, 198.51.100.0/24", &own(add), &own(remove))
        };
        let l = list(&["192.0.2.4"], &["203.0.113.7"]).unwrap();
        assert_eq!(l.all(), ["198.51.100.0/24", "192.0.2.4/32"]);
        assert_eq!(l.remove, ["203.0.113.7/32"]);
        let shown = l.preview(
            &Install {
                api: "https://elrio.example.com",
                stack: "Elrio",
                region: "eu-west-1",
            },
            Some("192.0.2.4/32"),
        );
        assert_eq!(
            shown,
            "Change who can reach https://elrio.example.com (called Elrio in AWS, in eu-west-1):\n\
             \x20 [+] Add     192.0.2.4/32  (you, now)\n\
             \x20 [-] Remove  203.0.113.7/32\n\
             \x20     Stays   198.51.100.0/24\n\
             \x20 Nothing else changes, and runs carry on.\n"
        );
        // In a range that is there already, or given twice.
        assert!(list(&["198.51.100.9"], &[]).unwrap().add.is_empty());
        assert_eq!(
            list(&["192.0.2.4", "192.0.2.4/32"], &[]).unwrap().add.len(),
            1
        );
        // A range that leaves the list does not count.
        let l = list(&["198.51.100.9"], &["198.51.100.0/24"]).unwrap();
        assert_eq!(l.all(), ["203.0.113.7/32", "198.51.100.9/32"]);
        for (add, remove, why) in [
            (&["192.168.1.20"][..], &[][..], "inside your own network"),
            (&["0.0.0.0/0"], &[], "the whole internet"),
            (&["128.0.0.0/1"], &[], "a large part of the internet"),
            (&["my-laptop"], &[], "is not an internet address"),
            (&["2001:db8::1"], &[], "is not an internet address"),
            (&[], &["192.0.2.4"], "is not in the list"),
            (
                &[],
                &["203.0.113.7", "198.51.100.0/24"],
                "leaves no address",
            ),
        ] {
            let err = list(add, remove).unwrap_err().to_string();
            assert!(err.contains(why), "{why:?} in {err}");
        }
    }

    #[tokio::test]
    async fn a_server_that_sends_nothing_back_may_not_list_your_address() {
        let gone = "https://127.0.0.1:1";
        let err = admin_or_silent(gone, false).await.unwrap_err().to_string();
        assert!(err.contains("elrio cloud allow"), "{err}");
        let err = admin_check(gone, "take it down").await.unwrap_err();
        assert!(err.to_string().contains("elrio cloud allow"), "{err}");
        // One that answers that it fails is reached, and the tunnel has no list.
        let failing = silent_words(
            "https://elrio.example.com",
            &Silence::Failing("it answered 502".to_owned()),
        );
        assert!(!failing.contains("allow"), "{failing}");
        let err = admin_or_silent("http://127.0.0.1:1", false).await;
        assert!(!err.unwrap_err().to_string().contains("allow"));
    }
}

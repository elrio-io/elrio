//! Accounts and logins (ARCHITECTURE.md §19). The accounts' history holds
//! numbers and roles only; names, emails and identities at the sign-in
//! service live only in `elrio_accounts`, written in the same statement as
//! each event. Logins are random tokens kept only as their hash.

use core_types::account::{AccountEvent, AccountNumber, Role};
use core_types::reuse::Actor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_postgres::Row;

use crate::eventlog::EventLogError;
use crate::session::{Db, DbError};

type Result<T> = std::result::Result<T, EventLogError>;

/// How long a login lasts: 7 days (decided by Jordan on 2026-12-06).
pub const LOGIN_LIFE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

fn db(e: DbError) -> EventLogError {
    EventLogError::Database(e.to_string())
}

fn refused(message: impl Into<String>) -> EventLogError {
    EventLogError::Refused(message.into())
}

/// An account that may log in, or that could once: a person now, perhaps a service later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Account {
    pub number: AccountNumber,
    pub name: String,
    pub email: String,
    pub role: Role,
    /// Removed accounts can no longer log in; the history still names them.
    #[serde(default)]
    pub removed: bool,
}

/// A key a person made for an agent, which acts for them. The key itself
/// is shown once and never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentKey {
    /// Random, 16 hex characters; names the key in the history.
    pub id: String,
    /// The agent's name, such as `claude-code`, as the person gave it.
    pub agent: String,
    /// Milliseconds since the Unix epoch.
    pub created_ms: i64,
    /// When it stops working: 30 days after it was made.
    pub expires_ms: i64,
    /// The person's own command line, which acts as them, with their role
    /// and none of the agents' rules (`elrio login` without `--agent`).
    #[serde(default)]
    pub as_person: bool,
}

/// The name a person's command-line key goes by. No agent may take it.
pub const COMMAND_LINE: &str = "command-line";

/// What a key is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCheck {
    /// It works, for this person.
    Works(Account, AgentKey),
    /// It was a key, and its 30 days are over.
    Ended(AgentKey),
    /// Not a key, cancelled, or its person was removed.
    Unknown,
}

/// How long an agent's key lasts: 30 days (decided by Jordan on
/// 2026-12-16). Getting another is one `elrio login`.
pub const KEY_LIFE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// A day in words, in UTC, such as "15 January 2027".
pub fn day(ms: i64) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let (y, m, d) = crate::compare::civil(u64::try_from(ms / 1000).unwrap_or(0));
    let month = MONTHS
        .get(usize::try_from(m).unwrap_or(1).saturating_sub(1))
        .unwrap_or(&"January");
    format!("{d} {month} {y}")
}

/// What to tell a person whose agent's key has ended or is ending: how to
/// get another, on the computer the agent runs on.
pub fn renew_with(address: &str, agent: &str) -> String {
    if agent == COMMAND_LINE {
        return format!("run: elrio login {address}");
    }
    format!("on the computer it runs on, run: elrio login {address} --agent {agent}")
}

/// An agent is told its key is ending in its last 5 days.
pub const KEY_WARNING_MS: i64 = 5 * 24 * 60 * 60 * 1000;

/// How long a key handed to a laptop through the browser waits to be
/// collected: 5 minutes, enough for `elrio login` to collect it at once.
pub const HAND_OFF_LIFE_MS: i64 = 5 * 60 * 1000;

/// The challenge `elrio login` sends through the browser for its secret
/// verifier, which never leaves the laptop until it collects the key: the
/// verifier's hash, as 64 hex characters.
pub fn challenge(verifier: &str) -> String {
    hash(verifier)
}

/// What every agent's key starts with, so that one pasted by mistake is
/// recognisable.
pub const KEY_PREFIX: &str = "elrio_key_";

fn random_hex(n: usize) -> Result<String> {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes)
        .map_err(|e| EventLogError::Database(format!("no random numbers: {e}")))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn check_agent(agent: &str, as_person: bool) -> Result<String> {
    if as_person {
        return Ok(COMMAND_LINE.to_owned());
    }
    let agent = agent.trim();
    if agent.is_empty() || agent.chars().count() > 60 {
        return Err(refused(
            "an agent.s name must be 1 to 60 characters, such as claude-code",
        ));
    }
    if agent == COMMAND_LINE {
        return Err(refused(
            "command-line names a person's own command line, not an agent: give the agent another name",
        ));
    }
    Ok(agent.to_owned())
}

/// Handle to the accounts and logins.
#[derive(Debug, Clone)]
pub struct Accounts {
    client: Db,
}

const COLUMNS: &str = "number, name, email, role, removed_ms IS NOT NULL";

fn account_row(r: &Row) -> Result<Account> {
    let number: i64 = r.get(0);
    let role: String = r.get(3);
    let corrupt = |message: String| EventLogError::Corrupt { seq: -1, message };
    Ok(Account {
        number: u64::try_from(number)
            .ok()
            .and_then(AccountNumber::new)
            .ok_or_else(|| corrupt(format!("bad account number {number}")))?,
        name: r.get(1),
        email: r.get(2),
        role: role.parse().map_err(corrupt)?,
        removed: r.get(4),
    })
}

fn number_i64(n: AccountNumber) -> i64 {
    i64::try_from(n.get()).unwrap_or(i64::MAX)
}

/// An email address as compared: trimmed and in lowercase.
fn normal_email(email: &str) -> Result<String> {
    let e = email.trim().to_lowercase();
    let ok = e.len() <= 254
        && e.split_once('@')
            .is_some_and(|(a, b)| !a.is_empty() && b.contains('.') && !b.contains('@'))
        && !e.contains(char::is_whitespace);
    if ok {
        Ok(e)
    } else {
        Err(refused(format!(
            "{email:?} is not an email address, such as sam@example.com"
        )))
    }
}

fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(refused("an account.s name must be 1 to 100 characters"));
    }
    Ok(name.to_owned())
}

fn hash(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

impl Accounts {
    pub(crate) fn new(client: Db) -> Self {
        Self { client }
    }

    /// Adds a person, with the next number. The first person must be an
    /// admin, so that someone can always add the rest.
    pub async fn add(&self, email: &str, name: &str, role: Role, by: Actor) -> Result<Account> {
        let email = normal_email(email)?;
        let name = check_name(name)?;
        if role != Role::Admin && !self.has_admin().await? {
            return Err(refused(
                "the first account must be an admin: add it with --role admin",
            ));
        }
        if self.find_email(&email).await?.is_some() {
            return Err(refused(format!("{email} is already on the list")));
        }
        for _ in 0..100 {
            let next: i64 = self
                .client
                .query_one(
                    "SELECT COALESCE(max(number), 0) + 1 FROM elrio_accounts",
                    &[],
                )
                .await
                .map_err(db)?
                .get(0);
            let number = u64::try_from(next)
                .ok()
                .and_then(AccountNumber::new)
                .ok_or_else(|| EventLogError::Database(format!("bad account number {next}")))?;
            let event = AccountEvent::Added {
                number,
                role,
                by: by.clone(),
            };
            let added = self
                .client
                .execute_unrepeated(
                    "WITH e AS (
                       INSERT INTO elrio_account_events (ts_ms, payload) VALUES ($5, $6)
                       RETURNING seq, ts_ms)
                     INSERT INTO elrio_accounts (number, role, email, name, created_ms, seq)
                     SELECT $1, $2, $3, $4, ts_ms, seq FROM e",
                    &[
                        &next,
                        &role.name(),
                        &email,
                        &name,
                        &crate::live::now_ms(),
                        &serde_json::to_value(&event)?,
                    ],
                )
                .await;
            match added {
                Ok(_) => {
                    return Ok(Account {
                        number,
                        name,
                        email,
                        role,
                        removed: false,
                    });
                }
                Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => {
                    if self.find_email(&email).await?.is_some() {
                        return Err(refused(format!("{email} is already on the list")));
                    }
                }
                Err(e) => return Err(db(e)),
            }
        }
        Err(EventLogError::Database(
            "could not number an account: too many added at once".into(),
        ))
    }

    /// Gives a person another role. The last admin stays an admin.
    pub async fn set_role(&self, number: AccountNumber, role: Role, by: Actor) -> Result<()> {
        let now = self.current(number).await?;
        if now.role == role {
            return Ok(());
        }
        let event = AccountEvent::RoleChanged { number, role, by };
        // Locking the admins' rows makes a second change that would leave
        // no admin wait, then see one admin fewer.
        let changed = self
            .client
            .execute_unrepeated(
                "WITH admins AS (
                   SELECT number FROM elrio_accounts
                   WHERE role = 'admin' AND removed_ms IS NULL FOR UPDATE),
                 ok AS (
                   SELECT 1 FROM elrio_accounts a WHERE a.number = $1 AND a.removed_ms IS NULL
                   AND ($2 = 'admin' OR a.role <> 'admin'
                        OR (SELECT count(*) FROM admins WHERE number <> $1) > 0)),
                 e AS (
                   INSERT INTO elrio_account_events (ts_ms, payload)
                   SELECT $3, $4 FROM ok RETURNING seq)
                 UPDATE elrio_accounts SET role = $2, seq = e.seq FROM e WHERE number = $1",
                &[
                    &number_i64(number),
                    &role.name(),
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await
            .map_err(db)?;
        if changed == 0 {
            return Err(refused(format!(
                "{} is the last admin, and there must always be one: make someone else an admin first",
                now.name
            )));
        }
        Ok(())
    }

    /// Removes a person: they can no longer log in, and their logins end.
    /// The last admin cannot be removed.
    pub async fn remove(&self, number: AccountNumber, by: Actor) -> Result<()> {
        let now = self.current(number).await?;
        let event = AccountEvent::Removed { number, by };
        let removed = self
            .client
            .execute_unrepeated(
                "WITH admins AS (
                   SELECT number FROM elrio_accounts
                   WHERE role = 'admin' AND removed_ms IS NULL FOR UPDATE),
                 ok AS (
                   SELECT 1 FROM elrio_accounts a WHERE a.number = $1 AND a.removed_ms IS NULL
                   AND (a.role <> 'admin' OR (SELECT count(*) FROM admins WHERE number <> $1) > 0)),
                 e AS (
                   INSERT INTO elrio_account_events (ts_ms, payload)
                   SELECT $2, $3 FROM ok RETURNING seq, ts_ms),
                 gone AS (DELETE FROM elrio_logins WHERE account = $1 AND EXISTS (SELECT 1 FROM e)),
                 keys AS (DELETE FROM elrio_agent_keys WHERE account = $1 AND EXISTS (SELECT 1 FROM e))
                 UPDATE elrio_accounts SET removed_ms = e.ts_ms, seq = e.seq FROM e WHERE number = $1",
                &[
                    &number_i64(number),
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await
            .map_err(db)?;
        if removed == 0 {
            return Err(refused(format!(
                "{} is the last admin, and there must always be one: make someone else an admin first",
                now.name
            )));
        }
        Ok(())
    }

    /// Everyone, by number, removed accounts included.
    pub async fn list(&self) -> Result<Vec<Account>> {
        let rows = self
            .client
            .query(
                &format!("SELECT {COLUMNS} FROM elrio_accounts ORDER BY number"),
                &[],
            )
            .await
            .map_err(db)?;
        rows.iter().map(account_row).collect()
    }

    pub async fn get(&self, number: AccountNumber) -> Result<Option<Account>> {
        let row = self
            .client
            .query_opt(
                &format!("SELECT {COLUMNS} FROM elrio_accounts WHERE number = $1"),
                &[&number_i64(number)],
            )
            .await
            .map_err(db)?;
        row.as_ref().map(account_row).transpose()
    }

    /// A person by number or email address, as the command line takes them.
    /// Only accounts not removed are found by email.
    pub async fn find(&self, s: &str) -> Result<Option<Account>> {
        match s.parse::<AccountNumber>() {
            Ok(n) => self.get(n).await,
            Err(_) => self.find_email(&normal_email(s)?).await,
        }
    }

    async fn find_email(&self, email: &str) -> Result<Option<Account>> {
        let row = self
            .client
            .query_opt(
                &format!(
                    "SELECT {COLUMNS} FROM elrio_accounts WHERE email = $1 AND removed_ms IS NULL"
                ),
                &[&email],
            )
            .await
            .map_err(db)?;
        row.as_ref().map(account_row).transpose()
    }

    /// A person who is not removed, or a refusal naming the number.
    async fn current(&self, number: AccountNumber) -> Result<Account> {
        match self.get(number).await? {
            Some(p) if !p.removed => Ok(p),
            Some(p) => Err(refused(format!("{} was removed", p.name))),
            None => Err(refused(format!(
                "there is no account {number}; `elrio accounts` lists them"
            ))),
        }
    }

    /// Whether anyone not removed is an admin.
    pub async fn has_admin(&self) -> Result<bool> {
        Ok(self
            .client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM elrio_accounts WHERE role = 'admin' AND removed_ms IS NULL)",
                &[],
            )
            .await
            .map_err(db)?
            .get(0))
    }

    /// The person a sign-in service vouched for, if they may log in: the
    /// account tied to this identity, or else the one not yet tied whose
    /// email matches, but only an email the service says it checked. That
    /// ties the account to the identity from then on.
    pub async fn signed_in(
        &self,
        issuer: &str,
        subject: &str,
        email: Option<&str>,
        email_verified: bool,
    ) -> Result<Option<Account>> {
        let row = self
            .client
            .query_opt(
                &format!("SELECT {COLUMNS} FROM elrio_accounts WHERE issuer = $1 AND subject = $2"),
                &[&issuer, &subject],
            )
            .await
            .map_err(db)?;
        if let Some(r) = row {
            let p = account_row(&r)?;
            return Ok((!p.removed).then_some(p));
        }
        let Some(email) = email.filter(|_| email_verified) else {
            return Ok(None);
        };
        let Ok(email) = normal_email(email) else {
            return Ok(None);
        };
        let Some(p) = self.find_email(&email).await? else {
            return Ok(None);
        };
        let event = AccountEvent::Linked { number: p.number };
        let linked = self
            .client
            .execute_unrepeated(
                "WITH e AS (
                   INSERT INTO elrio_account_events (ts_ms, payload)
                   SELECT $4, $5 WHERE EXISTS (
                     SELECT 1 FROM elrio_accounts
                     WHERE number = $1 AND (issuer IS NULL OR issuer <> $2)
                     AND removed_ms IS NULL)
                   RETURNING seq)
                 UPDATE elrio_accounts SET issuer = $2, subject = $3, seq = e.seq FROM e
                 WHERE number = $1",
                &[
                    &number_i64(p.number),
                    &issuer,
                    &subject,
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await
            .map_err(db)?;
        // Already tied to another identity at this service: this one is
        // someone else. One tied to another service is linked again, so a
        // team that moves to another service keeps its accounts.
        Ok((linked == 1).then_some(p))
    }

    /// The domain the directory switch is open for, or none.
    pub async fn directory(&self) -> Result<Option<String>> {
        let row = self
            .client
            .query_opt(
                "SELECT payload FROM elrio_account_events
                 WHERE payload->>'type' IN ('directory_opened', 'directory_closed')
                 ORDER BY seq DESC LIMIT 1",
                &[],
            )
            .await
            .map_err(db)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let event: AccountEvent = serde_json::from_value(row.get(0))?;
        Ok(match event {
            AccountEvent::DirectoryOpened { domain, .. } => Some(domain),
            _ => None,
        })
    }

    /// Lets in anyone the sign-in service vouches for at `domain`, as a
    /// member. Returns the domain as kept: lowercase.
    pub async fn open_directory(&self, domain: &str, by: Actor) -> Result<String> {
        let domain = domain.trim().trim_start_matches('@').to_lowercase();
        let ok = domain.len() <= 253
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
            && domain
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
        if !ok {
            return Err(refused(format!(
                "{domain:?} is not a domain, such as example.com"
            )));
        }
        let event = AccountEvent::DirectoryOpened {
            domain: domain.clone(),
            by,
        };
        self.append(&event).await?;
        Ok(domain)
    }

    /// Lets nobody new in through the directory; those who joined stay.
    pub async fn close_directory(&self, by: Actor) -> Result<()> {
        self.append(&AccountEvent::DirectoryClosed { by }).await
    }

    async fn append(&self, event: &AccountEvent) -> Result<()> {
        self.client
            .execute_unrepeated(
                "INSERT INTO elrio_account_events (ts_ms, payload) VALUES ($1, $2)",
                &[&crate::live::now_ms(), &serde_json::to_value(event)?],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Someone the open directory lets in: a new member, linked at once to
    /// their identity at the sign-in service. The caller checks that they
    /// may join.
    pub async fn join(
        &self,
        issuer: &str,
        subject: &str,
        email: &str,
        name: Option<&str>,
    ) -> Result<Account> {
        let email = normal_email(email)?;
        let name = check_name(name.unwrap_or(&email))?;
        if self.find_email(&email).await?.is_some() {
            return Err(refused(format!("{email} is already on the list")));
        }
        // Someone an admin removed does not come back through the directory.
        let known = self
            .client
            .query_opt(
                "SELECT 1 FROM elrio_accounts WHERE issuer = $1 AND subject = $2",
                &[&issuer, &subject],
            )
            .await
            .map_err(db)?;
        if known.is_some() {
            return Err(refused(format!(
                "{email} was removed by an admin, and does not join again through the directory"
            )));
        }
        for _ in 0..100 {
            let next: i64 = self
                .client
                .query_one(
                    "SELECT COALESCE(max(number), 0) + 1 FROM elrio_accounts",
                    &[],
                )
                .await
                .map_err(db)?
                .get(0);
            let number = u64::try_from(next)
                .ok()
                .and_then(AccountNumber::new)
                .ok_or_else(|| EventLogError::Database(format!("bad account number {next}")))?;
            let event = AccountEvent::Joined { number };
            let joined = self
                .client
                .execute_unrepeated(
                    "WITH e AS (
                       INSERT INTO elrio_account_events (ts_ms, payload) VALUES ($6, $7)
                       RETURNING seq, ts_ms)
                     INSERT INTO elrio_accounts
                       (number, role, email, name, issuer, subject, created_ms, seq)
                     SELECT $1, 'member', $2, $3, $4, $5, ts_ms, seq FROM e",
                    &[
                        &next,
                        &email,
                        &name,
                        &issuer,
                        &subject,
                        &crate::live::now_ms(),
                        &serde_json::to_value(&event)?,
                    ],
                )
                .await;
            match joined {
                Ok(_) => {
                    return Ok(Account {
                        number,
                        name,
                        email,
                        role: Role::Member,
                        removed: false,
                    });
                }
                Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => {
                    if self.find_email(&email).await?.is_some() {
                        return Err(refused(format!("{email} is already on the list")));
                    }
                }
                Err(e) => return Err(db(e)),
            }
        }
        Err(EventLogError::Database(
            "could not number the account after 100 tries".into(),
        ))
    }

    /// Starts a login for a person, and returns its token, which is never
    /// stored.
    pub async fn start_login(&self, number: AccountNumber) -> Result<String> {
        self.start_login_at(number, crate::live::now_ms()).await
    }

    pub async fn start_login_at(&self, number: AccountNumber, now_ms: i64) -> Result<String> {
        self.current(number).await?;
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|e| EventLogError::Database(format!("no random numbers: {e}")))?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.client
            .execute_unrepeated(
                "INSERT INTO elrio_logins (token_hash, account, created_ms, expires_ms)
                 VALUES ($1, $2, $3, $4)",
                &[
                    &hash(&token),
                    &number_i64(number),
                    &now_ms,
                    &(now_ms + LOGIN_LIFE_MS),
                ],
            )
            .await
            .map_err(db)?;
        Ok(token)
    }

    /// The person a login belongs to, while it lasts and they are not
    /// removed.
    pub async fn login(&self, token: &str) -> Result<Option<Account>> {
        self.login_at(token, crate::live::now_ms()).await
    }

    pub async fn login_at(&self, token: &str, now_ms: i64) -> Result<Option<Account>> {
        let row = self
            .client
            .query_opt(
                "SELECT a.number, a.name, a.email, a.role, a.removed_ms IS NOT NULL
                 FROM elrio_logins l JOIN elrio_accounts a ON a.number = l.account
                 WHERE l.token_hash = $1 AND l.expires_ms > $2 AND a.removed_ms IS NULL",
                &[&hash(token), &now_ms],
            )
            .await
            .map_err(db)?;
        row.as_ref().map(account_row).transpose()
    }

    /// Ends a login, and any that have lapsed.
    pub async fn end_login(&self, token: &str) -> Result<()> {
        self.client
            .execute(
                "DELETE FROM elrio_logins WHERE token_hash = $1 OR expires_ms <= $2",
                &[&hash(token), &crate::live::now_ms()],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Makes a key for an agent acting for this person, and returns it with
    /// the key itself, which is never stored.
    pub async fn make_key(
        &self,
        number: AccountNumber,
        agent: &str,
        by: Actor,
    ) -> Result<(AgentKey, String)> {
        self.make_key_at(number, agent, false, by, crate::live::now_ms())
            .await
    }

    pub async fn make_key_at(
        &self,
        number: AccountNumber,
        agent: &str,
        as_person: bool,
        by: Actor,
        now_ms: i64,
    ) -> Result<(AgentKey, String)> {
        let agent = check_agent(agent, as_person)?;
        let id = random_hex(8)?;
        let token = format!("{KEY_PREFIX}{}", random_hex(32)?);
        let event = AccountEvent::KeyMade {
            number,
            key: id.clone(),
            agent: agent.clone(),
            by,
            as_person,
        };
        let made = self
            .client
            .query_unrepeated(
                "WITH ok AS (
                   SELECT 1 FROM elrio_accounts WHERE number = $1 AND removed_ms IS NULL),
                 e AS (
                   INSERT INTO elrio_account_events (ts_ms, payload)
                   SELECT $2, $3 FROM ok RETURNING ts_ms)
                 INSERT INTO elrio_agent_keys (id, token_hash, account, agent, created_ms, expires_ms, as_person)
                 SELECT $4, $5, $1, $6, e.ts_ms, e.ts_ms + $7, $8 FROM e
                 RETURNING created_ms, expires_ms",
                &[
                    &number_i64(number),
                    &now_ms,
                    &serde_json::to_value(&event)?,
                    &id,
                    &hash(&token),
                    &agent,
                    &KEY_LIFE_MS,
                    &as_person,
                ],
            )
            .await
            .map_err(db)?;
        let Some(row) = made.first() else {
            return Err(refused(format!(
                "account {number} does not exist or was removed, so it makes no keys"
            )));
        };
        Ok((
            AgentKey {
                id,
                agent,
                created_ms: row.get(0),
                expires_ms: row.get(1),
                as_person,
            },
            token,
        ))
    }

    /// Hands a key for `agent` to the laptop that sent `challenge` through
    /// this person's browser (`elrio login --agent`): returns a code, which
    /// is never stored, for the browser to take to the laptop. Nothing is
    /// made until the laptop collects it with the verifier.
    pub async fn hand_off_key_at(
        &self,
        number: AccountNumber,
        agent: &str,
        as_person: bool,
        challenge: &str,
        now_ms: i64,
    ) -> Result<String> {
        let agent = check_agent(agent, as_person)?;
        if challenge.len() != 64 || !challenge.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(refused(
                "the laptop's challenge must be 64 hex characters: run elrio login again",
            ));
        }
        self.current(number).await?;
        let code = random_hex(32)?;
        self.client
            .execute_unrepeated(
                "WITH lapsed AS (DELETE FROM elrio_key_hand_offs WHERE expires_ms <= $5)
                 INSERT INTO elrio_key_hand_offs (code_hash, account, agent, challenge, expires_ms, as_person)
                 VALUES ($1, $2, $3, $4, $6, $7)",
                &[
                    &hash(&code),
                    &number_i64(number),
                    &agent,
                    &challenge.to_ascii_lowercase(),
                    &now_ms,
                    &(now_ms + HAND_OFF_LIFE_MS),
                    &as_person,
                ],
            )
            .await
            .map_err(db)?;
        Ok(code)
    }

    /// Makes the key a code stands for, if `verifier` matches its challenge
    /// and it has not lapsed. A code has one try: it is gone either way.
    pub async fn collect_key_at(
        &self,
        code: &str,
        verifier: &str,
        now_ms: i64,
    ) -> Result<Option<(AgentKey, String)>> {
        let row = self
            .client
            .query_unrepeated(
                "DELETE FROM elrio_key_hand_offs WHERE code_hash = $1
                 RETURNING account, agent, challenge, expires_ms, as_person",
                &[&hash(code)],
            )
            .await
            .map_err(db)?;
        let Some(row) = row.first() else {
            return Ok(None);
        };
        let (account, agent, wanted, expires_ms, as_person): (i64, String, String, i64, bool) =
            (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4));
        if expires_ms <= now_ms || challenge(verifier) != wanted {
            return Ok(None);
        }
        let number = u64::try_from(account)
            .ok()
            .and_then(AccountNumber::new)
            .ok_or_else(|| EventLogError::Corrupt {
                seq: -1,
                message: format!("bad account number {account}"),
            })?;
        let made = self
            .make_key_at(
                number,
                &agent,
                as_person,
                Actor::Account { account: number },
                now_ms,
            )
            .await?;
        Ok(Some(made))
    }

    /// A person's agents' keys, oldest first.
    pub async fn keys(&self, number: AccountNumber) -> Result<Vec<AgentKey>> {
        let rows = self
            .client
            .query(
                "SELECT id, agent, created_ms, expires_ms, as_person FROM elrio_agent_keys
                 WHERE account = $1 ORDER BY created_ms, id",
                &[&number_i64(number)],
            )
            .await
            .map_err(db)?;
        Ok(rows
            .iter()
            .map(|r| AgentKey {
                id: r.get(0),
                agent: r.get(1),
                created_ms: r.get(2),
                expires_ms: r.get(3),
                as_person: r.get(4),
            })
            .collect())
    }

    /// Cancels one of a person's keys, which stops working at once.
    pub async fn cancel_key(&self, number: AccountNumber, id: &str, by: Actor) -> Result<()> {
        let event = AccountEvent::KeyCancelled {
            number,
            key: id.to_owned(),
            by,
        };
        let cancelled = self
            .client
            .execute_unrepeated(
                "WITH gone AS (
                   DELETE FROM elrio_agent_keys WHERE account = $1 AND id = $2 RETURNING id)
                 INSERT INTO elrio_account_events (ts_ms, payload)
                 SELECT $3, $4 FROM gone",
                &[
                    &number_i64(number),
                    &id,
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await
            .map_err(db)?;
        if cancelled == 0 {
            return Err(refused(format!("account {number} has no key {id}")));
        }
        Ok(())
    }

    /// The person a key acts for, and the key, while it lasts and the
    /// person is not removed.
    pub async fn key(&self, token: &str) -> Result<Option<(Account, AgentKey)>> {
        Ok(
            match self.check_key_at(token, crate::live::now_ms()).await? {
                KeyCheck::Works(account, key) => Some((account, key)),
                KeyCheck::Ended(_) | KeyCheck::Unknown => None,
            },
        )
    }

    /// What a key is at `now_ms`.
    pub async fn check_key_at(&self, token: &str, now_ms: i64) -> Result<KeyCheck> {
        let row = self
            .client
            .query_opt(
                "SELECT a.number, a.name, a.email, a.role, a.removed_ms IS NOT NULL,
                        k.id, k.agent, k.created_ms, k.expires_ms, k.as_person
                 FROM elrio_agent_keys k JOIN elrio_accounts a ON a.number = k.account
                 WHERE k.token_hash = $1 AND a.removed_ms IS NULL",
                &[&hash(token)],
            )
            .await
            .map_err(db)?;
        let Some(r) = row else {
            return Ok(KeyCheck::Unknown);
        };
        let key = AgentKey {
            id: r.get(5),
            agent: r.get(6),
            created_ms: r.get(7),
            expires_ms: r.get(8),
            as_person: r.get(9),
        };
        Ok(if key.expires_ms <= now_ms {
            KeyCheck::Ended(key)
        } else {
            KeyCheck::Works(account_row(&r)?, key)
        })
    }
}

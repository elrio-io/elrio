//! Accounts and logins (ARCHITECTURE.md §19): logins last 7 days, end on
//! signing out or removal, and are never stored readable; the accounts'
//! history holds no names or emails.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use core_types::account::Role;
use core_types::reuse::Actor;
use engine::accounts::LOGIN_LIFE_MS;
use engine::eventlog::EventLog;

async fn raw(db: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    client
}

#[tokio::test]
async fn a_login_ends_after_7_days_or_on_signing_out() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let accounts = log.accounts();
    let priya = accounts
        .add(
            "Priya@Example.com",
            "Priya Shah",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    assert_eq!(priya.email, "priya@example.com");
    let start = 1_800_000_000_000;
    let token = accounts.start_login_at(priya.number, start).await.unwrap();
    let day = 24 * 60 * 60 * 1000;
    assert_eq!(LOGIN_LIFE_MS, 7 * day);
    let during = accounts
        .login_at(&token, start + 7 * day - 1)
        .await
        .unwrap();
    assert_eq!(during.map(|p| p.number), Some(priya.number));
    assert_eq!(
        accounts.login_at(&token, start + 7 * day).await.unwrap(),
        None
    );
    assert_eq!(accounts.login_at("not-a-login", start).await.unwrap(), None);

    // Signing out ends it at once.
    let token = accounts.start_login(priya.number).await.unwrap();
    assert!(accounts.login(&token).await.unwrap().is_some());
    accounts.end_login(&token).await.unwrap();
    assert_eq!(accounts.login(&token).await.unwrap(), None);
}

#[tokio::test]
async fn logins_are_never_stored_readable() {
    let db = testkit::fresh_db();
    let log = EventLog::connect(&db).await.unwrap();
    let accounts = log.accounts();
    let priya = accounts
        .add(
            "priya@example.com",
            "Priya Shah",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Launch,
            Actor::Operator,
        )
        .await
        .unwrap();
    let token = accounts.start_login(priya.number).await.unwrap();
    assert_eq!(token.len(), 64, "32 random bytes");
    let client = raw(&db).await;
    let stored: Vec<String> = client
        .query("SELECT token_hash FROM elrio_logins", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(stored.len(), 1);
    assert_ne!(stored[0], token);
    assert!(!stored[0].contains(&token));

    // The history names nobody: numbers and roles only.
    accounts
        .set_role(
            sam.number,
            Role::Member,
            Actor::Account {
                account: priya.number,
            },
        )
        .await
        .unwrap();
    let history: Vec<String> = client
        .query("SELECT payload::text FROM elrio_account_events", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(history.len(), 3);
    for event in &history {
        for personal in ["priya", "Priya", "Shah", "sam", "Okafor", "example.com"] {
            assert!(!event.contains(personal), "{event} names {personal}");
        }
    }
    // And it cannot be changed.
    assert!(
        client
            .execute("UPDATE elrio_account_events SET ts_ms = 0", &[])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn removing_a_person_ends_their_logins_and_the_last_admin_stays() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let accounts = log.accounts();
    let priya = accounts
        .add(
            "priya@example.com",
            "Priya Shah",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Launch,
            Actor::Operator,
        )
        .await
        .unwrap();
    let token = accounts.start_login(sam.number).await.unwrap();
    accounts.remove(sam.number, Actor::Operator).await.unwrap();
    assert_eq!(accounts.login(&token).await.unwrap(), None);
    assert!(accounts.start_login(sam.number).await.is_err());
    // A removed person's email can be added again, as a new account.
    let again = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Member,
            Actor::Operator,
        )
        .await
        .unwrap();
    assert_ne!(again.number, sam.number);

    assert!(
        accounts
            .remove(priya.number, Actor::Operator)
            .await
            .is_err()
    );
    assert!(
        accounts
            .set_role(priya.number, Role::Launch, Actor::Operator)
            .await
            .is_err()
    );
    accounts
        .set_role(again.number, Role::Admin, Actor::Operator)
        .await
        .unwrap();
    accounts
        .set_role(priya.number, Role::Launch, Actor::Operator)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_sign_in_is_matched_by_checked_email_then_by_identity() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let accounts = log.accounts();
    let priya = accounts
        .add(
            "priya@example.com",
            "Priya Shah",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    let iss = "https://login.example.com";
    // An unchecked email is not enough.
    assert_eq!(
        accounts
            .signed_in(iss, "p-1", Some("priya@example.com"), false)
            .await
            .unwrap(),
        None
    );
    let first = accounts
        .signed_in(iss, "p-1", Some("PRIYA@example.com"), true)
        .await
        .unwrap();
    assert_eq!(first.map(|p| p.number), Some(priya.number));
    // From then on by identity, whatever the email says now.
    let later = accounts
        .signed_in(iss, "p-1", Some("priya.shah@other.com"), false)
        .await
        .unwrap();
    assert_eq!(later.map(|p| p.number), Some(priya.number));
    // Someone else claiming her email is not her.
    assert_eq!(
        accounts
            .signed_in(iss, "p-2", Some("priya@example.com"), true)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn agents_keys_are_never_stored_readable() {
    let db = testkit::fresh_db();
    let log = EventLog::connect(&db).await.unwrap();
    let accounts = log.accounts();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    let (key, token) = accounts
        .make_key(
            sam.number,
            "claude-code",
            Actor::Account {
                account: sam.number,
            },
        )
        .await
        .unwrap();
    assert!(token.starts_with("elrio_key_"), "{token}");
    assert_eq!(token.len(), "elrio_key_".len() + 64, "32 random bytes");
    assert_eq!(key.agent, "claude-code");
    let (who, used) = accounts.key(&token).await.unwrap().expect("the key works");
    assert_eq!((who.number, used.id.clone()), (sam.number, key.id.clone()));
    let client = raw(&db).await;
    let stored: Vec<String> = client
        .query("SELECT token_hash FROM elrio_agent_keys", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].contains(&token[10..]), "{stored:?}");
    // The history names the key and the agent, never the token.
    let history: Vec<String> = client
        .query("SELECT payload::text FROM elrio_account_events", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(
        history
            .iter()
            .any(|e| e.contains("key_made") && e.contains("claude-code")),
        "{history:?}"
    );
    assert!(
        history.iter().all(|e| !e.contains(&token[10..])),
        "{history:?}"
    );
}

#[tokio::test]
async fn a_cancelled_key_stops_working() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let accounts = log.accounts();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    let by = Actor::Account {
        account: sam.number,
    };
    let (one, token) = accounts
        .make_key(sam.number, "claude-code", by.clone())
        .await
        .unwrap();
    let (_, other) = accounts
        .make_key(sam.number, "cursor", by.clone())
        .await
        .unwrap();
    let names: Vec<String> = accounts
        .keys(sam.number)
        .await
        .unwrap()
        .into_iter()
        .map(|k| k.agent)
        .collect();
    assert_eq!(names, ["claude-code", "cursor"]);
    accounts
        .cancel_key(sam.number, &one.id, by.clone())
        .await
        .unwrap();
    assert!(accounts.key(&token).await.unwrap().is_none());
    assert!(
        accounts.key(&other).await.unwrap().is_some(),
        "only that key"
    );
    assert!(
        accounts.cancel_key(sam.number, &one.id, by).await.is_err(),
        "already cancelled"
    );
    assert!(accounts.key("elrio_key_not-a-key").await.unwrap().is_none());
}

#[tokio::test]
async fn a_removed_person_cannot_log_in_and_their_agents_keys_stop_working() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let accounts = log.accounts();
    accounts
        .add(
            "priya@example.com",
            "Priya Shah",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Launch,
            Actor::Operator,
        )
        .await
        .unwrap();
    let login = accounts.start_login(sam.number).await.unwrap();
    let (_, key) = accounts
        .make_key(
            sam.number,
            "claude-code",
            Actor::Account {
                account: sam.number,
            },
        )
        .await
        .unwrap();
    accounts.remove(sam.number, Actor::Operator).await.unwrap();
    assert_eq!(accounts.login(&login).await.unwrap(), None);
    assert!(accounts.key(&key).await.unwrap().is_none());
    assert!(accounts.keys(sam.number).await.unwrap().is_empty());
    assert!(
        accounts
            .make_key(sam.number, "claude-code", Actor::Operator)
            .await
            .is_err(),
        "a removed person makes no keys"
    );
}

#[tokio::test]
async fn a_key_handed_to_a_laptop_is_collected_once_with_its_verifier_within_5_minutes() {
    use engine::accounts::{HAND_OFF_LIFE_MS, challenge};
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let accounts = log.accounts();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    assert_eq!(HAND_OFF_LIFE_MS, 5 * 60 * 1000);
    let start = 1_800_000_000_000;
    let verifier = "a".repeat(64);
    let code = accounts
        .hand_off_key_at(
            sam.number,
            "claude-code",
            false,
            &challenge(&verifier),
            start,
        )
        .await
        .unwrap();
    // A wrong verifier gets nothing, and uses up the code.
    assert!(
        accounts
            .collect_key_at(&code, &"b".repeat(64), start + 1)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        accounts
            .collect_key_at(&code, &verifier, start + 2)
            .await
            .unwrap()
            .is_none(),
        "one try only"
    );
    // The right verifier, in time: a key for the agent, acting for Sam.
    let code = accounts
        .hand_off_key_at(
            sam.number,
            "claude-code",
            false,
            &challenge(&verifier),
            start,
        )
        .await
        .unwrap();
    let (key, token) = accounts
        .collect_key_at(&code, &verifier, start + HAND_OFF_LIFE_MS - 1)
        .await
        .unwrap()
        .expect("a key");
    assert_eq!(key.agent, "claude-code");
    let (person, _) = accounts.key(&token).await.unwrap().expect("it works");
    assert_eq!(person.number, sam.number);
    assert!(
        accounts
            .collect_key_at(&code, &verifier, start + 3)
            .await
            .unwrap()
            .is_none(),
        "collected once"
    );
    // Too late.
    let code = accounts
        .hand_off_key_at(
            sam.number,
            "claude-code",
            false,
            &challenge(&verifier),
            start,
        )
        .await
        .unwrap();
    assert!(
        accounts
            .collect_key_at(&code, &verifier, start + HAND_OFF_LIFE_MS)
            .await
            .unwrap()
            .is_none()
    );
    // A challenge must look like one.
    assert!(
        accounts
            .hand_off_key_at(sam.number, "claude-code", false, "short", start)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_key_handed_to_a_laptop_is_never_stored_readable() {
    use engine::accounts::challenge;
    let db = testkit::fresh_db();
    let log = EventLog::connect(&db).await.unwrap();
    let accounts = log.accounts();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    let verifier = "c".repeat(64);
    let code = accounts
        .hand_off_key_at(sam.number, "claude-code", false, &challenge(&verifier), 1)
        .await
        .unwrap();
    let rows = raw(&db)
        .await
        .query(
            "SELECT row_to_json(h)::text FROM elrio_key_hand_offs h",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let row: String = rows[0].get(0);
    assert!(!row.contains(&code), "{row}");
    assert!(!row.contains(&verifier), "{row}");
}

#[test]
fn a_challenge_is_the_verifiers_blake3_hash() {
    // The browser tests (ui/tests/agents.spec.ts) use this pair.
    assert_eq!(
        engine::accounts::challenge(&"d".repeat(64)),
        "7642afe1579e07532af8732e0c964440f728f74803528d7c40ef7c6cadbc1406"
    );
}

#[tokio::test]
async fn an_agents_key_lasts_30_days() {
    use engine::accounts::{KEY_LIFE_MS, KeyCheck};
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let accounts = log.accounts();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    assert_eq!(KEY_LIFE_MS, 30 * 24 * 60 * 60 * 1000);
    let start = 1_800_000_000_000;
    let by = Actor::Account {
        account: sam.number,
    };
    let (key, token) = accounts
        .make_key_at(sam.number, "claude-code", false, by, start)
        .await
        .unwrap();
    assert_eq!(key.expires_ms, start + KEY_LIFE_MS);
    assert!(matches!(
        accounts
            .check_key_at(&token, start + KEY_LIFE_MS - 1)
            .await
            .unwrap(),
        KeyCheck::Works(..)
    ));
    // Ended: it says when, and for which agent, so the person can make
    // another.
    match accounts
        .check_key_at(&token, start + KEY_LIFE_MS)
        .await
        .unwrap()
    {
        KeyCheck::Ended(k) => {
            assert_eq!(k.agent, "claude-code");
            assert_eq!(k.expires_ms, start + KEY_LIFE_MS);
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        accounts
            .check_key_at("elrio_key_nope", start)
            .await
            .unwrap(),
        KeyCheck::Unknown
    ));
    // Still listed, with its end, until the person cancels it.
    let listed = accounts.keys(sam.number).await.unwrap();
    assert_eq!(listed[0].expires_ms, start + KEY_LIFE_MS);
}

#[tokio::test]
async fn keys_made_before_keys_ended_last_30_days_from_the_upgrade() {
    use engine::accounts::KEY_LIFE_MS;
    let db = testkit::fresh_db();
    let log = EventLog::connect(&db).await.unwrap();
    let accounts = log.accounts();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    let (_, token) = accounts
        .make_key(
            sam.number,
            "claude-code",
            Actor::Account {
                account: sam.number,
            },
        )
        .await
        .unwrap();
    // As a key made before keys ended.
    raw(&db)
        .await
        .batch_execute(
            "UPDATE elrio_agent_keys SET expires_ms = NULL; DROP TABLE elrio_schema_changes, elrio_version_images",
        )
        .await
        .unwrap();
    let before = engine::live::now_ms();
    engine::db::migrate(&db).await.unwrap();
    let log = EventLog::connect(&db).await.unwrap();
    let (_, key) = log.accounts().key(&token).await.unwrap().expect("works");
    assert!(key.expires_ms >= before + KEY_LIFE_MS, "{key:?}");
    assert!(key.expires_ms <= engine::live::now_ms() + KEY_LIFE_MS);
}

#[tokio::test]
async fn a_command_line_key_acts_as_its_person_and_no_agent_takes_its_name() {
    use engine::accounts::{COMMAND_LINE, KeyCheck};
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let accounts = log.accounts();
    let sam = accounts
        .add(
            "sam@example.com",
            "Sam Okafor",
            Role::Admin,
            Actor::Operator,
        )
        .await
        .unwrap();
    let by = Actor::Account {
        account: sam.number,
    };
    let start = 1_800_000_000_000;
    // Whatever name is asked for, the command line's key is called so.
    let (key, token) = accounts
        .make_key_at(sam.number, "anything", true, by.clone(), start)
        .await
        .unwrap();
    assert_eq!(key.agent, COMMAND_LINE);
    assert!(key.as_person);
    match accounts.check_key_at(&token, start).await.unwrap() {
        KeyCheck::Works(who, k) => {
            assert_eq!(who.number, sam.number);
            assert!(k.as_person);
        }
        other => panic!("{other:?}"),
    }
    assert!(accounts.keys(sam.number).await.unwrap()[0].as_person);
    // An agent cannot pass itself off as the command line.
    let err = accounts
        .make_key_at(sam.number, COMMAND_LINE, false, by, start)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not an agent"), "{err}");
}

//! `elrio accounts` (ARCHITECTURE.md §19): the accounts that may log in to a
//! server with logins, and their roles.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Command, Output};

struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Sandbox {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            db: testkit::fresh_db(),
        }
    }

    fn elrio(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args([
                "--store",
                self.dir.path().join("store").to_str().unwrap(),
                "--db",
                &self.db,
            ])
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(!out.status.success(), "{args:?} should fail");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }
}

#[test]
fn the_first_account_must_be_an_admin() {
    let sb = Sandbox::new();
    assert!(sb.ok(&["accounts"]).starts_with("Nobody yet."));
    let err = sb.fails(&["accounts", "add", "sam@example.com", "--name", "Sam Okafor"]);
    assert!(err.contains("the first account must be an admin"), "{err}");
    let out = sb.ok(&[
        "accounts",
        "add",
        "priya@example.com",
        "--name",
        "Priya Shah",
        "--role",
        "admin",
    ]);
    assert_eq!(
        out,
        "Added Priya Shah (priya@example.com) as account 1, an admin.\n"
    );
}

#[test]
fn accounts_are_added_listed_and_given_roles() {
    let sb = Sandbox::new();
    sb.ok(&[
        "accounts",
        "add",
        "priya@example.com",
        "--name",
        "Priya Shah",
        "--role",
        "admin",
    ]);
    let out = sb.ok(&[
        "accounts",
        "add",
        "Sam@Example.com",
        "--name",
        "Sam Okafor",
        "--role",
        "launch",
    ]);
    assert_eq!(
        out,
        "Added Sam Okafor (sam@example.com) as account 2, with the role launch.\n"
    );
    // Member by default; an email is on the list once.
    sb.ok(&["accounts", "add", "lee@example.com", "--name", "Lee Park"]);
    let err = sb.fails(&["accounts", "add", "sam@example.com", "--name", "Sam"]);
    assert!(err.contains("already on the list"), "{err}");
    let err = sb.fails(&["accounts", "add", "not-an-email", "--name", "X"]);
    assert!(err.contains("is not an email address"), "{err}");

    assert_eq!(
        sb.ok(&["accounts"]),
        "1  Priya Shah  priya@example.com  admin\n\
         2  Sam Okafor  sam@example.com    launch\n\
         3  Lee Park    lee@example.com    member\n"
    );
    assert_eq!(
        sb.ok(&["accounts", "role", "sam@example.com", "member"]),
        "Sam Okafor (account 2) now has the role member.\n"
    );
    assert_eq!(
        sb.ok(&["accounts", "role", "3", "admin"]),
        "Lee Park (account 3) is now an admin.\n"
    );
    assert_eq!(
        sb.ok(&["accounts", "remove", "2"]),
        "Removed Sam Okafor (account 2): they can no longer log in.\n"
    );
    let list = sb.ok(&["accounts"]);
    assert!(
        list.contains("2  Sam Okafor  sam@example.com    removed"),
        "{list}"
    );
    let json: serde_json::Value = serde_json::from_str(&sb.ok(&["--json", "accounts"])).unwrap();
    assert_eq!(json[1]["removed"], true);
    assert_eq!(json[2]["role"], "admin");
}

#[test]
fn the_last_admin_cannot_be_removed_or_given_another_role() {
    let sb = Sandbox::new();
    sb.ok(&[
        "accounts",
        "add",
        "priya@example.com",
        "--name",
        "Priya Shah",
        "--role",
        "admin",
    ]);
    let err = sb.fails(&["accounts", "remove", "priya@example.com"]);
    assert!(err.contains("Priya Shah is the last admin"), "{err}");
    let err = sb.fails(&["accounts", "role", "1", "launch"]);
    assert!(err.contains("there must always be one"), "{err}");
    // With a second admin, either can go.
    sb.ok(&[
        "accounts",
        "add",
        "lee@example.com",
        "--name",
        "Lee Park",
        "--role",
        "admin",
    ]);
    sb.ok(&["accounts", "role", "1", "launch"]);
    let err = sb.fails(&["accounts", "remove", "2"]);
    assert!(err.contains("Lee Park is the last admin"), "{err}");
}

#[test]
fn a_new_server_machine_does_not_add_the_first_admin_again() {
    let sb = Sandbox::new();
    let first = [
        "accounts",
        "add",
        "priya@example.com",
        "--name",
        "Priya Shah",
        "--role",
        "admin",
        "--if-no-admin",
    ];
    assert_eq!(
        sb.ok(&first),
        "Added Priya Shah (priya@example.com) as account 1, an admin.\n"
    );
    // Another admin takes over, and removes the first.
    sb.ok(&[
        "accounts",
        "add",
        "lee@example.com",
        "--name",
        "Lee Park",
        "--role",
        "admin",
    ]);
    sb.ok(&["accounts", "remove", "priya@example.com"]);
    let before = sb.ok(&["accounts"]);
    // An upgrade makes a new server machine, which sets itself up the same.
    assert_eq!(
        sb.ok(&first),
        "There is an admin already: nobody was added.\n"
    );
    assert_eq!(sb.ok(&["accounts"]), before);
}

//! Launches that wait (ARCHITECTURE.md §6.7).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use core_types::ids::RunId;
use engine::eventlog::EventLog;

#[tokio::test]
async fn a_waiting_launch_is_in_the_hands_of_one_server_until_it_ends() {
    let db = testkit::fresh_db();
    let one = EventLog::connect(&db).await.unwrap();
    let two = EventLog::connect(&db).await.unwrap();
    let (run, other) = (RunId::new(), RunId::new());
    assert!(one.waiting_launches().claim(run).await.unwrap());
    assert!(!two.waiting_launches().claim(run).await.unwrap());
    assert!(two.waiting_launches().claim(other).await.unwrap());
    one.waiting_launches().release(run).await.unwrap();
    assert!(two.waiting_launches().claim(run).await.unwrap());
    // Its server ends without letting go, as when its machine is removed.
    drop(two);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !one.waiting_launches().claim(run).await.unwrap() {
        assert!(std::time::Instant::now() < deadline, "still taken");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

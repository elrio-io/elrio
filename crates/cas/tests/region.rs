//! Where elrio finds a bucket that is in another region than `AWS_REGION`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use testkit::s3_stand_in::{Bucket, S3StandIn};

const FILE: &str = "s3://lab-data/a.txt";

/// Whether this process is the one that [`again_with`] started.
fn is_child() -> bool {
    std::env::var_os("ELRIO_TEST_REGION_CHILD").is_some()
}

/// Runs the test `name` again in a process of its own, since the variables
/// hold for a whole process. S3 is too busy to say where the bucket is the
/// first `busy` times.
fn again_with(name: &str, busy: usize, own_region: &str) {
    let bucket = Bucket {
        region: "eu-west-1",
        key: "ELRIO",
        files: [("a.txt", "a\n")].into(),
    };
    let s3 = S3StandIn::start_busy([("lab-data", bucket)].into(), busy);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture"])
        .env("ELRIO_TEST_REGION_CHILD", "1")
        .env("AWS_ENDPOINT_URL", &s3.address)
        .env("AWS_ALLOW_HTTP", "true")
        .env("AWS_ACCESS_KEY_ID", "ELRIO")
        .env("AWS_SECRET_ACCESS_KEY", "test")
        .env("AWS_REGION", own_region)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

#[tokio::test]
async fn a_bucket_is_asked_again_where_it_is_after_s3_did_not_say() {
    if !is_child() {
        let name = "a_bucket_is_asked_again_where_it_is_after_s3_did_not_say";
        return again_with(name, 5, "us-east-1");
    }
    let sources = cas::S3Sources::default();
    // S3 is busy for longer than elrio waits, so this asks the wrong region.
    sources.head_async(FILE).await.unwrap_err();
    assert_eq!(sources.head_async(FILE).await.unwrap().size, 2);
}

#[tokio::test]
async fn where_s3_never_says_where_a_bucket_is_only_the_first_file_waits() {
    if !is_child() {
        let name = "where_s3_never_says_where_a_bucket_is_only_the_first_file_waits";
        return again_with(name, usize::MAX, "eu-west-1");
    }
    let head = async || cas::S3Sources::default().head_async(FILE).await.unwrap();
    head().await;
    let begun = std::time::Instant::now();
    head().await;
    assert!(begun.elapsed().as_secs() < 2, "it asked again");
}

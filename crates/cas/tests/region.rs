//! Where elrio finds a bucket that is in another region than `AWS_REGION`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use testkit::s3_stand_in::{Bucket, S3StandIn};

/// The variables hold for a whole process, so this test runs itself again in
/// one of its own.
#[tokio::test]
async fn a_bucket_is_asked_again_where_it_is_after_s3_did_not_say() {
    const FILE: &str = "s3://lab-data/a.txt";
    if std::env::var_os("ELRIO_TEST_REGION_CHILD").is_some() {
        let sources = cas::S3Sources::default();
        // S3 is busy for longer than elrio waits, so this asks the wrong region.
        sources.head_async(FILE).await.unwrap_err();
        assert_eq!(sources.head_async(FILE).await.unwrap().size, 2);
        return;
    }
    let bucket = Bucket {
        region: "eu-west-1",
        key: "ELRIO",
        files: [("a.txt", "a\n")].into(),
    };
    let s3 = S3StandIn::start_busy([("lab-data", bucket)].into(), 5);
    let name = "a_bucket_is_asked_again_where_it_is_after_s3_did_not_say";
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture"])
        .env("ELRIO_TEST_REGION_CHILD", "1")
        .env("AWS_ENDPOINT_URL", &s3.address)
        .env("AWS_ALLOW_HTTP", "true")
        .env("AWS_ACCESS_KEY_ID", "ELRIO")
        .env("AWS_SECRET_ACCESS_KEY", "test")
        .env("AWS_REGION", "us-east-1")
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

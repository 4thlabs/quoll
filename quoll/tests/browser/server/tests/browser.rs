//! quoll's client in a real browser: a headless Chrome opens the page that `a` serves, which runs its checks against
//! `a` and `b` and posts their outcomes. `run.sh` builds the page, then runs this test with `CHROME` set to the
//! browser.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// The checks of the page, in the order it runs them.
const CHECKS: &[&str] = &[
    "json_call",
    "typed_404",
    "response_head",
    "request_id",
    "retry",
    "timeout_of_a_call_on_a_slow_head",
    "timeout_of_a_call_on_a_trickling_body",
    "timeout_middleware_on_a_slow_head",
    "timeout_middleware_on_a_trickling_body",
    "longest_timeout_on_a_plain_route",
    "longest_timeout_on_a_stream",
    "follow_reconnects",
    "follow_with_the_longest_wait",
    "follow_through_a_cut",
    "traced",
    "json_lines",
    "byte_stream_of_the_page",
    "byte_stream_of_another_origin",
    "byte_stream_after_a_redirect",
    "bearer_from",
    "dropped_call",
    "unreachable_server",
    "query_key",
    "query_key_of_a_failed_call",
    "userinfo_of_a_failed_call",
    "userinfo_as_basic",
    "redirect_to_another_origin",
    "redirect_to_the_same_origin",
    "cookie_written_by_the_page",
    "cookie_set_by_the_server",
    "user_agent",
];

/// How long the page has for all its checks: they take a few seconds.
const DEADLINE: Duration = Duration::from_secs(120);

#[tokio::test(flavor = "multi_thread")]
async fn the_client_runs_in_a_browser() {
    let chrome = std::env::var("CHROME").expect("`CHROME` names the browser: run `run.sh`");
    let page = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../page");

    assert!(
        page.join("pkg/page.js").is_file(),
        "the page is not built: run `run.sh`"
    );

    let servers = server::start(&page).await;
    let profile = tempfile::tempdir().expect("a directory for the browser's profile");
    let mut browser = Command::new(chrome)
        .args([
            "--headless",
            "--no-sandbox",
            "--disable-gpu",
            "--enable-logging=stderr",
            "--v=0",
        ])
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .arg(format!("http://{}/", servers.a))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("the browser starts");
    let mut stderr = browser.stderr.take().expect("the browser's stderr");
    let said = tokio::spawn(async move {
        let mut said = Vec::new();
        let _ = stderr.read_to_end(&mut said).await;

        String::from_utf8_lossy(&said).into_owned()
    });

    let outcomes = tokio::time::timeout(DEADLINE, servers.outcomes).await;

    // The browser's stderr ends once it is gone.
    let _ = browser.kill().await;
    let said = said.await.unwrap_or_default();

    let Ok(Ok(outcomes)) = outcomes else {
        panic!("the page posted no outcome within {DEADLINE:?}; the browser said:\n{said}");
    };

    for outcome in &outcomes {
        match (&outcome.error, &outcome.fact) {
            (Some(error), _) => println!("{}: FAILED: {error}", outcome.name),
            (None, Some(fact)) => println!("{}: ok: {fact}", outcome.name),
            (None, None) => println!("{}: ok", outcome.name),
        }
    }

    let names: Vec<&str> = outcomes
        .iter()
        .map(|outcome| outcome.name.as_str())
        .collect();
    let failed: Vec<&str> = outcomes
        .iter()
        .filter(|outcome| outcome.error.is_some())
        .map(|outcome| outcome.name.as_str())
        .collect();

    assert_eq!(names, CHECKS, "the page ran other checks");
    assert!(
        failed.is_empty(),
        "the checks {failed:?} failed; the browser said:\n{said}"
    );
}

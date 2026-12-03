//! The command line run as a user runs it: a process of its own, bound in time, so that one that does not end fails
//! its test rather than hang it.

use std::process::{Output, Stdio};
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// The command line with `args`, its standard streams piped, killed when its child is dropped.
pub(crate) fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_docker-cli"));

    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// Runs `command` to its end within `bound`, `input` its standard input: its output, whatever its code.
pub(crate) async fn run(mut command: Command, input: &[u8], bound: Duration) -> Output {
    let mut child = command.spawn().expect("the command line runs");
    let mut stdin = child.stdin.take().expect("piped");

    stdin.write_all(input).await.expect("the input");
    drop(stdin);

    tokio::time::timeout(bound, child.wait_with_output())
        .await
        .expect("the command line ends")
        .expect("the command line runs")
}

/// The standard output of a command that succeeded. One that failed fails the test with its code and its standard
/// error.
#[track_caller]
pub(crate) fn succeeded(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    String::from_utf8(output.stdout.clone()).expect("UTF-8")
}

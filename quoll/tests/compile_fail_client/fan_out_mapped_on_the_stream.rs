// A fan-out whose calls a `.map` of the stream makes, with a closure that borrows each item, is not `Send`: rustc cannot
// prove it for every lifetime of the item, rust-lang/rust#64552, with or without quoll. The client guide collects the
// calls into a `Vec` first, as `tests/fan_out.rs` does. rustc's help, a type on the closure's argument, does not make
// it compile.
//
// The `.stderr` is rustc's own message, which a new toolchain may word otherwise, or stop giving once rustc fixes the
// bug: read its diff, accept it with `TRYBUILD=overwrite`, and simplify the guide's section if this case compiles.

use futures_util::{StreamExt, TryStreamExt, stream};

quoll::api! {
    pub api Api = "/api";

    pub group Repos {
        GET "/repos/{owner}/{name}/runs" => runs(owner: &str, name: &str) -> Vec<String>;
    }
}

async fn every_run(
    api: &ApiClient,
    repositories: &[(String, String)],
) -> quoll::Result<Vec<String>> {
    let repos = api.repos();

    stream::iter(repositories)
        .map(|(owner, name)| repos.runs(owner, name).into_future())
        .buffer_unordered(8)
        .try_concat()
        .await
}

fn spawned(api: ApiClient, repositories: Vec<(String, String)>) {
    tokio::spawn(async move { every_run(&api, &repositories).await });
}

fn main() {
    let _ = spawned;
}

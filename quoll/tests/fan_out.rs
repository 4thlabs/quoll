//! A fan-out of calls whose arguments the contract borrows, with `buffer_unordered`, in a future that must be `Send`:
//! spawned on tokio, as a server's handler is. The calls are collected first, as the client guide writes them. Mapped
//! on the stream instead, the closure that makes them stays in the future's type, which rustc then refuses as not
//! `Send` for every lifetime: rust-lang/rust#64552. The guide's `compile_fail` block and
//! `compile_fail_client/fan_out_mapped_on_the_stream` keep that form.

#![cfg(all(feature = "server", feature = "client"))]

use futures_util::{StreamExt, stream};
use quoll::{Response, Result};

quoll::api! {
    pub api Api = "/api";

    pub group Repos {
        GET "/repos/{owner}/{name}/runs" => runs(owner: &str, name: &str) -> Vec<String>;
    }
}

struct App;

impl ReposServer for App {
    async fn runs(&self, owner: String, name: String) -> Result<Response<Vec<String>>> {
        Ok(Response::new(vec![format!("{owner}/{name}")]))
    }
}

/// How many calls run at once.
const CONCURRENT_CALLS: usize = 8;

/// The full names of the repositories, `owner/name`.
fn repositories() -> Vec<String> {
    (0..20).map(|index| format!("owner/repo-{index}")).collect()
}

/// The guide's form: the calls collected, then buffered.
async fn every_run(api: &ApiClient, repositories: &[String]) -> Vec<Result<Vec<String>>> {
    let repos = api.repos();
    let calls: Vec<_> = repositories
        .iter()
        .map(|repository| {
            let (owner, name) = repository.split_once('/').expect("an owner and a name");

            repos.runs(owner, name).into_future()
        })
        .collect();

    stream::iter(calls)
        .buffer_unordered(CONCURRENT_CALLS)
        .collect()
        .await
}

/// The same through the group's trait, which a fake implements too.
async fn every_run_of(repos: &impl Repos, repositories: &[String]) -> Vec<Result<Vec<String>>> {
    let calls: Vec<_> = repositories
        .iter()
        .map(|repository| {
            let (owner, name) = repository.split_once('/').expect("an owner and a name");

            repos.runs(owner, name).into_future()
        })
        .collect();

    stream::iter(calls)
        .buffer_unordered(CONCURRENT_CALLS)
        .collect()
        .await
}

/// The client of a group, as an app's own calls borrow it.
struct Calls<'a, R> {
    repos: &'a R,
}

impl<R: Repos> Calls<'_, R> {
    /// An app's own `async fn` around a group's call, which borrows its repository.
    async fn runs(&self, repository: &str) -> Result<Vec<String>> {
        let (owner, name) = repository.split_once('/').expect("an owner and a name");

        self.repos.runs(owner, name).await
    }
}

/// The same, each call through an `async fn` of the app's.
async fn every_run_through(
    repos: &impl Repos,
    repositories: &[String],
) -> Vec<Result<Vec<String>>> {
    let calls = Calls { repos };
    let runs: Vec<_> = repositories
        .iter()
        .map(|repository| calls.runs(repository))
        .collect();

    stream::iter(runs)
        .buffer_unordered(CONCURRENT_CALLS)
        .collect()
        .await
}

/// The runs, sorted, as `buffer_unordered` gives them in the order they end.
fn sorted(results: Vec<Result<Vec<String>>>) -> Vec<String> {
    let mut runs: Vec<String> = results
        .into_iter()
        .flat_map(|runs| runs.expect("the server answers each repository"))
        .collect();

    runs.sort();
    runs
}

#[tokio::test]
async fn a_fan_out_of_borrowing_calls_is_send() {
    let url = quoll::test::spawn(Api::router(ApiServices { repos: App })).await;
    let api = Api::client(&url).expect("the url is the api's");
    let mut expected = repositories();

    expected.sort();

    let concrete = tokio::spawn({
        let api = api.clone();

        async move { every_run(&api, &repositories()).await }
    });
    let generic = tokio::spawn({
        let api = api.clone();

        async move { every_run_of(&api.repos(), &repositories()).await }
    });
    let through =
        tokio::spawn(async move { every_run_through(&api.repos(), &repositories()).await });

    assert_eq!(sorted(concrete.await.expect("joined")), expected);
    assert_eq!(sorted(generic.await.expect("joined")), expected);
    assert_eq!(sorted(through.await.expect("joined")), expected);
}

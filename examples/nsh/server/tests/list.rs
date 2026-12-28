use std::time::Duration;

use futures_util::StreamExt;
use list_api::{Answers, Api, ApiClient, Change, Item, Items, NewItem};
use reqwest::StatusCode;

/// The server on a free port, its answers with no wait between their pieces, and the real client.
async fn served() -> quoll::Result<ApiClient> {
    let url = quoll::test::spawn(list_server::router(Duration::ZERO)).await;

    Api::client(&url)
}

fn new_item(text: &str) -> NewItem {
    NewItem { text: text.into() }
}

#[tokio::test]
async fn an_added_item_is_on_the_list() -> anyhow::Result<()> {
    let api = served().await?;

    assert_eq!(api.items().list().await?, []);

    let added = api.items().add(new_item("Milk")).await?;

    assert_eq!(
        added,
        Item {
            id: 1,
            text: "Milk".into(),
            done: false,
        }
    );
    assert_eq!(api.items().list().await?, [added]);
    Ok(())
}

#[tokio::test]
async fn a_blank_item_is_refused() -> anyhow::Result<()> {
    let api = served().await?;

    for text in ["", " \n\t"] {
        let error = api.items().add(new_item(text)).await.unwrap_err();

        assert_eq!(error.status(), Some(StatusCode::BAD_REQUEST), "{text:?}");
        assert_eq!(
            error.detail().and_then(|problem| problem.detail()),
            Some("the text of an item is blank")
        );
    }

    assert_eq!(api.items().list().await?, []);
    Ok(())
}

#[tokio::test]
async fn a_missing_item_is_not_toggled() -> anyhow::Result<()> {
    let api = served().await?;

    let error = api.items().toggle(7).await.unwrap_err();

    assert_eq!(error.status(), Some(StatusCode::NOT_FOUND));
    assert_eq!(
        error.detail().and_then(|problem| problem.detail()),
        Some("no such item")
    );
    Ok(())
}

#[tokio::test]
async fn the_changes_reach_the_watchers() -> anyhow::Result<()> {
    let api = served().await?;
    // The stream is there once its answer has come: the list sends it every change from then on.
    let mut events = api.items().events().await?;

    let added = api.items().add(new_item("Milk")).await?;
    let ticked = api.items().toggle(added.id).await?;

    assert!(ticked.done);
    assert_eq!(api.items().list().await?, [ticked]);
    assert_eq!(
        events.next().await.transpose()?,
        Some(Change::Added(added.clone()))
    );
    assert_eq!(
        events.next().await.transpose()?,
        Some(Change::Ticked {
            id: added.id,
            done: true,
        })
    );
    Ok(())
}

#[tokio::test]
async fn two_toggles_turn_an_item_back() -> anyhow::Result<()> {
    let api = served().await?;
    let mut events = api.items().events().await?;
    let added = api.items().add(new_item("Milk")).await?;

    assert!(api.items().toggle(added.id).await?.done);
    assert!(!api.items().toggle(added.id).await?.done);
    assert_eq!(api.items().list().await?, std::slice::from_ref(&added));

    let changes: Vec<Change> = events.by_ref().take(3).map(Result::unwrap).collect().await;

    assert_eq!(
        changes,
        [
            Change::Added(added.clone()),
            Change::Ticked {
                id: added.id,
                done: true,
            },
            Change::Ticked {
                id: added.id,
                done: false,
            },
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_answer_comes_in_pieces_and_ends() -> anyhow::Result<()> {
    let api = served().await?;
    let milk = api.items().add(new_item("Milk")).await?;

    api.items().add(new_item("Bread")).await?;
    api.items().toggle(milk.id).await?;

    let mut answer = api.answers().answer().await?;
    let mut pieces = Vec::new();

    // The stream ends when the answer is whole.
    while let Some(piece) = answer.next().await {
        pieces.push(piece?);
    }

    assert!(pieces.len() > 1, "{pieces:?}");
    assert_eq!(
        pieces.concat(),
        "## The list\n\n- ~~Milk~~, done\n- **Bread**, to do\n\n1 of 2 done.\n"
    );
    Ok(())
}

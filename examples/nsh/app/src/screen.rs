use std::collections::HashMap;
use std::pin::pin;
use std::time::Duration;

use futures_util::StreamExt;
use list_api::{Answers, ApiClient, Change, Item, Items, NewItem};
use nsh_base::{MarkdownOptions, button, input, text_view, theme};
use nsh_core::prelude::*;
use quoll::client::{self, Followed};

/// The wait before the list is read again, when it could not be.
const READ_AGAIN: Duration = Duration::from_secs(1);

/// The opacity of a row whose tick is on its way: nsh's theme has colours, and no opacity for it.
const PENDING: f32 = 0.6;

/// How many times the page has heard of each item from the server, by its id: each read of the list, and each tick
/// that the stream brings.
type Heard = Signal<HashMap<u64, usize>>;

/// Where the stream of the list's changes is, which the header says.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Feed {
    /// The stream is not answered yet, or the list not read yet.
    Connecting,
    /// The list is read, and its changes come.
    Live,
    /// The stream or the list failed, for this reason: the stream is called again, or the list read again, after a
    /// wait.
    Lost(String),
    /// The stream stopped for good, for this reason: calling it again would fail the same way, and only a reload of
    /// the app follows the list again.
    Stopped(String),
}

/// The list, live, its field to add an item, and the answer about it.
///
/// The header says where the stream of the list's changes is. The line below it says why the last add or tick failed,
/// until one succeeds. What the screen makes is the region's that shows it: its tasks end with it, the streams they
/// read with them.
pub(crate) fn screen(api: ApiClient) -> impl IntoElement {
    let items = signal(None::<Vec<Item>>);
    let heard = signal(HashMap::new());
    let feed = signal(Feed::Connecting);
    let failed = signal(None::<String>);

    follow(api.clone(), items, heard, feed);

    view()
        .flex_1()
        .w_full()
        .max_w(px(560.0))
        .self_center()
        .p_6()
        .gap_6()
        .child(header(feed))
        .child(when(
            move || failed.with(Option::is_some),
            move || {
                text(move || failed.get().unwrap_or_default())
                    .text_sm()
                    .text_color(move || theme().destructive)
            },
        ))
        .child(list(api.clone(), items, heard, feed, failed))
        .child(add_field(api.clone(), items, failed))
        .child(answer(api))
}

/// Follows the changes of the list into `items`, on one stream, which the screen holds as long as it shows.
fn follow(api: ApiClient, items: Signal<Option<Vec<Item>>>, heard: Heard, feed: Signal<Feed>) {
    spawn(async move {
        let events = api.clone();
        let mut changes = pin!(client::follow(async move || events.items().events().await));

        while let Some(followed) = changes.next().await {
            match followed {
                // The server watches the list for this stream once its call has answered: the list read after it
                // misses no change. So does a reader who fell behind, whose stream the server ended, as it comes
                // back.
                Followed::Connected => read_list(&api, items, heard, feed).await,
                Followed::Item(change) => {
                    if let Change::Ticked { id, .. } = change {
                        hear(heard, [id]);
                    }

                    items.update(|items| {
                        if let Some(items) = items {
                            apply(items, change);
                        }
                    });
                }
                // A change that does not read, from a newer server: the list says what it did.
                Followed::Skipped(_) => read_list(&api, items, heard, feed).await,
                Followed::Reconnecting { error, .. } => feed.set(match error {
                    Some(error) => Feed::Lost(said(&error)),
                    None => Feed::Connecting,
                }),
                // The last state: `follow` ends after it, and calls the stream no more.
                Followed::Stopped(error) => feed.set(Feed::Stopped(said(&error))),
            }
        }
    });
}

/// Reads the list until it is read: the page is live only then. The stream waits meanwhile, and keeps its changes.
async fn read_list(
    api: &ApiClient,
    items: Signal<Option<Vec<Item>>>,
    heard: Heard,
    feed: Signal<Feed>,
) {
    loop {
        match api.items().list().await {
            Ok(list) => {
                hear(heard, list.iter().map(|item| item.id));
                items.set(Some(list));
                feed.set(Feed::Live);
                return;
            }
            Err(error) => {
                feed.set(Feed::Lost(said(&error)));
                timer(READ_AGAIN).await;
            }
        }
    }
}

/// Counts that the page has heard of the items `ids` from the server once more.
fn hear(heard: Heard, ids: impl IntoIterator<Item = u64>) {
    heard.update(|heard| {
        for id in ids {
            *heard.entry(id).or_default() += 1;
        }
    });
}

/// A change, once: the list read when the stream connected may already hold it.
fn apply(items: &mut Vec<Item>, change: Change) {
    match change {
        Change::Added(item) => {
            if items.iter().all(|known| known.id != item.id) {
                items.push(item);
            }
        }
        Change::Ticked { id, done } => {
            if let Some(item) = items.iter_mut().find(|item| item.id == id) {
                item.done = done;
            }
        }
    }
}

/// An error as the page shows it: the status and the detail of a problem, or what went wrong.
fn said(error: &quoll::Error) -> String {
    let detail = error.detail().and_then(|problem| problem.detail());

    match (error.status(), detail) {
        (Some(status), Some(detail)) => format!("{status}: {detail}"),
        _ => error.to_string(),
    }
}

fn header(feed: Signal<Feed>) -> impl IntoElement {
    let lost = move || feed.with(|feed| matches!(feed, Feed::Lost(_) | Feed::Stopped(_)));

    view()
        .gap_1()
        .child(
            text("The list")
                .text_2xl()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            text(move || match feed.get() {
                Feed::Connecting => "Connecting to its changes…".to_owned(),
                Feed::Live => "Shared and live: every page sees each change.".to_owned(),
                Feed::Lost(why) => format!("Not live, trying again: {why}"),
                Feed::Stopped(why) => {
                    format!("Not live any more: {why}. Reload to follow the list again.")
                }
            })
            .text_sm()
            .text_color(move || match lost() {
                true => theme().destructive,
                false => theme().muted_foreground,
            }),
        )
}

fn list(
    api: ApiClient,
    items: Signal<Option<Vec<Item>>>,
    heard: Heard,
    feed: Signal<Feed>,
    failed: Signal<Option<String>>,
) -> impl IntoElement {
    let rows = move || items.get().unwrap_or_default();

    view()
        .border_1()
        .border_color(move || theme().border)
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .text_color(move || theme().card_foreground)
        .child(when(
            move || items.with(|items| items.as_ref().is_some_and(Vec::is_empty)),
            || {
                text("Nothing on the list yet.")
                    .px_4()
                    .py_3()
                    .text_color(move || theme().muted_foreground)
            },
        ))
        .child(each(
            rows,
            |item| item.id,
            move |item, index| row(api.clone(), item, index, items, heard, feed, failed),
        ))
}

/// A press of a row, until the page shows its tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ticking {
    /// How many times the page had heard of the item at the press.
    heard: usize,
    /// Whether the server has answered.
    answered: bool,
}

/// An item, which a press ticks or unticks. A press while its tick is on its way does nothing.
fn row(
    api: ApiClient,
    item: ReadSignal<Item>,
    index: ReadSignal<usize>,
    items: Signal<Option<Vec<Item>>>,
    heard: Heard,
    feed: Signal<Feed>,
    failed: Signal<Option<String>>,
) -> impl IntoElement {
    let done = move || item.with(|item| item.done);
    let id = item.with_untracked(|item| item.id);
    let heard_of = move || heard.with(|heard| heard.get(&id).copied().unwrap_or_default());
    let ticking = signal(None::<Ticking>);
    // A live stream shows the tick, and the server's answer comes on another connection, in any order: a press before
    // both have come would read the old state, and send it again. A stream that is no longer live brings nothing, and
    // the list is read again when it is back.
    let pending = move || {
        ticking.get().is_some_and(|ticking| {
            let live = feed.with(|feed| *feed == Feed::Live);

            !ticking.answered || (live && heard_of() <= ticking.heard)
        })
    };
    let tick = move || {
        if untracked(pending) {
            return;
        }

        let api = api.clone();
        let done = item.with_untracked(|item| item.done);

        ticking.set(Some(Ticking {
            heard: untracked(heard_of),
            answered: false,
        }));
        spawn(async move {
            match api.items().tick(id, !done).await {
                Ok(ticked) => {
                    failed.set(None);

                    // A live stream brings the tick in the server's order, after any change made before it. The
                    // answer may come after a newer change of another page, which it would undo here. Without the
                    // stream, the answer is all the page sees until the list is read again.
                    if feed.get_untracked() == Feed::Live {
                        ticking.update(|ticking| {
                            if let Some(ticking) = ticking {
                                ticking.answered = true;
                            }
                        });
                    } else {
                        items.update(|items| {
                            if let Some(items) = items {
                                let change = Change::Ticked {
                                    id: ticked.id,
                                    done: ticked.done,
                                };

                                apply(items, change);
                            }
                        });
                        ticking.set(None);
                    }
                }
                Err(error) => {
                    failed.set(Some(said(&error)));
                    ticking.set(None);
                }
            }
        });
    };

    view()
        .role(AccessibilityRole::Button)
        // What a screen reader says, and what a test reads: the text, and whether it is done.
        .label(move || {
            item.with(|item| match item.done {
                true => format!("{}, done", item.text),
                false => item.text.clone(),
            })
        })
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        // A line between two rows: the card draws the one above the first.
        .style_with(move |style| match index.get() {
            0 => style,
            _ => style.border_t_1().border_t_color(theme().border),
        })
        .active(|style| style.bg(move || theme().accent))
        .opacity(move || if pending() { PENDING } else { 1.0 })
        .on_press(tick)
        .child(
            view()
                .size(px(20.0))
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(move || {
                    if done() {
                        theme().primary
                    } else {
                        theme().input
                    }
                })
                .bg(move || {
                    if done() {
                        theme().primary
                    } else {
                        theme().background
                    }
                })
                .child(when(done, || {
                    text("✓")
                        .text_sm()
                        .text_color(move || theme().primary_foreground)
                })),
        )
        .child(
            text(move || item.with(|item| item.text.clone()))
                .flex_1()
                .style_with(move |style| if done() { style.line_through() } else { style })
                .text_color(move || {
                    if done() {
                        theme().muted_foreground
                    } else {
                        theme().card_foreground
                    }
                }),
        )
}

/// The field and its button. A blank text is sent as it is: the server refuses it, and the page shows why. Add and
/// Enter do nothing while an add is on its way.
fn add_field(
    api: ApiClient,
    items: Signal<Option<Vec<Item>>>,
    failed: Signal<Option<String>>,
) -> impl IntoElement {
    let draft = signal(String::new());
    let sending = signal(false);
    let add = move || {
        if sending.get_untracked() {
            return;
        }

        let api = api.clone();
        let text = draft.get_untracked();
        let item = NewItem { text: text.clone() };

        sending.set(true);
        spawn(async move {
            match api.items().add(item).await {
                Ok(added) => {
                    // What was typed meanwhile stays.
                    if draft.get_untracked() == text {
                        draft.set(String::new());
                    }

                    failed.set(None);
                    // At once, whatever the stream: an item added is never undone, and applied twice it is there
                    // once.
                    items.update(|items| {
                        if let Some(items) = items {
                            apply(items, Change::Added(added));
                        }
                    });
                }
                Err(error) => failed.set(Some(said(&error))),
            }

            sending.set(false);
        });
    };

    view()
        .flex_row()
        .gap_2()
        .child(
            input()
                .value(move || draft.get())
                .on_change(move |text: &str| draft.set(text.to_owned()))
                .on_submit({
                    let add = add.clone();
                    move |_: &str| add()
                })
                .placeholder("Something to do")
                .label("New item")
                .flex_1()
                .h(px(40.0))
                .px_3()
                .text_color(move || theme().foreground)
                .bg(move || theme().background)
                .border_1()
                .border_color(move || theme().input)
                .rounded(move || theme().radius),
        )
        .child(primary("Add", add))
}

/// The answer about the list, asked for by its button and shown as it comes.
fn answer(api: ApiClient) -> impl IntoElement {
    let answer = signal(String::new());
    let streaming = signal(false);
    // One answer at a time, the last asked for: over HTTP/1.1, a browser opens six connections to an origin, and each
    // stream holds one. The page holds two at most, the list's and this one.
    let asking = stored(None::<Spawned<()>>);

    let ask = move || {
        let api = api.clone();

        answer.set(String::new());
        streaming.set(true);

        // The answer is read once, never followed: a call again would start it again.
        let task = spawn(async move {
            match api.answers().answer().await {
                Ok(mut pieces) => {
                    while let Some(piece) = pieces.next().await {
                        match piece {
                            Ok(piece) => answer.update(|text| text.push_str(&piece)),
                            Err(error) => {
                                answer.update(|text| {
                                    text.push_str(&format!("\n\n*{}*", said(&error)))
                                });
                                break;
                            }
                        }
                    }
                }
                Err(error) => answer.set(format!("*{}*", said(&error))),
            }

            streaming.set(false);
        });

        if let Some(before) = asking.replace(Some(task)) {
            before.cancel();
        }
    };

    view()
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(text("Summary").font_weight(FontWeight::SEMIBOLD))
                        .child(when(
                            move || streaming.get(),
                            move || {
                                text("Writing…")
                                    .text_sm()
                                    .text_color(move || theme().muted_foreground)
                            },
                        )),
                )
                .child(secondary("Sum up", ask)),
        )
        .child(when(
            move || answer.with(|text| !text.is_empty()),
            move || {
                text_view()
                    .test_id("answer")
                    .markdown(move || Some(SharedString::from(answer.get())))
                    .options(move || MarkdownOptions {
                        streaming: streaming.get(),
                        ..MarkdownOptions::default()
                    })
                    .p_4()
                    .rounded(move || theme().radius)
                    .bg(move || theme().muted)
                    .text_color(move || theme().foreground)
            },
        ))
}

fn primary(label: &'static str, press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .px_4()
        .h(px(40.0))
        .justify_center()
        .rounded(move || theme().radius)
        .bg(move || theme().primary)
        .active(|style| style.opacity(0.85))
        .on_press(move |_: &()| press())
        .child(text(label).text_color(move || theme().primary_foreground))
}

fn secondary(label: &'static str, press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .px_3()
        .h(px(32.0))
        .justify_center()
        .rounded(move || theme().radius)
        .bg(move || theme().secondary)
        .active(|style| style.opacity(0.85))
        .on_press(move |_: &()| press())
        .child(
            text(label)
                .text_sm()
                .text_color(move || theme().secondary_foreground),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u64, text: &str, done: bool) -> Item {
        Item {
            id,
            text: text.into(),
            done,
        }
    }

    #[test]
    fn a_change_applies_once() {
        let mut items = vec![item(1, "Milk", false)];

        apply(&mut items, Change::Added(item(1, "Milk", false)));
        apply(&mut items, Change::Added(item(2, "Bread", false)));
        apply(&mut items, Change::Ticked { id: 1, done: true });
        apply(&mut items, Change::Ticked { id: 9, done: true });

        assert_eq!(items, [item(1, "Milk", true), item(2, "Bread", false)]);
    }
}

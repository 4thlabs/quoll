use futures_util::stream;
use list_api::{AnswersServer, Item};
use quoll::{Events, Response, Result};

use crate::App;

/// The words of each piece of an answer.
const WORDS_PER_PIECE: usize = 3;

impl AnswersServer for App {
    async fn answer(&self) -> Result<Response<Events<String>>> {
        let pieces = pieces(&summary(&self.list.items()));
        let pause = self.pause;

        // The first piece goes at once, each other one after the pause.
        let answer = stream::unfold(
            pieces.into_iter().enumerate(),
            move |mut pieces| async move {
                let (index, piece) = pieces.next()?;

                if index > 0 {
                    tokio::time::sleep(pause).await;
                }

                Some((piece, pieces))
            },
        );

        Ok(Response::new(Events::new(answer)))
    }
}

/// The list in Markdown, as an agent would sum it up: a title, an item a line, struck through once done, and a last
/// sentence.
fn summary(items: &[Item]) -> String {
    let mut text = String::from("## The list\n\n");

    if items.is_empty() {
        text.push_str("Nothing to do yet: add an item.\n");
        return text;
    }

    for item in items {
        let item_text = escaped(&item.text);

        if item.done {
            text.push_str(&format!("- ~~{item_text}~~, done\n"));
        } else {
            text.push_str(&format!("- **{item_text}**, to do\n"));
        }
    }

    let done = items.iter().filter(|item| item.done).count();

    text.push_str(&format!("\n{done} of {} done.\n", items.len()));
    text
}

/// The text of an item on one line, read as it is written: its punctuation escaped, its blanks one space.
fn escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());

    for (index, word) in text.split_whitespace().enumerate() {
        if index > 0 {
            escaped.push(' ');
        }

        for character in word.chars() {
            if character.is_ascii_punctuation() {
                escaped.push('\\');
            }

            escaped.push(character);
        }
    }

    escaped
}

/// The text in pieces of a few words, each with the blanks after its words, so that they make the text again end to
/// end.
fn pieces(text: &str) -> Vec<String> {
    let words: Vec<&str> = text.split_inclusive(' ').collect();

    words
        .chunks(WORDS_PER_PIECE)
        .map(|chunk| chunk.concat())
        .collect()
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
    fn the_summary_strikes_through_what_is_done() {
        let items = [item(1, "Milk", false), item(2, "Bread", true)];

        assert_eq!(
            summary(&items),
            "## The list\n\n- **Milk**, to do\n- ~~Bread~~, done\n\n1 of 2 done.\n"
        );
    }

    #[test]
    fn the_summary_of_an_empty_list_says_so() {
        assert_eq!(
            summary(&[]),
            "## The list\n\nNothing to do yet: add an item.\n"
        );
    }

    #[test]
    fn the_text_of_an_item_stays_text() {
        let items = [item(1, "**two**\n# lines", false)];

        assert!(summary(&items).contains("- **\\*\\*two\\*\\* \\# lines**, to do\n"));
    }

    #[test]
    fn the_pieces_make_the_text_again() {
        let text = summary(&[item(1, "Oat milk", false), item(2, "Bread", true)]);
        let pieces = pieces(&text);

        assert!(pieces.len() > 1);
        assert_eq!(pieces.concat(), text);
    }
}

//! The window of a stream tool: its two arguments, `max_items` and `max_seconds`, their schema, their defaults and the
//! ceiling the app sets, each written once.

use std::time::Duration;

use serde_json::{Map, Value, json};

/// The argument that says the most items a window reads.
const MAX_ITEMS: &str = "max_items";

/// The argument that says how long a window waits, in seconds.
const MAX_SECONDS: &str = "max_seconds";

/// The names of a window's arguments, which no parameter of a stream route takes.
pub(super) const ARGUMENTS: [&str; 2] = [MAX_ITEMS, MAX_SECONDS];

/// How a stream tool answers, which its description says.
pub(super) const DESCRIPTION: &str = "A stream: answers the items sent within `max_seconds`, `max_items` at most, as \
     `{\"items\": [...], \"ended\": false}`, `ended` being whether the stream reached its end.";

/// The most items a stream tool reads by default, and the most it may be asked for.
const DEFAULT_MAX_ITEMS: usize = 100;

/// The longest a stream tool waits by default, and the longest it may be asked to: under the 60 s that MCP clients
/// wait for a first byte.
const DEFAULT_MAX_WAIT: Duration = Duration::from_secs(30);

/// The longest wait of a ceiling: anything longer is cut to it.
const LONGEST_WAIT: Duration = Duration::from_secs(59);

/// The window of a tool that is not told one, under the ceiling: 20 items and 5 s.
const DEFAULT_ITEMS: usize = 20;
const DEFAULT_SECONDS: f64 = 5.0;

/// The ceiling of a stream tool's window, which the app sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Limits {
    max_items: usize,
    max_wait: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ITEMS, DEFAULT_MAX_WAIT)
    }
}

impl Limits {
    /// The ceiling of `max_items` items and `max_wait`: 0 items read as 1, and a wait past 59 s cut to it.
    pub(super) fn new(max_items: usize, max_wait: Duration) -> Self {
        Self {
            max_items: max_items.max(1),
            max_wait: max_wait.min(LONGEST_WAIT),
        }
    }

    /// The window of a tool that is not told one, under the ceiling.
    fn defaults(self) -> (usize, f64) {
        (
            self.max_items.min(DEFAULT_ITEMS),
            self.max_wait.as_secs_f64().min(DEFAULT_SECONDS),
        )
    }

    /// The schema of a window's arguments, each by its name, with the ceiling as its `maximum`.
    pub(super) fn schema(self) -> Map<String, Value> {
        let (items, seconds) = self.defaults();
        let mut schema = Map::new();

        schema.insert(
            MAX_ITEMS.to_owned(),
            json!({
                "type": "integer",
                "minimum": 1,
                "maximum": self.max_items,
                "default": items,
                "description": "The most items to read, before the call answers.",
            }),
        );
        schema.insert(
            MAX_SECONDS.to_owned(),
            json!({
                "type": "number",
                "minimum": 0,
                "maximum": self.max_wait.as_secs_f64(),
                "default": seconds,
                "description": "The longest to wait for the items, in seconds, before the call answers.",
            }),
        );
        schema
    }
}

/// The window a stream tool's call reads: the most items, and how long it waits for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    pub(super) most: usize,
    pub(super) wait: Duration,
}

impl Window {
    /// The window `arguments` ask for, cut to `limits`; a mistake of the model's, which says what to write, for an
    /// argument that is not a number from 0.
    pub(super) fn of(arguments: &Map<String, Value>, limits: Limits) -> Result<Self, String> {
        let (items, seconds) = limits.defaults();
        let number = |key: &str| match arguments.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_f64()
                .filter(|number| *number >= 0.0)
                .map(Some)
                .ok_or_else(|| format!("`{key}` is not a number from 0")),
        };

        // A count past what `usize` holds is cut to the ceiling as any other.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a number from 0, cut to the ceiling"
        )]
        let most = number(MAX_ITEMS)?
            .map_or(items, |count| count as usize)
            .clamp(1, limits.max_items);
        let wait = number(MAX_SECONDS)?.map_or(seconds, |seconds| {
            seconds.min(limits.max_wait.as_secs_f64())
        });

        Ok(Self {
            most,
            wait: Duration::from_secs_f64(wait),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_cut_to_its_ceiling() {
        let limits = Limits::new(10, Duration::from_secs(3));
        let window = |arguments: Value| Window::of(arguments.as_object().unwrap(), limits);
        let of = |most, wait| Ok(Window { most, wait });

        assert_eq!(window(json!({})), of(10, Duration::from_secs(3)));
        assert_eq!(
            window(json!({ "max_items": 0, "max_seconds": 1.5 })),
            of(1, Duration::from_millis(1500))
        );
        assert_eq!(
            window(json!({ "max_items": 1e30, "max_seconds": 1e30 })),
            of(10, Duration::from_secs(3))
        );
        assert_eq!(
            window(json!({ "max_items": "many" })),
            Err("`max_items` is not a number from 0".to_owned())
        );
        assert_eq!(
            window(json!({ "max_seconds": -1 })),
            Err("`max_seconds` is not a number from 0".to_owned())
        );
    }

    #[test]
    fn a_ceiling_takes_one_item_at_least_and_59_s_at_most() {
        assert_eq!(
            Limits::new(0, Duration::from_secs(600)),
            Limits {
                max_items: 1,
                max_wait: LONGEST_WAIT
            }
        );
        assert_eq!(Limits::default().defaults(), (20, 5.0));
        assert_eq!(Limits::new(3, Duration::from_secs(2)).defaults(), (3, 2.0));
    }
}

//! The contract the page calls: `Api`, which the test's server serves with quoll, and `Raw`, whose routes it writes by
//! hand, as a slow head, a body that trickles or a redirect.

use std::collections::BTreeMap;

use quoll::{ByteStream, Events, JsonLines, Text};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Note {
    pub id: i64,
    pub title: String,
}

/// A request a server got: `a`, the page's, or `b`, of another origin; its method, its path and query, and its
/// headers, their names in lowercase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Seen {
    pub server: String,
    pub method: String,
    pub uri: String,
    pub headers: BTreeMap<String, String>,
}

/// What a check of the page gave: its error when it failed, and what the browser did, when it says something the docs
/// state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Outcome {
    pub name: String,
    pub error: Option<String>,
    pub fact: Option<String>,
}

quoll::api! {
    pub api Api = "/api";

    pub scheme Session = cookie "session";
    pub scheme Token = query "token";

    pub group Plain {
        /// A note; 404 for the id 404.
        GET  "/notes/{id}"       => note(id: i64) -> Note;
        /// 503 on the first call of a key, then the note.
        GET  "/flaky/{key}"      => flaky(key: &str) -> Note;
        /// Never answers: its handler sets the mark `held-<key>` once it runs, and `dropped-<key>` once it is
        /// dropped.
        GET  "/held/{key}"       => held(key: &str) -> Note;
        /// Whether the mark is set, waiting 5 s at most for it.
        GET  "/marked/{mark}"    => marked(mark: &str) -> bool;
        /// Sets the mark.
        POST "/marks/{mark}"     => mark(mark: &str);
        /// One event, the number of the call for the key, then the end of the stream.
        GET  "/events/{key}"     => events(key: &str) -> Events<u32>;
        GET  "/lines"            => lines() -> JsonLines<u32>;
        /// `abcdef`, with its length.
        GET  "/bytes"            => bytes() -> ByteStream;
        /// Sets the cookie `session`.
        POST "/login"            => login();
    }

    #[auth(Bearer)]
    pub group Me {
        /// Takes the token `fresh` alone.
        GET "/me" => me() -> String;
    }

    #[auth(Token)]
    pub group Keyed {
        /// Takes the key `q-1` alone.
        GET "/keyed" => keyed() -> String;
    }

    #[auth(Basic)]
    pub group Users {
        /// Takes the user `ana` and the password `hunter2` alone, and gives the user.
        GET "/user" => user() -> String;
    }

    #[auth(Session)]
    pub group Sessions {
        /// Takes the session `s-1` alone.
        GET "/whoami" => whoami() -> String;
    }
}

quoll::api! {
    #[server(none)]
    pub api Raw = "/raw";

    pub scheme Key = header "X-Api-Key";

    pub group Hand {
        /// A head that comes after 30 s.
        GET  "/slow"         => slow() -> Text;
        /// A head at once, then a byte every 100 ms for a minute.
        GET  "/trickle"      => trickle() -> Text;
        /// A port where nothing listens.
        GET  "/dead"         => dead() -> u16;
        /// Every request both servers got, in order.
        GET  "/seen"         => seen() -> Vec<Seen>;
        /// The event of the number of the call for the key. On the first call, the connection is then cut once the
        /// mark `cut-<key>` is set; on the others, nothing more comes.
        GET  "/cut/{key}"    => cut(key: &str) -> Events<u32>;
        /// A 307 to the bytes of the other origin.
        GET  "/away/bytes"   => away_bytes() -> ByteStream;
        /// A 307 to the bytes of this origin.
        GET  "/near/bytes"   => near_bytes() -> ByteStream;
        POST "/results"      => results(outcomes: Vec<Outcome>);
    }

    #[auth(Bearer | Key)]
    pub group Hops {
        /// A 307 to the other origin, which answers the request it got.
        GET "/away" => away() -> Seen;
        /// A 307 to this origin, which answers the request it got.
        GET "/near" => near() -> Seen;
    }
}

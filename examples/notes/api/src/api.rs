use quoll::{Created, Events, Form};

use crate::{Login, NewNote, Note, NoteEvent, NoteFilter, Stats, TokenResponse};

quoll::api! {
    /// Notes, kept per user.
    pub api Api = "/api";

    pub scheme Key = header "X-Api-Key";

    pub group Auth {
        /// Trades a login for a token.
        POST "/token" => token(login: Form<Login>) -> TokenResponse;
    }

    #[auth(Bearer)]
    pub group Notes {
        /// The notes of the caller, 20 a page, narrowed by a text or a tag.
        GET    "/notes"             => search(query filter: NoteFilter) -> Vec<Note>;
        /// A note of the caller, by its id.
        GET    "/notes/{id}"        => get(id: i64) -> Note;
        /// Writes a new note, and gives it with its id.
        POST   "/notes"             => create(note: NewNote) -> Created<Note>;
        /// Replaces the title and the body of a note.
        PUT    "/notes/{id}"        => update(id: i64, note: NewNote) -> Note;
        /// Removes a note.
        DELETE "/notes/{id}"        => remove(id: i64);
        /// The changes of a note as they happen, until it is removed.
        GET    "/notes/{id}/events" => events(id: i64) -> Events<NoteEvent>;
    }

    #[auth(Key)]
    pub group Admin {
        /// The counts of users and notes, for an operator.
        GET "/admin/stats" => stats() -> Stats;
    }
}

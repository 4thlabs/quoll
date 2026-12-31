use std::time::Duration;

use list_api::{Api, ApiServices};

use crate::List;

/// What the handlers share: the list, and the wait between two pieces of an answer.
#[derive(Debug, Clone)]
pub(crate) struct App {
    pub(crate) list: List,
    pub(crate) pause: Duration,
}

/// The wait between two pieces of an answer, so that the page shows the text as it comes.
pub const PAUSE: Duration = Duration::from_millis(120);

/// The routes of the api on an empty list, an answer sending its pieces `pause` apart: a test gives a short one.
pub fn router(pause: Duration) -> axum::Router {
    let app = App {
        list: List::default(),
        pause,
    };

    Api::router(ApiServices {
        items: app.clone(),
        answers: app,
    })
}

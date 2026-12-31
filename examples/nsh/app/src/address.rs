use std::sync::OnceLock;

use list_api::{Api, ApiClient};
use nsh_core::prelude::app_url;
use url::Url;

/// The client that the binary `list` gives the app before it opens the window: of the server in its process, or of one
/// that runs elsewhere. A static, as nsh gives the root of a window no other way in: [`App`](crate::App) takes no
/// props but JSON values, a context would need the same global above the root, and the options of a launch are JSON.
/// `nsh run`, `nsh package` and the web make their own runner, which never sets it.
static LAUNCHED: OnceLock<ApiClient> = OnceLock::new();

/// Gives the app `api`, the client it calls, before the window that shows it opens.
///
/// # Errors
///
/// When the app has a client already: it is launched once.
pub fn launched_with(api: ApiClient) -> Result<(), String> {
    LAUNCHED
        .set(api)
        .map_err(|_| "the app has a client already: `launched_with` is called once".into())
}

/// The client of the server: the one the app was launched with, else at the address it was built with, else at the
/// origin of its page.
pub(crate) async fn connect() -> Result<ApiClient, String> {
    if let Some(api) = LAUNCHED.get() {
        return Ok(api.clone());
    }

    let page = app_url().await;
    let address = address(option_env!("LIST_URL"), page.as_deref())?;

    Api::client(&address).map_err(|error| error.to_string())
}

/// The address of an app that `list window` did not launch: `LIST_URL` when the app was built with it, as
/// `cargo quoll dev` builds it. Else the origin of the page that serves it, as `list serve --page` serves the page
/// `cargo quoll build` makes. Else there is no server to call: an app that `nsh run` runs natively without `LIST_URL`.
fn address(built: Option<&str>, page: Option<&str>) -> Result<String, String> {
    if let Some(built) = built {
        return Ok(built.to_owned());
    }

    page.and_then(|page| Url::parse(page).ok())
        .filter(|page| matches!(page.scheme(), "http" | "https"))
        .map(|page| page.origin().ascii_serialization())
        .ok_or_else(|| {
            "no server to call: build the app with LIST_URL, as LIST_URL=http://127.0.0.1:8080"
                .into()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_built_in_comes_first() {
        assert_eq!(
            address(
                Some("http://127.0.0.1:8080"),
                Some("http://127.0.0.1:8790/")
            ),
            Ok("http://127.0.0.1:8080".into())
        );
    }

    #[test]
    fn a_page_gives_its_origin() {
        assert_eq!(
            address(None, Some("https://list.example.com:8443/app/?item=2#top")),
            Ok("https://list.example.com:8443".into())
        );
        assert_eq!(
            address(None, Some("http://127.0.0.1:8080/")),
            Ok("http://127.0.0.1:8080".into())
        );
    }

    #[test]
    fn no_page_and_no_address_is_an_error() {
        for page in [None, Some("list://items/2"), Some("not a url")] {
            let error = address(None, page).unwrap_err();

            assert!(error.contains("LIST_URL"), "{page:?}: {error}");
        }
    }
}

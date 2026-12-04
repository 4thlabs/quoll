//! The request of one call of a route, written from its arguments: its method, its path, its query, its headers and
//! its body, which the writer yields and does not send. The client drives it from a route's typed arguments and sends
//! what it yields with reqwest. It is free of reqwest, so that a server can drive it too.

use std::borrow::Cow;

use http::{HeaderMap, HeaderName, HeaderValue, Method, header};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Serialize;

use crate::__private::content_type::{FORM, JSON, TEXT_UTF8, media_type_value};
use crate::__private::fields::{Field, With};
use crate::__private::headers::{Fixed, RouteHeaders};
use crate::__private::join::{self, Join};
use crate::__private::text;
use crate::{Error, Result};

/// What a path parameter keeps as it is: the unreserved characters of RFC 3986. Every other byte is escaped, `/`, `?`
/// and `%` included, so that a value is one segment and reads back as it was written.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// The writer of one call of a route: its path, its query, its headers and its body, written from the route's
/// arguments in the order the route writes them.
#[derive(Debug)]
pub struct Writer {
    operation_id: &'static str,
    method: Method,
    path: String,
    query: Option<String>,
    headers: HeaderMap,
    body: Option<Body>,
}

/// A body, with its content type.
#[derive(Debug)]
pub struct Body {
    /// Its content type.
    pub content_type: HeaderValue,
    /// Its bytes.
    pub bytes: Vec<u8>,
}

/// The request a [`Writer`] wrote.
#[derive(Debug)]
pub struct Parts {
    /// The method of the route.
    pub method: Method,
    /// The path, `/` when nothing was written: the route `"/"` of an api with no prefix.
    pub path: String,
    /// The query, escaped, with no `?`; `None` when it has no key.
    pub query: Option<String>,
    /// The headers, the body's content type aside.
    pub headers: HeaderMap,
    /// The body, when the route has one.
    pub body: Option<Body>,
}

impl Writer {
    /// Starts the request of the route of `operation_id`, which the messages of its errors name, and of `method`.
    pub fn new(operation_id: &'static str, method: Method) -> Self {
        Self {
            operation_id,
            method,
            path: String::new(),
            query: None,
            headers: HeaderMap::new(),
            body: None,
        }
    }

    /// The request written.
    pub fn into_parts(self) -> Parts {
        let Self {
            operation_id: _,
            method,
            mut path,
            query,
            headers,
            body,
        } = self;

        if path.is_empty() {
            path.push('/');
        }

        Parts {
            method,
            path,
            query,
            headers,
            body,
        }
    }

    /// Adds `text` to the path as it is: the api's prefix, `/api`, and what the contract writes between its parameters,
    /// `/notes`.
    pub fn path(&mut self, text: &'static str) {
        self.path.push_str(text);
    }

    /// Adds a `/` and `value` to the path, as one segment: the text serde writes for it, escaped.
    ///
    /// # Errors
    ///
    /// When `value` is not written as one piece of text, as a number, a string or a unit variant are; when it is a
    /// `None`; or when it is a segment a URL cannot hold: empty, `.` or `..`, which would call another route.
    pub fn segment<T: Serialize + ?Sized>(&mut self, name: &str, value: &T) -> Result<()> {
        let operation_id = self.operation_id;
        let text = match text::write::to_text(value) {
            Some(Some(text)) => text,
            Some(None) => {
                return Err(Error::misuse(
                    format!(
                        "the path parameter `{name}` of `{operation_id}` is `None`, which no segment of a path stands for"
                    ),
                    None,
                ));
            }
            None => {
                return Err(Error::misuse(
                    format!(
                        "the path parameter `{name}` of `{operation_id}` is not written as text"
                    ),
                    None,
                ));
            }
        };

        if matches!(text.as_str(), "" | "." | "..") {
            return Err(Error::misuse(
                format!(
                    "the path parameter `{name}` of `{operation_id}` is `{text}`, which is not a segment of a path: it would call another route"
                ),
                None,
            ));
        }

        self.path.push('/');
        self.path.extend(utf8_percent_encode(&text, SEGMENT));
        Ok(())
    }

    /// Sets the query to `query`, written as serde_html_form writes a form: a `None` leaves its key out, a `Vec`
    /// repeats it.
    ///
    /// # Errors
    ///
    /// When serde_html_form cannot write `query`.
    pub fn query<T: Serialize>(&mut self, query: &T) -> Result<()> {
        let query = serde_html_form::to_string(query).map_err(|error| {
            Error::misuse(
                format!("the query of `{}` cannot be written", self.operation_id),
                Some(Box::new(error)),
            )
        })?;

        self.query = Some(query).filter(|query| !query.is_empty());
        Ok(())
    }

    /// Adds the key `key` to the query, after what [`query`](Self::query) wrote, with `values` joined into its one
    /// value: each value's text escaped, as a path parameter's is, and the separator between them as it is,
    /// `labels=bug,docs`, but a space, which a URL cannot hold, `ids=1%202`. An empty list leaves the key out, as the
    /// server reads it.
    ///
    /// # Errors
    ///
    /// When a value is not written as one piece of text, is a `None`, or holds the separator, which the server would
    /// read as two values; or when the list is one empty value, which the server would read as an empty list.
    pub fn join<T: Serialize>(&mut self, key: &str, join: Join, values: &[T]) -> Result<()> {
        let mut written = String::new();
        let any = join::write::each_text(join, values, |first, text| {
            if !first {
                match join {
                    // The server decodes the query before it splits it.
                    Join::Space => written.push_str("%20"),
                    Join::Comma | Join::Pipe => written.push(join.separator()),
                }
            }
            written.extend(utf8_percent_encode(text, SEGMENT));
        })
        .map_err(|refused| {
            let what = format!("the query key `{key}` of `{}`", self.operation_id);

            Error::misuse(refused.message(join, &what), None)
        })?;
        if !any {
            return Ok(());
        }

        let query = self.query.get_or_insert_default();
        if !query.is_empty() {
            query.push('&');
        }
        query.extend(utf8_percent_encode(key, SEGMENT));
        query.push('=');
        query.push_str(&written);
        Ok(())
    }

    /// Sets the body to the JSON of `body`, with the route's fixed `fields` added at its top.
    ///
    /// # Errors
    ///
    /// When `body` cannot be written as JSON, or, with fields, is not a struct or a map.
    pub fn json<T: Serialize + ?Sized>(
        &mut self,
        body: &T,
        fields: &'static [Field],
    ) -> Result<()> {
        let written = if fields.is_empty() {
            serde_json::to_vec(body)
        } else {
            serde_json::to_vec(&With::new(body, fields))
        };
        let body = written.map_err(|error| {
            Error::misuse(
                format!(
                    "the body of `{}` cannot be written as JSON",
                    self.operation_id
                ),
                Some(Box::new(error)),
            )
        })?;

        self.body = Some(Body {
            content_type: HeaderValue::from_static(JSON),
            bytes: body,
        });
        Ok(())
    }

    /// Sets the body to `body`, the `T` of a `Form<T>`, written as a form, `application/x-www-form-urlencoded`, as the
    /// query is, with the route's fixed `fields` added to it.
    ///
    /// # Errors
    ///
    /// When serde_html_form cannot write the form, or, with fields, `body` is not a struct or a map.
    pub fn form<T: Serialize + ?Sized>(
        &mut self,
        body: &T,
        fields: &'static [Field],
    ) -> Result<()> {
        let written = if fields.is_empty() {
            serde_html_form::to_string(body)
        } else {
            serde_html_form::to_string(With::new(body, fields))
        };
        let body = written.map_err(|error| {
            Error::misuse(
                format!(
                    "the body of `{}` cannot be written as a form",
                    self.operation_id
                ),
                Some(Box::new(error)),
            )
        })?;

        self.body = Some(Body {
            content_type: HeaderValue::from_static(FORM),
            bytes: body.into_bytes(),
        });
        Ok(())
    }

    /// Sets the body to `body`, `text/plain` in UTF-8.
    pub fn text(&mut self, body: String) {
        self.body = Some(Body {
            content_type: HeaderValue::from_static(TEXT_UTF8),
            bytes: body.into_bytes(),
        });
    }

    /// Sets the body to `bytes`, of `content_type`, which is checked to be a media type.
    ///
    /// # Errors
    ///
    /// When `content_type` is not a media type.
    pub fn bytes(&mut self, bytes: Vec<u8>, content_type: Cow<'static, str>) -> Result<()> {
        let content_type = media_type_value(content_type).map_err(|content_type| {
            Error::misuse(
                format!(
                    "the body of `{}` has a content type that is not a media type: {content_type:?}",
                    self.operation_id
                ),
                None,
            )
        })?;

        self.body = Some(Body {
            content_type,
            bytes,
        });
        Ok(())
    }

    /// Adds the header `name` with the text serde writes for `value`, as a path parameter's; a `None` leaves it out.
    ///
    /// # Errors
    ///
    /// When `value` is not written as one piece of text, or its text cannot be a header's value as it is: a control
    /// character, a line break, or a space or a tab at either end, which HTTP drops. The message does not show the
    /// value.
    pub fn header<T: Serialize + ?Sized>(&mut self, name: HeaderName, value: &T) -> Result<()> {
        let operation_id = self.operation_id;
        let Some(text) = text::write::to_text(value) else {
            return Err(Error::misuse(
                format!("the header `{name}` of `{operation_id}` is not written as text"),
                None,
            ));
        };
        let Some(text) = text else {
            return Ok(());
        };

        let blank = |c: char| c == ' ' || c == '\t';
        if text.starts_with(blank) || text.ends_with(blank) {
            return Err(Error::misuse(
                format!(
                    "the header `{name}` of `{operation_id}` starts or ends with a space or a tab, which HTTP drops: it would not read back as it was written"
                ),
                None,
            ));
        }

        let value = HeaderValue::try_from(text).map_err(|_| {
            Error::misuse(
                format!(
                    "the header `{name}` of `{operation_id}` holds a character a header cannot, a control character or a line break"
                ),
                None,
            )
        })?;

        self.headers.append(name, value);
        Ok(())
    }

    /// Adds the fixed headers of the route, its own and its group's, then the ones it takes of `api`'s, each unless an
    /// argument of the route already sent it: the caller's wins. A fixed `Content-Type` is the body's, whose media
    /// type the macro has checked it keeps, and is left out of a request with no body.
    pub fn fixed(&mut self, api: &[Fixed], route: &RouteHeaders) {
        let mut content_type = false;

        for fixed in route.sent(api) {
            let name = HeaderName::from_bytes(fixed.name.as_bytes())
                .expect("the macro checks that a fixed header's name is a token");
            // Checked at compile time with `headers::is_value`, which takes what `from_static` takes.
            let value = HeaderValue::from_static(fixed.value);

            if name == header::CONTENT_TYPE {
                if let Some(body) = &mut self.body
                    && !content_type
                {
                    body.content_type = value;
                    content_type = true;
                }
                continue;
            }

            if !self.headers.contains_key(&name) {
                self.headers.insert(name, value);
            }
        }
    }

    /// Asks for an answer of `media_type`, the route's result: what the `Accept` header says, unless the route sends
    /// one of its own.
    pub fn accept(&mut self, media_type: &'static str) {
        if !self.headers.contains_key(header::ACCEPT) {
            self.headers
                .insert(header::ACCEPT, HeaderValue::from_static(media_type));
        }
    }

    /// Asks for the protocol `token` by a `101 Switching Protocols`: `Connection: Upgrade`, and `token` in `Upgrade`,
    /// which no argument and no fixed header write, as HTTP's own.
    pub fn upgrade(&mut self, token: &'static str) {
        self.headers
            .insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        self.headers
            .insert(header::UPGRADE, HeaderValue::from_static(token));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::__private::fields::Value;

    fn writer() -> Writer {
        Writer::new("notes_get", Method::GET)
    }

    fn segment<T: Serialize + ?Sized>(value: &T) -> Result<String> {
        let mut writer = writer();

        writer.segment("id", value)?;
        Ok(writer.into_parts().path)
    }

    #[test]
    fn a_segment_escapes_all_but_the_unreserved_characters() {
        let cases = [
            ("a/b", "/a%2Fb"),
            ("what?", "/what%3F"),
            ("50%", "/50%25"),
            ("milk jar", "/milk%20jar"),
            ("a+b&c=d#e", "/a%2Bb%26c%3Dd%23e"),
            ("é", "/%C3%A9"),
            ("v1.2-beta_3~", "/v1.2-beta_3~"),
            (".hidden", "/.hidden"),
        ];

        for (value, path) in cases {
            assert_eq!(segment(value).expect("a segment").as_str(), path, "{value}");
        }
    }

    #[test]
    fn a_segment_is_the_text_serde_writes() {
        #[derive(Serialize)]
        #[serde(rename_all = "snake_case")]
        enum Shelf {
            KitchenTop,
        }

        assert_eq!(segment(&-3_i64).expect("a number"), "/-3");
        assert_eq!(
            segment(&u128::MAX).expect("a u128"),
            format!("/{}", u128::MAX)
        );
        assert_eq!(
            segment(&i128::MIN).expect("an i128"),
            format!("/{}", i128::MIN)
        );
        assert_eq!(segment(&1.5_f64).expect("a float"), "/1.5");
        assert_eq!(segment(&'é').expect("a char"), "/%C3%A9");
        assert_eq!(segment(&true).expect("a bool"), "/true");
        assert_eq!(
            segment(&Shelf::KitchenTop).expect("a unit variant"),
            "/kitchen_top"
        );
    }

    #[test]
    fn a_value_that_would_call_another_route_is_refused() {
        for value in ["", ".", ".."] {
            let error = segment(value).expect_err("not a segment");

            assert_eq!(error.status(), None);
            assert!(error.to_string().contains("not a segment"), "{error}");
        }
        assert!(
            segment(&[1, 2])
                .expect_err("not text")
                .to_string()
                .contains("not written as text")
        );
        assert!(
            segment(&None::<i64>)
                .expect_err("no segment")
                .to_string()
                .contains("`id` of `notes_get` is `None`")
        );
    }

    #[test]
    fn a_query_leaves_none_out_and_repeats_a_vec() {
        #[derive(Serialize)]
        struct Query {
            contains: Option<String>,
            page: Option<u32>,
            tag: Vec<String>,
        }
        let query = |query: &Query| {
            let mut writer = writer();

            writer.query(query).expect("a query");
            writer.into_parts().query
        };

        let full = Query {
            contains: Some("milk jar".into()),
            page: Some(2),
            tag: vec!["a".into(), "b&c".into()],
        };
        let empty = Query {
            contains: None,
            page: None,
            tag: Vec::new(),
        };

        assert_eq!(
            query(&full).as_deref(),
            Some("contains=milk+jar&page=2&tag=a&tag=b%26c")
        );
        assert_eq!(query(&empty), None);
    }

    #[test]
    fn a_path_left_empty_is_the_root() {
        let parts = writer().into_parts();

        assert_eq!(parts.method, Method::GET);
        assert_eq!(parts.path, "/");
        assert_eq!(parts.query, None);
        assert!(parts.headers.is_empty());
        assert!(parts.body.is_none());
    }

    /// What a request holds once written: its path, its query, its headers in order, and its body's content type and
    /// text.
    type Written = (
        String,
        Option<String>,
        Vec<(String, String)>,
        Option<(String, String)>,
    );

    /// The request of a route with a path segment, a query, a joined query key, a header and a body with a fixed
    /// field, as `body` writes its body, with a fixed header of the api's and the route's `own`.
    fn full(own: &'static [Fixed], body: impl FnOnce(&mut Writer) -> Result<()>) -> Written {
        #[derive(Serialize)]
        struct Query {
            page: Option<u32>,
            tag: Vec<&'static str>,
        }

        const API: &[Fixed] = &[Fixed {
            name: "X-Api-Version",
            value: "2",
        }];
        let route = RouteHeaders {
            own,
            inherits: true,
            leaves: &[],
        };
        let mut writer = Writer::new("notes_put", Method::PUT);

        writer.path("/api/notes");
        writer.segment("id", "a b/c").expect("a segment");
        writer.path("/tags");
        writer
            .query(&Query {
                page: Some(2),
                tag: vec!["x", "y&z"],
            })
            .expect("a query");
        writer
            .join("labels", Join::Comma, &["bug", "a b"])
            .expect("a joined key");
        writer
            .header(HeaderName::from_static("x-page"), &7)
            .expect("a header");
        body(&mut writer).expect("a body");
        writer.fixed(API, &route);
        writer.accept(JSON);

        let parts = writer.into_parts();
        let headers = parts
            .headers
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string(),
                    value.to_str().expect("visible ASCII").to_owned(),
                )
            })
            .collect();
        let body = parts.body.map(|body| {
            (
                body.content_type
                    .to_str()
                    .expect("visible ASCII")
                    .to_owned(),
                String::from_utf8(body.bytes).expect("UTF-8"),
            )
        });

        assert_eq!(parts.method, Method::PUT);
        (parts.path, parts.query, headers, body)
    }

    /// The fixed `Content-Type` of a route of JSON, which its body takes.
    const CHARSET: &[Fixed] = &[Fixed {
        name: "Content-Type",
        value: "application/json; charset=utf-8",
    }];

    /// The fixed field of the routes of [`full`].
    const KIND: &[Field] = &[Field {
        name: "kind",
        value: Value::Str("a"),
    }];

    /// The body of the routes of [`full`].
    #[derive(Serialize)]
    struct Note {
        text: &'static str,
        done: Option<bool>,
    }

    /// The bytes the client wrote for the same calls before the writer moved out of it, in its test
    /// `a_request_is_written_as_the_client_sent_it`.
    #[test]
    fn a_request_is_written_as_the_client_wrote_it() {
        let note = Note {
            text: "milk & jar",
            done: None,
        };
        let json = full(CHARSET, |writer| writer.json(&note, KIND));
        let form = full(&[], |writer| writer.form(&note, KIND));
        let text = full(&[], |writer| {
            writer.text("milk".to_owned());
            Ok(())
        });
        let path = "/api/notes/a%20b%2Fc/tags".to_owned();
        let query = Some("page=2&tag=x&tag=y%26z&labels=bug,a%20b".to_owned());
        let headers = [("x-page", "7"), ("x-api-version", "2"), ("accept", JSON)]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .to_vec();
        let body =
            |content_type: &str, text: &str| Some((content_type.to_owned(), text.to_owned()));

        assert_eq!(
            json,
            (
                path.clone(),
                query.clone(),
                headers.clone(),
                body(
                    "application/json; charset=utf-8",
                    r#"{"kind":"a","text":"milk & jar","done":null}"#
                ),
            )
        );
        assert_eq!(
            form,
            (
                path.clone(),
                query.clone(),
                headers.clone(),
                body(FORM, "kind=a&text=milk+%26+jar"),
            )
        );
        assert_eq!(text, (path, query, headers, body(TEXT_UTF8, "milk")));
    }

    #[test]
    fn a_joined_query_is_a_uris_query_with_each_separator() {
        let joined = |join: Join, values: &[&str]| {
            let mut writer = writer();

            writer.query(&[("q", "a b+c")]).expect("a query");
            writer.join("words", join, values).expect("a joined key");

            let query = writer.into_parts().query.expect("a query");
            let uri: http::Uri = format!("/words?{query}").parse().expect("a URI");

            assert_eq!(uri.query(), Some(query.as_str()));
            query
        };
        let values = ["x+y", "50%", "é", "a&b"];

        // The query the client sent for a `#[join(" ")]` before the writer wrote the `%20`, `tests/joined.rs`.
        assert_eq!(
            joined(Join::Space, &["x+y", "50%", "é", "a&b|c"]),
            "q=a+b%2Bc&words=x%2By%2050%25%20%C3%A9%20a%26b%7Cc"
        );
        assert_eq!(
            joined(Join::Comma, &values),
            "q=a+b%2Bc&words=x%2By,50%25,%C3%A9,a%26b"
        );
        assert_eq!(
            joined(Join::Pipe, &values),
            "q=a+b%2Bc&words=x%2By|50%25|%C3%A9|a%26b"
        );
    }

    #[test]
    fn a_header_whose_text_http_would_change_is_refused_without_its_value() {
        let mut writer = writer();
        let name = || HeaderName::from_static("x-key");

        for value in [" secret", "secret\t", "sec\nret"] {
            let error = writer.header(name(), value).expect_err("refused");

            assert!(!error.to_string().contains("sec"), "{error}");
        }
        writer.header(name(), &None::<&str>).expect("left out");
        assert!(writer.into_parts().headers.is_empty());
    }

    #[test]
    fn a_body_of_a_type_that_is_not_a_media_type_is_refused() {
        let mut writer = writer();
        let error = writer
            .bytes(b"x".to_vec(), Cow::Borrowed("not a type"))
            .expect_err("not a media type");

        assert!(error.to_string().contains("not a media type"), "{error}");
        writer
            .bytes(b"x".to_vec(), Cow::Borrowed("image/png"))
            .expect("a media type");
        assert_eq!(
            writer.into_parts().body.map(|body| body.content_type),
            Some(HeaderValue::from_static("image/png"))
        );
    }

    #[test]
    fn upgrade_asks_for_its_token() {
        let mut writer = writer();

        writer.upgrade("tcp");
        let headers = writer.into_parts().headers;

        assert_eq!(headers[header::CONNECTION], "Upgrade");
        assert_eq!(headers[header::UPGRADE], "tcp");
    }
}

//! `log::Scrubbed` behind each format of `tracing_subscriber`'s fmt layer: the layer writes each event, and each span
//! as it closes, in one write, which the writer scrubs whole. Full, compact, pretty, JSON, with ANSI colours or not,
//! the fields of the event and those of its span alike.

use std::io::Write;
use std::sync::{Arc, Mutex};

use quoll::log::Scrubbed;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::util::SubscriberInitExt;

/// Each write the writer under `Scrubbed` was given, one apiece.
#[derive(Clone, Default)]
struct Writes(Arc<Mutex<Vec<String>>>);

impl Writes {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().expect("no writer panics"))
    }
}

impl Write for Writes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("no writer panics")
            .push(String::from_utf8(bytes.to_vec()).expect("the logs are UTF-8"));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The secrets the events and the span hold.
const SECRETS: [&str; 3] = ["s3cret", "hunter2", "tok-b3arer"];

/// Two events in a span, the secrets in the span's field, in a field of each event and in its message.
fn log() {
    let span = tracing::info_span!(
        "call",
        url = "https://ana:hunter2@sky.example/today?city=paris&key=s3cret"
    );

    span.in_scope(|| {
        tracing::warn!(
            dsn = %"postgres://app:hunter2@db:5432/notes",
            "the load of https://sky.example/today?city=paris&token=s3cret failed"
        );
        tracing::error!(header = "Authorization: Bearer tok-b3arer", "refused");
    });
}

/// Checks the writes of the two events and of the span's close: three, each scrubbed whole, the causes kept.
fn check(format: &str, writes: &[String]) {
    assert_eq!(
        writes.len(),
        3,
        "{format}: one write per event: {writes:#?}"
    );

    for write in writes {
        for secret in SECRETS {
            assert!(!write.contains(secret), "{format}: {secret} in {write}");
        }

        assert!(
            write.contains("sky.example/today?city=paris"),
            "{format}: the span's field, scrubbed: {write}"
        );
    }

    assert!(
        writes[0].contains("db:5432/notes"),
        "{format}: {}",
        writes[0]
    );
    assert!(
        writes[1].contains("Bearer [redacted]"),
        "{format}: {}",
        writes[1]
    );
}

/// Runs `log` under the subscriber `$builder` makes, writing through `Scrubbed`, and checks what it wrote.
macro_rules! formatted {
    ($name:ident, $builder:expr) => {
        #[test]
        fn $name() {
            let writes = Writes::default();
            let writer = writes.clone();
            let _logging = $builder
                .with_writer(move || Scrubbed::new(writer.clone()))
                .with_span_events(FmtSpan::CLOSE)
                .finish()
                .set_default();

            log();
            check(stringify!($name), &writes.take());
        }
    };
}

formatted!(full, tracing_subscriber::fmt().with_ansi(false));
formatted!(
    full_with_ansi_colours,
    tracing_subscriber::fmt().with_ansi(true)
);
formatted!(
    compact,
    tracing_subscriber::fmt().compact().with_ansi(false)
);
formatted!(
    compact_with_ansi_colours,
    tracing_subscriber::fmt().compact().with_ansi(true)
);
formatted!(pretty, tracing_subscriber::fmt().pretty().with_ansi(false));
formatted!(
    pretty_with_ansi_colours,
    tracing_subscriber::fmt().pretty().with_ansi(true)
);
formatted!(json, tracing_subscriber::fmt().json());
formatted!(
    json_with_the_current_span,
    tracing_subscriber::fmt()
        .json()
        .with_current_span(true)
        .with_span_list(true)
);

/// An error with a source logged as a field, as quoll logs the errors it keeps.
#[derive(Debug)]
struct Failed(std::io::Error);

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the forecast failed")
    }
}

impl std::error::Error for Failed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

#[test]
fn an_error_field_is_scrubbed_with_its_sources() {
    let writes = Writes::default();
    let writer = writes.clone();
    let _logging = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || Scrubbed::new(writer.clone()))
        .finish()
        .set_default();
    let error = Failed(std::io::Error::other(
        "error sending request for url (http://127.0.0.1:1/today?city=paris&api_key=s3cret)",
    ));

    tracing::error!(error = &error as &dyn std::error::Error, "a load failed");

    let writes = writes.take();

    assert_eq!(writes.len(), 1, "{writes:#?}");
    assert!(
        writes[0].contains("error.sources=[error sending request for url (http://127.0.0.1:1/today?city=paris&api_key=REDACTED)]"),
        "{}",
        writes[0]
    );
}

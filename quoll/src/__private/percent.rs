//! How each side writes a value into a URL it builds: the client its requests, the tools of `tools` theirs.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};

/// What a path parameter, a query key or a query value keeps as it is: the unreserved characters of RFC 3986. Every
/// other byte is escaped, `/`, `?`, `&` and `%` included, so that a value is one segment or one value and reads back as
/// it was written.
pub(crate) const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

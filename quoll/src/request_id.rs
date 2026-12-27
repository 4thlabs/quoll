//! The id of a request, in `X-Request-Id`: what the server's `request_id()` makes when the caller gives none to
//! keep, and the client's `request_id()` sends.

use http::{HeaderName, HeaderValue};

/// The header a request id travels in, both ways.
pub(crate) const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// A new id, written as a UUID v4, `8f14e45f-ceea-467a-9d1e-5b1c2b6b8e23`, which log tools read, of 122 random
/// bits: nothing can fail at a request, as a call to the system's randomness may.
pub(crate) fn made() -> HeaderValue {
    let random = random_bits();
    // The version, 4, in the 13th digit, and the variant, `10` in binary, in the two high bits of the 17th.
    let bits = (random & !((0xf << 76) | (0b11 << 62))) | (0x4 << 76) | (0b10 << 62);
    let text = format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        bits >> 96,
        (bits >> 80) & 0xffff,
        (bits >> 64) & 0xffff,
        (bits >> 48) & 0xffff,
        bits & 0xffff_ffff_ffff,
    );

    HeaderValue::try_from(text).expect("hex digits and `-` are a header's value")
}

/// 128 bits, a keyed hash of a counter: the keys of its two halves are drawn once per process by `RandomState`, two
/// SipHash keys that std derives one from the other, not independent. So ids differ across processes and almost never
/// repeat within one.
#[cfg(not(all(feature = "client", target_arch = "wasm32")))]
fn random_bits() -> u128 {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    static KEYS: LazyLock<(RandomState, RandomState)> =
        LazyLock::new(|| (RandomState::new(), RandomState::new()));
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let count = COUNTER.fetch_add(1, Ordering::Relaxed);

    (u128::from(KEYS.0.hash_one(count)) << 64) | u128::from(KEYS.1.hash_one(count))
}

/// 128 bits drawn by fastrand, which the browser's randomness seeds. In a browser, std's `RandomState` has the same
/// keys on each load of a page, the addresses of two values in its memory: every page would make the same ids.
#[cfg(all(feature = "client", target_arch = "wasm32"))]
fn random_bits() -> u128 {
    fastrand::u128(..)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_made_id_is_a_uuid_v4() {
        let id = made();
        let text = id.to_str().expect("a made id is ASCII");
        let groups: Vec<usize> = text.split('-').map(str::len).collect();

        assert_eq!(groups, [8, 4, 4, 4, 12], "{text}");
        assert!(text.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
        assert_eq!(&text[14..15], "4", "{text}");
        assert!("89ab".contains(&text[19..20]), "{text}");
    }

    #[test]
    fn made_ids_differ() {
        let ids: std::collections::HashSet<_> = (0..1000).map(|_| made()).collect();

        assert_eq!(ids.len(), 1000);
    }
}

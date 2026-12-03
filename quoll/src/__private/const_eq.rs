//! The equality of two strings in a `const fn`, where `==` on `str` is not const: the checks of a contract run at
//! compile time.

/// Whether two strings are one.
pub(crate) const fn same(first: &str, second: &str) -> bool {
    let (first, second) = (first.as_bytes(), second.as_bytes());
    if first.len() != second.len() {
        return false;
    }

    let mut i = 0;
    while i < first.len() {
        if first[i] != second[i] {
            return false;
        }
        i += 1;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const _: () = assert!(same("Key", "Key"));

    #[test]
    fn strings_are_the_same_only_byte_for_byte() {
        assert!(same("", ""));
        assert!(same("Key", "Key"));
        assert!(!same("Key", "Keys"));
        assert!(!same("Key", "key"));
        assert!(!same("Kéy", "Key"));
    }
}

//! The random bytes of getrandom 0.4, which quoll's client takes through `fastrand`, from the browser's Web Crypto.
//!
//! A workaround for nsh 0.11.1, which builds the web runtime with `getrandom_backend="custom"` and defines no backend:
//! it goes with the nsh version whose `nsh-platform-web` defines this hook, the code of its `src/random.rs` on `main`.

/// The hook of getrandom's custom backend, shared by its 0.3 and 0.4 releases. The bytes come from `__nsh_random_fill`,
/// which nsh's page gives the runtime.
#[expect(
    unsafe_code,
    reason = "the hook of getrandom's custom backend, until the nsh version that defines it"
)]
#[unsafe(no_mangle)]
unsafe extern "Rust" fn __getrandom_v03_custom(
    ptr: *mut u8,
    len: usize,
) -> Result<(), getrandom::Error> {
    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        fn __nsh_random_fill(ptr: *mut u8, len: usize) -> i32;
    }

    // SAFETY: getrandom gives a writable range of exactly `len` bytes, which the browser fills before it returns.
    if unsafe { __nsh_random_fill(ptr, len) } == 0 {
        Ok(())
    } else {
        Err(getrandom::Error::UNSUPPORTED)
    }
}

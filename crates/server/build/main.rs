//! Build script: the build identity (`meta`) and the embedded web UI (`ui`), written to `$OUT_DIR`.
//!
//! Inputs: `UNIWRT_VERSION`, `UNIWRT_COMMIT`, `SOURCE_DATE_EPOCH` and `UNIWRT_WEB_DIST`
//! (docs/dev/BUILD.md). `civil` is shared with the crate's unit tests.

mod civil;
mod meta;
mod ui;

use std::{env, error::Error, path::PathBuf};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is not set")?);
    meta::generate(&out_dir)?;
    // mimalloc 3.7's 64-bit C11 atomics need `__atomic_load` on i686; provide it in the static
    // link against rustc's self-contained musl (which has no libatomic).
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86") {
        cc::Build::new()
            .file(manifest_dir.join("csrc/atomic_compat.c"))
            .compile("uniwrt_atomic_compat");
    }
    ui::generate(&manifest_dir, &out_dir)
}

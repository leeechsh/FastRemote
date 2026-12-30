//! An iOS app cannot load a library from beside it: the engine (`engine.rs`) is linked in.
//! tools/build-ios-engine.sh makes it, and tools/build-ios-ffi.sh says where it is.

use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(engine_linked)");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=FASTREMOTE_ENGINE_LIBS");
    let Some(libs) = env::var_os("FASTREMOTE_ENGINE_LIBS").filter(|_| env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "ios")) else {
        return;
    };
    let dir = PathBuf::from(libs).join(env::var("TARGET").unwrap());
    let lib = dir.join("libfastremote_engine.a");
    assert!(lib.exists(), "no engine at {}", lib.display());
    println!("cargo:rerun-if-changed={}", lib.display());
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=fastremote_engine");
    println!("cargo:rustc-cfg=engine_linked");
}

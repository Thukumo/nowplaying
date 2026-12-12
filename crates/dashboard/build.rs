use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(dashboard_assets)");
    println!("cargo:rerun-if-env-changed=NOWPLAYING_DASHBOARD_DIST");

    // The wasm build cannot contain a server-side hydration bundle.
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let dist_env = env::var_os("NOWPLAYING_DASHBOARD_DIST");
    let dist = dist_env.as_ref().map_or_else(
        || {
            PathBuf::from(
                env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo"),
            )
            .join("dist")
        },
        PathBuf::from,
    );

    let js = dist.join("dashboard.js");
    let wasm = dist.join("dashboard_bg.wasm");
    println!("cargo:rerun-if-changed={}", js.display());
    println!("cargo:rerun-if-changed={}", wasm.display());

    if js.is_file() && wasm.is_file() {
        fs::copy(&js, out_dir.join("dashboard.js")).expect("cannot copy dashboard.js");
        fs::copy(&wasm, out_dir.join("dashboard_bg.wasm")).expect("cannot copy dashboard_bg.wasm");
        println!("cargo:rustc-cfg=dashboard_assets");
    } else if dist_env.is_some() {
        panic!(
            "NOWPLAYING_DASHBOARD_DIST points at {}, but dashboard.js and/or \
             dashboard_bg.wasm are missing",
            dist.display()
        );
    } else {
        // Plain cargo builds are SSR-only; `nix build` always provides a bundle.
        fs::write(out_dir.join("dashboard.js"), "").expect("cannot write placeholder");
        fs::write(out_dir.join("dashboard_bg.wasm"), []).expect("cannot write placeholder");
        println!(
            "cargo:warning=dashboard hydration bundle not found in {}; building SSR-only",
            dist.display()
        );
    }
}

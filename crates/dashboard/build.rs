use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=NOWPLAYING_DASHBOARD_DIST");

    // The wasm build cannot contain a server-side hydration bundle.
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let dist = env::var_os("NOWPLAYING_DASHBOARD_DIST").map_or_else(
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

    // There is no SSR-only build: serving the page without the hydration bundle
    // would silently drop interactivity. Build the bundle first with
    // `scripts/dev-build.sh`, or point NOWPLAYING_DASHBOARD_DIST at a
    // `wasm-bindgen --target web` output directory.
    assert!(
        js.is_file() && wasm.is_file(),
        "dashboard hydration bundle missing in {}: build it with \
         scripts/dev-build.sh, or set NOWPLAYING_DASHBOARD_DIST to a \
         wasm-bindgen --target web output directory",
        dist.display()
    );

    fs::copy(&js, out_dir.join("dashboard.js")).expect("cannot copy dashboard.js");
    fs::copy(&wasm, out_dir.join("dashboard_bg.wasm")).expect("cannot copy dashboard_bg.wasm");
}

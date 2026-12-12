{
  lib,
  rustPlatform,
  lld,
  wasm-bindgen-cli,
}:

rustPlatform.buildRustPackage {
  pname = "nowplaying-dashboard-hydration";
  version = "0.1.0";

  src = lib.cleanSource ../.;
  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [
    lld
    wasm-bindgen-cli
  ];

  doCheck = false;

  # The Rust build hook pins --target to the native platform, so drive cargo
  # ourselves for the wasm target.
  buildPhase = ''
    runHook preBuild

    cargo build \
      --offline \
      --locked \
      --profile release \
      --package nowplaying-dashboard \
      --target wasm32-unknown-unknown \
      --lib \
      --no-default-features \
      --features hydrate

    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall

    mkdir -p $out
    wasm-bindgen \
      --target web \
      --no-typescript \
      --out-dir $out \
      --out-name dashboard \
      target/wasm32-unknown-unknown/release/nowplaying_dashboard.wasm

    test -s $out/dashboard.js
    test -s $out/dashboard_bg.wasm
    grep -q 'export function hydrate' $out/dashboard.js

    runHook postInstall
  '';

  meta = {
    description = "Server-side rendering hydration bundle for nowplaying-dashboard";
    license = lib.licenses.mit;
  };
}

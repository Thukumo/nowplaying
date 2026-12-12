{
  lib,
  rustPlatform,
  lld,
  wasm-bindgen-cli,
}:

let
  # wasm-bindgen embeds its version in the generated wasm/JS pair and refuses
  # to process a module built by a different version, so the CLI must match
  # the crate version in Cargo.lock exactly. nix/wasm-bindgen-cli.nix derives
  # the CLI from that same lock file; this assertion also guards callers that
  # pass their own wasm-bindgen-cli.
  lock = builtins.fromTOML (builtins.readFile ../Cargo.lock);
  lockedWasmBindgen = lib.findFirst (package: package.name == "wasm-bindgen") null (
    lock.package or [ ]
  );

  expectedVersion =
    if lockedWasmBindgen == null then
      throw "nix/hydration.nix: Cargo.lock has no `wasm-bindgen` package."
    else
      lockedWasmBindgen.version;
in
assert lib.assertMsg (wasm-bindgen-cli.version == expectedVersion) ''
  wasm-bindgen CLI version mismatch:
    nix/hydration.nix uses wasm-bindgen-cli ${wasm-bindgen-cli.version}
    Cargo.lock pins wasm-bindgen ${expectedVersion}

  The wasm-bindgen CLI and the `wasm-bindgen` crate must have exactly the same
  version. Update Cargo.lock (`cargo update -p wasm-bindgen`) and the
  wasm-bindgen-cli version together, or pass a matching CLI to
  nix/hydration.nix.
'';

rustPlatform.buildRustPackage {
  pname = "nowplaying-dashboard-hydration";
  version = "0.1.0";

  # `cleanSource` drops VCS metadata but not local build output. Copying
  # `target/` (potentially gigabytes, and changing under our feet) into the
  # derivation makes the build depend on the developer's working tree, so
  # filter it out along with the generated hydration bundle directory.
  src = lib.cleanSourceWith {
    src = ../.;
    filter =
      path: type:
      lib.cleanSourceFilter path type
      && !(builtins.elem (baseNameOf path) [
        "target"
        "dist"
      ]);
  };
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

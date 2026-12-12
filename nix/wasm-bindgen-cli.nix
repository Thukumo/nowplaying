# Resolve the wasm-bindgen CLI to the exact `wasm-bindgen` crate version
# recorded in Cargo.lock.
#
# wasm-bindgen embeds its version in the generated wasm/JS pair and refuses to
# process a module built by a different version, so the CLI and the crate must
# always match. Cargo.lock is the source of truth for the crate version;
# nixpkgs keeps one pinned `wasm-bindgen-cli_<version>` package per released
# CLI version, so selecting that attribute keeps the CLI fixed even when the
# nixpkgs input moves forward.
#
# Upgrade procedure:
#   1. Bump `wasm-bindgen` in Cargo.toml/Cargo.lock (`cargo update -p
#      wasm-bindgen`). Keep `web-sys` pinned to the matching release.
#   2. Run `nix build .#hydration` (or `nix eval .#wasm-bindgen-cli.version`).
#   3. If evaluation reports that the pinned nixpkgs revision has no
#      `wasm-bindgen-cli_<version>` attribute, update the nixpkgs input to a
#      revision that packages the new CLI version:
#        nix flake update nixpkgs
#      nixpkgs keeps older versioned attributes for compatibility, so this is
#      only needed when Cargo.lock moves to a newer wasm-bindgen release.
{ pkgs }:

let
  inherit (pkgs) lib;

  cargoLock = builtins.fromTOML (builtins.readFile ../Cargo.lock);
  wasmBindgen = lib.findFirst (package: package.name == "wasm-bindgen") null (
    cargoLock.package or [ ]
  );

  version =
    if wasmBindgen == null then
      throw ''
        nix/wasm-bindgen-cli.nix: Cargo.lock has no `wasm-bindgen` package.
        Add wasm-bindgen to the dashboard's `hydrate` feature before building
        the hydration bundle.
      ''
    else
      wasmBindgen.version;

  # nixpkgs names pinned CLI packages with dots replaced by underscores,
  # e.g. wasm-bindgen-cli_0_2_121.
  attribute = "wasm-bindgen-cli_${lib.replaceStrings [ "." ] [ "_" ] version}";
in
if builtins.hasAttr attribute pkgs then
  pkgs.${attribute}
else
  throw ''
    nix/wasm-bindgen-cli.nix: Cargo.lock pins wasm-bindgen ${version}, but the
    pinned nixpkgs revision does not provide `${attribute}`.

    Update the nixpkgs input to a revision that packages that CLI version:

        nix flake update nixpkgs

    If nixpkgs has not picked the version up yet, keep Cargo.lock on a
    wasm-bindgen release whose CLI nixpkgs already provides. The CLI and the
    wasm-bindgen crate must always have exactly the same version.
  ''

{
  description = "Self-hosted now playing server with a ListenBrainz-compatible API";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      server = pkgs.callPackage ./nix/package.nix {
        rustPlatform = pkgs.pkgsStatic.rustPlatform;
        pname = "nowplaying-server";
        bin = "nowplaying";
        testFlags = [
          "--package"
          "nowplaying-api"
        ];
      };
      client = pkgs.callPackage ./nix/package.nix {
        pname = "nowplaying-client";
        bin = "nowplaying-client";
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.dbus ];
      };
      # The wasm-bindgen CLI must match the `wasm-bindgen` crate version in
      # Cargo.lock, not whatever version the nixpkgs `wasm-bindgen-cli`
      # attribute currently points at. This keeps nixpkgs updates from
      # changing the CLI underneath the dashboard build.
      wasmBindgenCli = import ./nix/wasm-bindgen-cli.nix { inherit pkgs; };
      hydration = pkgs.callPackage ./nix/hydration.nix {
        wasm-bindgen-cli = wasmBindgenCli;
      };
      dashboard = pkgs.callPackage ./nix/package.nix {
        rustPlatform = pkgs.pkgsStatic.rustPlatform;
        pname = "nowplaying-dashboard";
        bin = "nowplaying-dashboard";
        extraEnv = {
          NOWPLAYING_DASHBOARD_DIST = hydration;
        };
      };
    in
    {
      packages.${system} = {
        default = server;
        server = server;
        client = client;
        inherit hydration;
        wasm-bindgen-cli = wasmBindgenCli;
        dashboard = dashboard;
        image = pkgs.callPackage ./nix/image.nix {
          pkg = server;
          cmd = "/bin/nowplaying";
          name = "nowplaying";
        };
        image-dashboard = pkgs.callPackage ./nix/image.nix {
          pkg = dashboard;
          cmd = "/bin/nowplaying-dashboard";
          name = "nowplaying-dashboard";
        };
      };

      devShells.${system}.default = pkgs.mkShell {
        packages = with pkgs; [
          cargo
          rustc
          rustfmt
          clippy
          rust-analyzer
          pkg-config
          dbus
          lld
          wasmBindgenCli
        ];
      };

      formatter.${system} = nixpkgs.legacyPackages.${system}.nixfmt-tree;
    };
}

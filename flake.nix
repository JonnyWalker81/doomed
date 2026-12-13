{
  description = "doomed: a terminal Emacs in Rust that runs a Doom Emacs config";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, rust-overlay, ... }:
    let
      systems = [ "aarch64-darwin" "x86_64-darwin" "aarch64-linux" "x86_64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system:
        f (import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; }));
    in
    {
      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          packages = [
            # The toolchain rust-toolchain.toml pins, with rustfmt and clippy.
            (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml)
            pkgs.pkg-config
            pkgs.zlib
            # tools/tty-check, tools/bench and the Doom batch harness.
            pkgs.python3
            pkgs.git
          ]
          # macOS opens Fontconfig at run time and builds FreeType from its
          # bundled source (romacs-font's Cargo.toml); Linux links both.
          ++ pkgs.lib.optionals pkgs.stdenv.isLinux [
            pkgs.fontconfig
            pkgs.freetype
            pkgs.expat
          ];
          # The launcher tools/install.sh writes sets this too.
          shellHook = ''
            export ROMACS_RUNTIME_ROOT="$PWD/vendor/romacs"
          '';
        };
      });
    };
}

{
  description = "Mia Agent, the configurable, easy to use, personal AI agent.";

  nixConfig = {
    extra-substituters = [ "https://mastermach50.cachix.org" ];
    extra-trusted-public-keys = [
      "mastermach50.cachix.org-1:tAE8Bm8oMXdo3W+VzuBu2ZahQ03B1Drk4ViZWHcs4j0="
    ];
  };

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      crane,
      fenix,
      nixpkgs,
    }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      fenixPkgs = fenix.packages."${system}";

      components = fenixPkgs.latest.withComponents [
        "cargo"
        "rustc"
        "rust-src"
        "clippy"
        "rustfmt"
        "rust-analyzer"
      ];

      toolchain = fenixPkgs.combine [
        components
        fenixPkgs.targets."x86_64-unknown-linux-gnu".latest.rust-std
        fenixPkgs.targets."x86_64-unknown-linux-musl".latest.rust-std
      ];

      craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;
      mia = pkgs.callPackage ./package.nix { inherit craneLib; };

      muslCc = pkgs.pkgsCross.musl64.stdenv.cc;
      muslPrefix = muslCc.targetPrefix;
    in
    {
      packages."${system}".default = mia;

      devShells."${system}".default = mia.overrideAttrs (old: {
        nativeBuildInputs =
          old.nativeBuildInputs
          ++ mia.runtimeDeps
          ++ [ muslCc ]
          ++ (with pkgs; [
            zig
            cargo-zigbuild
          ]);
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath mia.runtimeLibs;
        MIA_LOG = "off,warn";

        CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER = "${muslCc}/bin/${muslPrefix}gcc";
        CC_x86_64_unknown_linux_musl = "${muslCc}/bin/${muslPrefix}gcc";
        CXX_x86_64_unknown_linux_musl = "${muslCc}/bin/${muslPrefix}g++";
        AR_x86_64_unknown_linux_musl = "${muslCc.bintools.bintools}/bin/${muslPrefix}ar";
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-L native=${pkgs.libxcb}/lib";
      });
    };
}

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
      fenixComplete = fenix.packages."${system}".complete;
      craneLib = (crane.mkLib pkgs).overrideToolchain fenixComplete.toolchain;
      mia = pkgs.callPackage ./package.nix { inherit craneLib; };
    in
    {
      packages."${system}".default = mia;
      devShells."${system}".default = mia.overrideAttrs (old: {
        nativeBuildInputs = old.nativeBuildInputs ++ mia.runtimeDeps;
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath mia.runtimeLibs;
        MIA_LOG = "off,warn";
      });
    };
}

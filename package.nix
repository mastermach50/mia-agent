# Modified by Mia (deepseek/deepseek-v4.1-flash-1017) — 2026-12-12
# Added the system dependencies required by gpui-kit / xberg so the package
# builds outside the dev shell.
{
  bash,
  bubblewrap,
  craneLib,
  fd,
  lib,
  makeWrapper,
  python3,
  pandoc,
  typst,
  grim,
  texliveFull,
  ripgrep,
  tree,
  pkg-config,
  expat,
  fontconfig,
  freetype,
  libX11,
  libxcb,
  libxkbcommon,
  wayland,
  vulkan-loader,
  libglvnd,
}:
let
  runtimeDeps = [
    bubblewrap
    tree
    python3
    bash
    ripgrep
    fd
    grim
    pandoc
    typst
    texliveFull
  ];

  runtimeLibs = [
    vulkan-loader
    libglvnd
    libxkbcommon
    wayland
    fontconfig
    freetype
  ];

  commonArgs = {
    src = craneLib.cleanCargoSource ./.;
    strictDeps = true;
    nativeBuildInputs = [
      makeWrapper
      pkg-config
    ];
    buildInputs = [
      expat
      fontconfig
      freetype
      libX11
      libxcb
      libxkbcommon
      wayland
      vulkan-loader
    ];
  };

  cargoArtifacts = craneLib.buildDepsOnly commonArgs;
in
craneLib.buildPackage (
  commonArgs
  // {
    inherit cargoArtifacts;

    passthru = { inherit runtimeDeps runtimeLibs; };

    # Some tests exist for inspecting the data from APIs which will never pass
    # in a nix build environment
    doCheck = false;

    postInstall = ''
      wrapProgram $out/bin/mia \
        --prefix PATH : ${lib.makeBinPath runtimeDeps} \
        --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath runtimeLibs}
    '';

    meta = {
      description = "The configurable, easy to use, personal AI agent.";
      homepage = "https://github.com/mastermach50/mia-agent";
      license = lib.licenses.mit;
      maintainers = with lib.maintainers; [ mastermach50 ];
      mainProgram = "mia";
    };
  }
)

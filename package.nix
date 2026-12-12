# Modified by Mia (deepseek/deepseek-v4.1-flash-1017) — 2026-12-12
# Added the system dependencies required by gpui-kit / xberg so the package
# builds outside the dev shell.
{
  bash,
  craneLib,
  fd,
  lib,
  makeWrapper,
  python3,
  pandoc,
  typst,
  texliveFull,
  ripgrep,
  tree,
  # build-time
  pkg-config,
  # build + link inputs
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
    tree
    python3
    bash
    ripgrep
    fd
    pandoc
    typst
    texliveFull
  ];

  # Libraries dlopen'd at runtime (vulkan, EGL, wayland-client, xkbcommon) can't
  # be found through the linker rpath, so expose them via LD_LIBRARY_PATH.
  runtimeLibs = [
    vulkan-loader
    libglvnd
    libxkbcommon
    wayland
    fontconfig # dlopen'd by font-kit (yeslogic-fontconfig-sys)
    freetype # fontconfig's backend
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

    # The unit tests hit the network and write to $HOME, which the sandbox
    # forbids; run them outside the Nix build instead.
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

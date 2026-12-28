{
  lib,
  stdenv,
  rustPlatform,
  pkgsStatic,
  makeWrapper,
  opencode,
  podman,
  passt,
  git,
  procps,
  util-linux,
  libcap,
}:

let
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;
  vmVersion = (builtins.fromTOML (builtins.readFile ../vm/Cargo.toml)).package.version;

  # Keep the build context to the Rust workspace and the built-in image
  # definitions; this excludes packaging tarballs/src/pkg, target dirs, VM
  # sources, docs, and development tooling.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
      ../packaging/images
    ];
  };

  vmSrc = lib.fileset.toSource {
    root = ../vm;
    fileset = lib.fileset.unions [
      ../vm/Cargo.toml
      ../vm/Cargo.lock
      ../vm/src
      ../vm/templates
    ];
  };

  # The MCP shim is bind-mounted into arbitrary user images, so build it as a
  # truly static executable (pkgsStatic uses the musl-static target on Linux).
  skyboxMcp = pkgsStatic.rustPlatform.buildRustPackage {
    pname = "skybox-mcp";
    inherit version src;

    cargoLock = {
      lockFile = ../Cargo.lock;
    };

    cargoBuildFlags = [ "-p" "skybox-mcp" ];
    # The main workspace derivation already runs the workspace test suite;
    # skip a second static test build for the shim.
    doCheck = false;

    meta = {
      description = "Credential-free MCP shim for skybox session containers";
      license = lib.licenses.mit;
      mainProgram = "skybox-mcp";
      platforms = lib.platforms.linux;
    };
  };

  # `skybox vm` is x86_64-only in the Arch package (the crate hardcodes the
  # amd64 QEMU binary and cloud image); omit it on aarch64.
  skyboxVm =
    if stdenv.hostPlatform.isx86_64 then
      rustPlatform.buildRustPackage {
        pname = "opencode-vm";
        version = vmVersion;
        src = vmSrc;

        cargoLock = {
          lockFile = ../vm/Cargo.lock;
        };

        meta = {
          description = "Disposable libvirt test guests for skybox";
          license = lib.licenses.mit;
          mainProgram = "vm";
          platforms = lib.platforms.linux;
        };
      }
    else
      null;
in
rustPlatform.buildRustPackage {
  pname = "skybox";
  inherit version src;

  cargoLock = {
    lockFile = ../Cargo.lock;
  };

  # `crates/skybox-cli/src/install.rs` reads SKYBOX_PREFIX with option_env! and
  # compiles `$prefix/bin/...` and `$prefix/share/skybox/images` into the
  # launcher. `placeholder "out"` resolves to this package's store path, so no
  # runtime SKYBOX_* path overrides are needed in the wrapper.
  env.SKYBOX_PREFIX = placeholder "out";

  cargoBuildFlags = [ "-p" "skybox-cli" "-p" "skybox-bridge" ];

  nativeBuildInputs = [ makeWrapper ];
  nativeCheckInputs = [ git procps ];

  postInstall = ''
    install -Dm755 ${skyboxMcp}/bin/skybox-mcp "$out/bin/skybox-mcp"
    install -Dm644 packaging/images/default/Containerfile \
      "$out/share/skybox/images/default/Containerfile"
    install -Dm644 packaging/images/bases/arch-1/Containerfile \
      "$out/share/skybox/images/bases/arch-1/Containerfile"
    ${lib.optionalString stdenv.hostPlatform.isx86_64 ''
      install -Dm755 ${skyboxVm}/bin/vm "$out/bin/skybox-vm"
    ''}
    wrapProgram "$out/bin/skybox" \
      --prefix PATH : "/run/wrappers/bin:${lib.makeBinPath [ opencode podman passt git util-linux libcap ]}"
  '';

  meta = {
    description = "Run OpenCode in rootless Podman session containers";
    license = lib.licenses.mit;
    mainProgram = "skybox";
    platforms = lib.platforms.linux;
  };

  passthru = {
    skyboxMcp = skyboxMcp;
    skyboxVm = skyboxVm;
  };
}

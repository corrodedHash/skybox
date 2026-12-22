# Imported by flake.nix, which supplies the flake's skybox package as the
# default for programs.skybox.package.
{
  config,
  lib,
  pkgs,
  skyboxPackage,
}:

let
  cfg = config.programs.skybox;
in
{
  options.programs.skybox = {
    enable = lib.mkEnableOption "skybox, a rootless Podman session sandbox for OpenCode";

    package = (lib.mkPackageOption pkgs "skybox" {
      default = null;
      extraDescription = ''
        Rootless Podman (`virtualisation.podman.enable` is enabled by default)
        and per-user `users.users.<name>.subUidRanges`/`subGidRanges` are
        required. This module creates no system services, accounts, or groups,
        and leaves subordinate UID/GID ranges and podman wrapper settings
        declarative.
      '';
    }) // {
      default = skyboxPackage;
      defaultText = lib.literalMD "the `skybox` package from this flake";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];
    virtualisation.podman.enable = lib.mkDefault true;
  };
}

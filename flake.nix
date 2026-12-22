{
  description = "Run OpenCode in rootless Podman session containers with a human-owned capability bridge";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];

      eachSystem =
        f:
        nixpkgs.lib.genAttrs systems (
          system: f nixpkgs.legacyPackages.${system}
        );

      nixosModule =
        { config, lib, pkgs, ... }:
        import ./nix/module.nix {
          inherit config lib pkgs;
          skyboxPackage = self.packages.${pkgs.stdenv.hostPlatform.system}.skybox;
        };
    in
    {
      packages = eachSystem (
        pkgs:
        let
          skybox = pkgs.callPackage ./nix/package.nix { };
        in
        {
          inherit skybox;
          default = skybox;
          "skybox-mcp" = skybox.passthru.skyboxMcp;
        }
      );

      nixosModules = {
        default = nixosModule;
        skybox = nixosModule;
      };
    };
}

{
  description = "A very basic flake";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs?ref=nixos-unstable";
  };

  outputs = { self, nixpkgs }: {
    packages = builtins.mapAttrs
      (system: pkgs: {
        default = self.packages.${system}.hoyoget;

        hoyoget = pkgs.callPackage ./nix/hoyoget.nix { };

        hdiffpatch = pkgs.callPackage ./nix/hdiffpatch.nix { };
      })
      nixpkgs.legacyPackages;
    devShells = builtins.mapAttrs
      (system: pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.cargo
            pkgs.rustc
            pkgs.pkg-config
            pkgs.openssl.dev
            self.packages.${system}.hdiffpatch
          ];
        };
      })
      nixpkgs.legacyPackages;
  };
}

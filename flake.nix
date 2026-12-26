{
  description = "Suz — a Subsonic music player for Linux and macOS";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  # 26.05 is the last nixpkgs release supporting Intel Macs.
  inputs.intelMac.url = "github:NixOS/nixpkgs/nixpkgs-26.05-darwin";

  outputs = { self, nixpkgs, intelMac }:
    let
      packagesFor = system: (if system == "x86_64-darwin" then intelMac else nixpkgs).legacyPackages.${system};
      eachSystem = nixpkgs.lib.genAttrs [
        "x86_64-linux" "aarch64-linux" "aarch64-darwin" "x86_64-darwin"
      ];
    in {
      packages = eachSystem (system: let
        pkgs = packagesFor system;
        suz = pkgs.callPackage ./package.nix { };
      in { inherit suz; default = suz; });

      apps = eachSystem (system: {
        default = {
          type = "app";
          program = "${self.packages.${system}.suz}/bin/suz";
          meta.description = "Run Suz";
        };
      });

      devShells = eachSystem (system: let
        pkgs = packagesFor system;
      in {
        default = if pkgs.stdenv.hostPlatform.isLinux then import ./shell.nix { inherit pkgs; }
          else pkgs.mkShell {
            inputsFrom = [ self.packages.${system}.suz ];
            packages = with pkgs; [ cargo rustc rustfmt clippy rust-analyzer ];
          };
      });
    };
}

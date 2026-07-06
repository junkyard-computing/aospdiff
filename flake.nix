{
  description = "aospdiff: host-side AOSP-vs-mainline differ family for felix/gs201 (dt first)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      # aospdiff is a HOST-side tool — it eats .dtb files on the host, so this is a native
      # build, not an aarch64-musl cross (the simpler half of felixprobe's flake).
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = nixpkgs.lib.genAttrs systems;
      pkgsFor = system: import nixpkgs { inherit system; };

      package = system:
        let pkgs = pkgsFor system;
        in pkgs.rustPlatform.buildRustPackage {
          pname = "aospdiff";
          version = "0.1.0";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          # `dt overlay` shells out to fdtoverlay (from dtc) at runtime; the overlay
          # integration tests need it on PATH, so wire it through for `nix flake check`.
          nativeBuildInputs = [ pkgs.makeWrapper ];
          buildInputs = [ pkgs.dtc ];
          postInstall = ''
            wrapProgram $out/bin/aospdiff \
              --prefix PATH : ${pkgs.lib.makeBinPath [ pkgs.dtc ]}
          '';
          meta = {
            description = "host-side AOSP-vs-mainline device-tree (and friends) differ";
            license = pkgs.lib.licenses.asl20;
            mainProgram = "aospdiff";
          };
        };
    in {
      packages = forAll (system: rec {
        aospdiff = package system;
        default = aospdiff;
      });

      apps = forAll (system: {
        aospdiff = {
          type = "app";
          program = "${self.packages.${system}.aospdiff}/bin/aospdiff";
          meta.description = "host-side AOSP-vs-mainline differ (dt node/irq/gpio/resolve/phandle)";
        };
        default = self.apps.${system}.aospdiff;
      });

      # `nix flake check` builds the package and runs the test suite in the dev shell.
      checks = forAll (system: {
        aospdiff = self.packages.${system}.aospdiff;
      });

      devShells = forAll (system:
        let pkgs = pkgsFor system;
        in {
          # dtc provides fdtoverlay (overlay merge seam) + dtc itself for building fixtures.
          default = pkgs.mkShell {
            packages = [ pkgs.cargo pkgs.rustc pkgs.rustfmt pkgs.clippy pkgs.dtc ];
          };
        });
    };
}

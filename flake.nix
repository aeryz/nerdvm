{
  description = "nerdvm dev shell";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, rust-overlay, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };
      toolchain = pkgs.rust-bin.stable.latest.default.override {
        extensions = [ "rust-src" "rust-analyzer" ];
        targets = [ "x86_64-unknown-none" ];
      };
      rustPlatform = pkgs.makeRustPlatform {
        cargo = toolchain;
        rustc = toolchain;
      };
      debugKernel = (pkgs.linux.override {
        enableCommonConfig = false;
        defconfig = "x86_64_defconfig";
        structuredExtraConfig = with pkgs.lib.kernel; {
          DEBUG_KERNEL = yes;
          DEBUG_INFO_NONE = no;
          DEBUG_INFO = yes;
          DEBUG_INFO_DWARF_TOOLCHAIN_DEFAULT = yes;
          GDB_SCRIPTS = yes;
          RANDOMIZE_BASE = no;
          SERIAL_8250 = yes;
          SERIAL_8250_CONSOLE = yes;
        };
      }).overrideAttrs (old: {
        postPatch = (old.postPatch or "") + ''
          patchShebangs lib/tests/module/gen_test_kallsyms.sh
        '';
      });
    in {
      packages.${system} = {
        debug-kernel = pkgs.runCommand "debug-kernel-${debugKernel.version}" { } ''
          mkdir -p $out
          ln -s ${debugKernel}/bzImage $out/bzImage
          ln -s ${debugKernel.dev}/vmlinux $out/vmlinux
          ln -s ${debugKernel.dev}/lib/modules/${debugKernel.modDirVersion}/source $out/source
          ln -s ${debugKernel.dev}/lib/modules/${debugKernel.modDirVersion}/build/.config $out/config
        '';

        extract-vmlinux = pkgs.linux-scripts.overrideAttrs (old: {
          meta = old.meta // {
            mainProgram = "extract-vmlinux";
          };
        });

        build-guest = rustPlatform.buildRustPackage {
          pname = "guest";
          version = "0.1.0";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          buildPhase = ''
            cargo build --release --offline -p guest --target x86_64-unknown-none
          '';
          installPhase = ''
            mkdir -p $out
            cp target/x86_64-unknown-none/release/guest $out/guest
          '';
          doCheck = false;
        };
      };

      devShells.${system}.default = pkgs.mkShell {
        packages = [ toolchain ];
      };
    };
}

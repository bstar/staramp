{
  description = "staramp — a Winamp-feel terminal music player";

  inputs = {
    nixpkgs.url = "nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    let
      # Home-manager module, so staramp can be installed and configured
      # declaratively the way the rest of a NixOS setup is.
      hmModule = { config, lib, pkgs, ... }:
        let cfg = config.programs.staramp;
        in {
          options.programs.staramp = {
            enable = lib.mkEnableOption "staramp terminal music player";
            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
              description = "The staramp package to use.";
            };
            libraryRoot = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              example = "/mnt/music";
              description = "Where the music library lives.";
            };
            playlistDir = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              description = ''
                Directory of .m3u playlists, read and written in place.
                Pointing this at MPD's own playlist directory is supported and
                intended: staramp writes the same URI form MPD does.
              '';
            };
            theme = lib.mkOption {
              type = lib.types.str;
              default = "winamp-classic";
            };
            stylix.enable = lib.mkEnableOption ''
              deriving a staramp theme from the active Stylix base16 scheme, so
              the player matches the rest of the desktop automatically
            '';
            settings = lib.mkOption {
              type = lib.types.attrs;
              default = { };
              description = "Extra config.toml settings, merged last.";
            };
          };

          config = lib.mkIf cfg.enable (lib.mkMerge [
            {
              home.packages = [ cfg.package ];
              # staramp keeps everything under one directory rather than
              # spreading it across the XDG roots, so this is not xdg.configFile.
              home.file.".local/staramp/config.toml".source =
                (pkgs.formats.toml { }).generate "staramp-config.toml" (
                  lib.filterAttrs (_: v: v != null) {
                    library_root = cfg.libraryRoot;
                    playlist_dir = cfg.playlistDir;
                    theme = if cfg.stylix.enable then "stylix" else cfg.theme;
                  } // cfg.settings
                );
            }
            (lib.mkIf cfg.stylix.enable {
              home.file.".local/staramp/themes/stylix.toml".text =
                let c = config.lib.stylix.colors;
                in ''
                  # Generated from the active Stylix scheme.
                  [meta]
                  name = "Stylix"
                  id = "stylix"
                  variant = "${config.stylix.polarity}"

                  [base16]
                '' + lib.concatMapStringsSep "\n"
                  (n: ''base${n} = "#${c."base${n}"}"'')
                  [ "00" "01" "02" "03" "04" "05" "06" "07"
                    "08" "09" "0A" "0B" "0C" "0D" "0E" "0F" ]
                  + "\n";
            })
          ]);
        };
    in
    {
      homeManagerModules.staramp = hmModule;
      homeManagerModules.default = hmModule;
      overlays.default = final: prev: {
        staramp = self.packages.${final.stdenv.hostPlatform.system}.default;
      };
    }
    # Explicit rather than eachDefaultSystem, which would also claim systems
    # nobody has built this on. ALSA and D-Bus are Linux-only and conditioned
    # out below; on darwin cpal reaches CoreAudio and there is no MPRIS.
    #
    # aarch64-darwin only. nixpkgs 26.11 dropped x86_64-darwin outright --
    # naming it here fails evaluation with a release note rather than a build
    # error, so an Intel Mac needs a 26.05 nixpkgs or the plain cargo build
    # documented in the README.
    // flake-utils.lib.eachSystem [
      "x86_64-linux"
      "aarch64-linux"
      "aarch64-darwin"
    ] (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};

        # One version, read rather than repeated. scripts/check-version.sh
        # asserts the copies that cannot be derived (Cargo.lock).
        cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);

        #   ffmpeg   : libavformat/libavcodec, linked in-process by ffmpeg-next
        #   alsa-lib : cpal's Linux backend (reaches PipeWire via pipewire-alsa)
        #   dbus     : MPRIS via zbus
        #
        # Neither of the last two exists on darwin: cpal goes to CoreAudio
        # through the SDK that stdenv already provides, and MPRIS is compiled
        # out entirely. `alsa-lib` is `platforms = linux`, so referring to it
        # unconditionally breaks *evaluation* there, not merely the build.
        linuxLibs = pkgsFor:
          pkgsFor.lib.optionals pkgsFor.stdenv.hostPlatform.isLinux [
            pkgsFor.alsa-lib
            pkgsFor.dbus
          ];
        # ALSA loads these with dlopen; linking alsa-lib alone does not include
        # the host's PipeWire/PulseAudio backend in a Nix runtime closure.
        alsaPlugins = pkgsFor: pkgsFor.buildEnv {
          name = "staramp-alsa-plugins";
          paths = [ pkgsFor.alsa-plugins pkgsFor.pipewire ];
          pathsToLink = [ "/lib/alsa-lib" ];
        };
        alsaPluginDir = pkgsFor:
          if pkgsFor.stdenv.hostPlatform.isLinux then
            # A Nix-linked libasound cannot load the host distro's PipeWire
            # or PulseAudio module and its glibc dependencies. Bundle matching
            # plugins for whichever one the host chooses as its default.
            pkgsFor.runCommand "staramp-alsa-plugins" { } ''
              mkdir -p $out
              ln -s ${pkgsFor.pipewire}/lib/alsa-lib/*.so $out/
              ln -s ${pkgsFor.alsa-plugins}/lib/alsa-lib/*.so $out/
            ''
          else "";
        runtimeLibs = [ pkgs.ffmpeg ] ++ linuxLibs pkgs;
        gpuLibs = pkgsFor: pkgsFor.lib.optionals pkgsFor.stdenv.hostPlatform.isLinux [
          pkgsFor.vulkan-loader pkgsFor.libGL
        ];
        # winit and softbuffer load these at runtime rather than link time.
        displayLibs = pkgsFor: gpuLibs pkgsFor ++ pkgsFor.lib.optionals
          pkgsFor.stdenv.hostPlatform.isLinux (with pkgsFor; [
            wayland libxkbcommon libx11 libxcursor libxrandr libxi libxcb
          ]);
        graphicsRuntime = pkgsFor: pkgsFor.buildEnv {
          name = "staramp-graphics-runtime";
          paths = displayLibs pkgsFor ++ [ pkgsFor.mesa ];
          pathsToLink = [ "/lib" "/share/vulkan/icd.d" ];
        };
        buildTools = with pkgs; [ pkg-config clang ];
        libclangPath = "${pkgs.llvmPackages.libclang.lib}/lib";

        # ffmpeg-next runs bindgen, which needs the headers of what it binds.
        bindgenArgs = pkgsFor:
          "-I${pkgsFor.ffmpeg.dev}/include"
          + pkgsFor.lib.optionalString pkgsFor.stdenv.hostPlatform.isLinux
            " -I${pkgsFor.alsa-lib.dev}/include";

        mkStaramp = { pkgsFor ? pkgs }:
          pkgsFor.rustPlatform.buildRustPackage {
            pname = "staramp";
            version = cargoToml.package.version;
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            buildFeatures = pkgsFor.lib.optional pkgsFor.stdenv.hostPlatform.isLinux "native-window";
            # starcore comes from a git tag rather than from crates.io, and
            # `cargoLock.lockFile` alone cannot fetch it: nix wants a hash for
            # every source it downloads. Two ways to give it one.
            #
            # `outputHashes` is the reproducible one, and it means a new hash
            # to compute and commit on every starcore tag -- a second place the
            # version lives, which is exactly the kind of copy that goes stale
            # between the bump and the person who notices.
            #
            # This asks nix's builtin `fetchGit` for it instead. The tag is
            # immutable and `Cargo.lock` records the revision it resolved to,
            # so what is fetched is still pinned; what is given up is the
            # fixed-output hash, which means this fetch happens outside the
            # sandbox and a build with no network cannot do it. That is the
            # right trade here: the lockfile is the pin, and a stale hash
            # nobody bumped is a worse failure than a build that needs the
            # network it was already going to use.
            cargoLock.allowBuiltinFetchGit = true;

            nativeBuildInputs = with pkgsFor; [ pkg-config clang makeWrapper ];
            buildInputs = [ pkgsFor.ffmpeg ] ++ linuxLibs pkgsFor ++ gpuLibs pkgsFor;

            LIBCLANG_PATH = "${pkgsFor.llvmPackages.libclang.lib}/lib";
            BINDGEN_EXTRA_CLANG_ARGS = bindgenArgs pkgsFor;
            STARAMP_ALSA_PLUGIN_DIR = alsaPluginDir pkgsFor;
            STARAMP_OPENSSL = "${pkgsFor.openssl.bin}/bin/openssl";

            # freedesktop assets, which mean nothing on macOS.
            postInstall = pkgsFor.lib.optionalString pkgsFor.stdenv.hostPlatform.isLinux ''
              install -Dm644 packaging/staramp.desktop \
                $out/share/applications/staramp.desktop
              install -Dm644 packaging/staramp.png \
                $out/share/icons/hicolor/256x256/apps/staramp.png
              install -Dm644 packaging/staramp.svg \
                $out/share/icons/hicolor/scalable/apps/staramp.svg
            '';

            postFixup = pkgsFor.lib.optionalString pkgsFor.stdenv.hostPlatform.isLinux ''
              test -f ${alsaPlugins pkgsFor}/lib/alsa-lib/libasound_module_pcm_pipewire.so
              test -f ${alsaPlugins pkgsFor}/lib/alsa-lib/libasound_module_pcm_pulse.so
              wrapProgram $out/bin/staramp \
                --set-default ALSA_PLUGIN_DIR ${alsaPlugins pkgsFor}/lib/alsa-lib \
                --prefix LD_LIBRARY_PATH : ${pkgsFor.lib.makeLibraryPath (displayLibs pkgsFor)}
            '';

            meta = with pkgsFor.lib; {
              description = "A Winamp-feel terminal music player for local libraries";
              homepage = "https://github.com/bstar/staramp";
              license = licenses.mit;
              mainProgram = "staramp";
              platforms = platforms.linux ++ platforms.darwin;
            };
          };
      in
      {
        packages = {
          default = mkStaramp { };
          staramp = mkStaramp { };
        } // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          alsa-plugins = alsaPlugins pkgs;
          graphics-runtime = graphicsRuntime pkgs;
        };

        # There was a `headless` package here, built against ffmpeg-headless
        # for release tarballs. It is gone. Its stated reason was a much
        # smaller closure, and when that was finally measured it was 300.7 MiB
        # against 303.8 MiB -- about 1%. It also had no consumer left: the
        # AppImage is built in a Debian container for its old glibc,
        # not from nix. What it did have was a cost, a second full compile of
        # the crate in CI, which is most of why a release sat unpublished for
        # forty minutes.
        #
        # (A fully static musl build was attempted and abandoned separately:
        # pkgsStatic cannot evaluate ffmpeg's transitive dependencies,
        # libpulseaudio via libopenmpt/mpg123 and then elfutils. The AppImage
        # covers that ground properly.)

        # `nix flake check` used to check nothing of its own. The package is
        # here because buildRustPackage runs `cargo test` as part of building
        # it, so one command covers the test suite too.
        checks = {
          inherit (self.packages.${system}) default;

          fmt = pkgs.runCommand "cargo-fmt"
            { nativeBuildInputs = [ pkgs.rustfmt ]; }
            ''
              cd ${./.}
              find src -name '*.rs' -print0 \
                | xargs -0 rustfmt --check --edition 2021
              touch $out
            '';
        };

        formatter = pkgs.nixpkgs-fmt;

        apps.default = flake-utils.lib.mkApp {
          drv = self.packages.${system}.default;
        };

        devShells.default = pkgs.mkShell ({
          packages = (with pkgs; [
            rustc cargo rustfmt clippy rust-analyzer
            # Loopback media fixtures and local change tracking.
            python3 gitMinimal openssl.bin
            # scripts/check-version.sh reads `cargo metadata`.
            jq
            # The licence and advisory gate CI runs, so it can be run here
            # first. `deny.toml` restricts git sources to CORE and the pinned
            # upstream Crossterm parser fix; this checks that allowlist too.
            cargo-deny
          ])
          ++ buildTools ++ runtimeLibs ++ gpuLibs pkgs;

          LIBCLANG_PATH = libclangPath;
          BINDGEN_EXTRA_CLANG_ARGS = bindgenArgs pkgs;
          STARAMP_ALSA_PLUGIN_DIR = alsaPluginDir pkgs;

          shellHook = ''
            echo "staramp devshell · rustc $(rustc --version | cut -d' ' -f2) · ffmpeg $(ffmpeg -version | head -1 | cut -d' ' -f3)"
          '';
        } // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          ALSA_PLUGIN_DIR = "${alsaPlugins pkgs}/lib/alsa-lib";
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (displayLibs pkgs);
        });
      });
}

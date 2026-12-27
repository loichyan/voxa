{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      rust-overlay,
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };
        inherit (pkgs) lib mkShell rust-bin;

        pjproject-voxa = pkgs.stdenv.mkDerivation (finalAttrs: {
          pname = "pjproject-voxa";
          version = "2.18";

          src = pkgs.fetchFromGitHub {
            owner = "pjsip";
            repo = "pjproject";
            tag = finalAttrs.version;
            hash = "sha256-fl9tYkYMTqThX5Wy3sPN10vnEsZ0Fq+ibE5807X4nrg=";
          };

          nativeBuildInputs = with pkgs; [
            cmake
            pkg-config
          ];

          buildInputs = with pkgs; [
            alsa-lib
            libopus
            libsamplerate
            libv4l
            libvpx
            libyuv
            openh264
            openssl
            util-linux
          ];

          cmakeFlags = [
            (pkgs.lib.cmakeBool "BUILD_SHARED_LIBS" true)
            (pkgs.lib.cmakeBool "BUILD_TESTING" false)
            (pkgs.lib.cmakeBool "PJ_WITH_CXX" true)
            (pkgs.lib.cmakeBool "PJ_BUILD_PJSUA2" false)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_VIDEO" true)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_LIBYUV" true)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_OPEN_H264_CODEC" true)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_VPX_CODEC" true)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_OPUS_CODEC" true)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_VIDEODEV_V4L2" true)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_VIDEODEV_SDL" false)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_FFMPEG" false)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_SRTP" false)
            (pkgs.lib.cmakeBool "PJMEDIA_WITH_AUDIODEV_ALSA" true)
          ];

          meta = with lib; {
            description = "PJSIP 2.18 built with video, libyuv, Opus, OpenH264, VP8, V4L2, and ALSA";
            homepage = "https://www.pjsip.org/";
            license = licenses.gpl2Plus;
            platforms = platforms.linux;
          };
        });

        runtimeLibs = with pkgs; [
          fontconfig
          freetype
          libGL
          libX11
          libXcursor
          libXi
          libXrandr
          libxkbcommon
          vulkan-loader
          wayland
        ];

        rustupToolchain = (lib.importTOML ./rust-toolchain.toml).toolchain;
        rustDev = rust-bin.fromRustupToolchain rustupToolchain;
      in
      {
        packages = {
          inherit pjproject-voxa;
        };

        devShells.default = mkShell {
          LD_LIBRARY_PATH = lib.makeLibraryPath runtimeLibs;
          packages = [
            pjproject-voxa
            rustDev
          ]
          ++ runtimeLibs
          ++ (with pkgs; [
            alsa-lib
            cmake
            gcc
            libopus
            libsamplerate
            libv4l
            libvpx
            libyuv
            openh264
            openssl
            pkg-config
          ]);

          shellHook = ''
            if [ -z "''${VK_DRIVER_FILES:-}" ] && [ -d /run/opengl-driver/share/vulkan/icd.d ]; then
              vk_icds=$(find /run/opengl-driver/share/vulkan/icd.d -maxdepth 1 -name '*.json' | paste -sd:)
              if [ -n "$vk_icds" ]; then
                export VK_DRIVER_FILES="$vk_icds"
              fi
            fi
          '';
        };
      }
    );
}

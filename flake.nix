{
  description = "Voxa - Linux-first 1v1 SIP audio/video and Markdown IM softphone";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/0239e8531fa85b5e6c75eb4bac462c20a9aae230";
  };

  outputs =
    { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };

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

        meta = with pkgs.lib; {
          description = "PJSIP 2.18 built with video, libyuv, Opus, OpenH264, VP8, V4L2, and ALSA";
          homepage = "https://www.pjsip.org/";
          license = licenses.gpl2Plus;
          platforms = platforms.linux;
        };
      });

      runtimeLibs = with pkgs; [
        wayland
        libxkbcommon
        libGL
        fontconfig
        freetype
        xorg.libX11
        xorg.libXcursor
        xorg.libXi
        xorg.libXrandr
      ];
    in
    {
      packages.${system} = {
        inherit pjproject-voxa;
        default = pjproject-voxa;
      };

      devShells.${system}.default = pkgs.mkShell {
        nativeBuildInputs = with pkgs; [
          cargo
          clippy
          cmake
          gcc
          pkg-config
          rustc
          rustfmt
        ];

        buildInputs = [
          pjproject-voxa
        ]
        ++ (with pkgs; [
          alsa-lib
          libopus
          libsamplerate
          libv4l
          libvpx
          libyuv
          openh264
          openssl
          util-linux
        ])
        ++ runtimeLibs;

        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
      };
    };
}

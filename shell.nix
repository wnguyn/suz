{ pkgs ? import <nixpkgs> { } }:

let
  nativeLibs = with pkgs; [
    alsa-lib
    dbus
    fontconfig
    freetype
    libglvnd
    libxkbcommon
    vulkan-headers
    vulkan-loader
    wayland
    wayland-protocols
    libx11
    libxcb
    libxcursor
    libxext
    libxfixes
    libxi
    libxrandr
    libxrender
    openssl
    opusfile
    sqlite
    zstd
  ];
  buildTools = with pkgs; [
    cargo
    rustc
    rustfmt
    clippy
    rust-analyzer
    pkg-config
    clang
    cmake
    wayland-scanner
    xdotool
    python3Packages.pillow
  ];
in
pkgs.mkShell {
  packages = buildTools ++ nativeLibs;
  LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
  LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath nativeLibs;
  shellHook = ''
    echo "suz dev shell — $(rustc --version)"
  '';
}

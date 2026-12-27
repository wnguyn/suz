{ lib, stdenv, rustPlatform, pkg-config, makeWrapper, makeDesktopItem,
  opusfile, openssl, sqlite, zstd, alsa-lib, dbus, fontconfig, freetype,
  libglvnd, libxkbcommon, vulkan-loader, vulkan-headers, wayland, wayland-protocols,
  libx11, libxcb, libxcursor, libxext, libxfixes, libxi, libxrandr, libxrender }:
let
  inherit (stdenv.hostPlatform) isLinux isDarwin;
  linuxLibs = [ alsa-lib dbus fontconfig freetype libglvnd libxkbcommon vulkan-loader
    wayland libx11 libxcb libxcursor libxext libxfixes libxi libxrandr libxrender ];
  desktop = makeDesktopItem {
    name = "dev.suz.player";
    desktopName = "Suz";
    exec = "suz";
    icon = "dev.suz.player";
    startupWMClass = "dev.suz.player";
    categories = [ "AudioVideo" "Audio" "Player" ];
  };
in rustPlatform.buildRustPackage {
  pname = "suz";
  version = (lib.importTOML ./Cargo.toml).package.version;
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./assets ./dev/fixtures ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  nativeBuildInputs = [ pkg-config rustPlatform.bindgenHook ] ++ lib.optional isLinux makeWrapper;
  buildInputs = [ opusfile sqlite openssl zstd ]
    ++ lib.optionals isLinux (linuxLibs ++ [ vulkan-headers wayland-protocols ]);
  env.SUZ_PACKAGED = "1";
  postInstall = lib.optionalString isLinux ''
    wrapProgram "$out/bin/suz" --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath linuxLibs}
    install -Dm644 assets/azumanga_music_icon.png "$out/share/icons/hicolor/256x256/apps/dev.suz.player.png"
    install -Dm644 ${desktop}/share/applications/dev.suz.player.desktop "$out/share/applications/dev.suz.player.desktop"
  '' + lib.optionalString isDarwin ''
    app="$out/Applications/suz.app/Contents"
    mkdir -p "$app/MacOS" "$app/Resources"
    install -m644 assets/Suz.icns "$app/Resources/Suz.icns"
    mv "$out/bin/suz" "$app/MacOS/suz"
    ln -s "$app/MacOS/suz" "$out/bin/suz"
    cat > "$app/Info.plist" <<EOF
    <?xml version="1.0" encoding="UTF-8"?>
    <plist version="1.0"><dict>
      <key>CFBundleExecutable</key><string>suz</string>
      <key>CFBundleIconFile</key><string>Suz.icns</string>
      <key>CFBundleIdentifier</key><string>dev.suz.player</string>
      <key>CFBundleName</key><string>suz</string>
      <key>CFBundleDisplayName</key><string>suz</string>
      <key>CFBundlePackageType</key><string>APPL</string>
      <key>CFBundleShortVersionString</key><string>$version</string>
      <key>CFBundleVersion</key><string>$version</string>
      <key>NSHighResolutionCapable</key><true/>
    </dict></plist>
    EOF
  '';
  meta = {
    description = "Album-oriented Navidrome/Subsonic music player";
    license = lib.licenses.mit;
    mainProgram = "suz";
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
}

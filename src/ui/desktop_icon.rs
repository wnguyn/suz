//! Integrate the bundled Azumanga icon with the desktop environment.
//! GPUI has no cross-platform window-icon setter, so set `_NET_WM_ICON` on
//! X11 directly and install a matching .desktop entry for Wayland/KDE.

const ICON: &[u8] = include_bytes!("../../assets/azumanga_music_icon.png");
const APP_ID: &str = "dev.suz.player";

/// Write the icon and desktop entry only when they change. KDE matches the
/// Wayland app_id to `dev.suz.player.desktop` and reads the icon path there.
pub fn install() {
    let Some(data_dir) = dirs::data_dir() else {
        return;
    };
    let icon_path = data_dir.join("icons").join(format!("{APP_ID}.png"));
    let desktop_path = data_dir
        .join("applications")
        .join(format!("{APP_ID}.desktop"));
    let desktop = format!(
        "[Desktop Entry]\nType=Application\nName=suz\nComment=Album-oriented Navidrome player\nExec=suz\nIcon={}\nStartupWMClass={APP_ID}\nTerminal=false\nCategories=AudioVideo;Audio;Player;\n",
        icon_path.display()
    );
    let mut changed = write_if_changed(&icon_path, ICON);
    changed |= write_if_changed(&desktop_path, desktop.as_bytes());
    // KDE caches application icons in ksycoca. Only rebuild when installing.
    if changed {
        let _ = std::process::Command::new("kbuildsycoca6")
            .arg("--noincremental")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

fn write_if_changed(path: &std::path::Path, bytes: &[u8]) -> bool {
    if std::fs::read(path).is_ok_and(|old| old == bytes) {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    if let Err(error) = std::fs::create_dir_all(parent).and_then(|_| std::fs::write(path, bytes)) {
        log::warn!(
            "could not install desktop icon at {}: {error}",
            path.display()
        );
        return false;
    }
    true
}

/// On X11, find the top-level window carrying our PID and publish a 256px
/// ARGB `_NET_WM_ICON` property. Runs on a background thread after the window
/// exists so startup and rendering are not blocked. Wayland/KDE instead reads
/// the installed desktop entry via the `dev.suz.player` app id.
pub fn set_x11_icon_if_needed() {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return;
    }
    std::thread::spawn(|| {
        if let Err(error) = set_icon_property_for_this_process() {
            log::debug!("could not set X11 window icon: {error}");
        }
    });
}

fn icon_argb() -> Result<Vec<u32>, String> {
    let image = image::load_from_memory(ICON).map_err(|e| e.to_string())?;
    let image = image.thumbnail(256, 256).to_rgba8();
    let (width, height) = image.dimensions();
    let mut out = Vec::with_capacity(2 + (width * height) as usize);
    out.push(width);
    out.push(height);
    for pixel in image.pixels() {
        out.push(
            (u32::from(pixel[3]) << 24)
                | (u32::from(pixel[0]) << 16)
                | (u32::from(pixel[1]) << 8)
                | u32::from(pixel[2]),
        );
    }
    Ok(out)
}

fn set_icon_property_for_this_process() -> Result<(), String> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    use x11rb::wrapper::ConnectionExt as _;
    let (conn, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
    let root = conn.setup().roots[screen].root;
    let icon_atom = conn
        .intern_atom(false, b"_NET_WM_ICON")
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?
        .atom;
    let pid_atom = conn
        .intern_atom(false, b"_NET_WM_PID")
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?
        .atom;
    let pid = std::process::id();
    let mut data = None;
    for _ in 0..60 {
        let tree = conn
            .query_tree(root)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        for &window in &tree.children {
            let Ok(cookie) = conn.get_property(false, window, pid_atom, AtomEnum::CARDINAL, 0, 1)
            else {
                continue;
            };
            let Ok(reply) = cookie.reply() else { continue };
            if reply.value32().and_then(|mut values| values.next()) == Some(pid) {
                let pixels = match &mut data {
                    Some(data) => data,
                    None => data.insert(icon_argb()?),
                };
                conn.change_property32(
                    x11rb::protocol::xproto::PropMode::REPLACE,
                    window,
                    icon_atom,
                    AtomEnum::CARDINAL,
                    pixels,
                )
                .map_err(|e| e.to_string())?;
                return conn.flush().map_err(|e| e.to_string());
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Err("no X11 window with our PID was found".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_is_embedded_and_has_argb_dimensions() {
        assert_eq!(&ICON[..8], b"\x89PNG\r\n\x1a\n");
        let argb = icon_argb().unwrap();
        let (w, h) = (argb[0], argb[1]);
        assert!(w > 0 && h > 0 && w <= 256 && h <= 256);
        assert_eq!(argb.len(), 2 + (w * h) as usize);
    }
}

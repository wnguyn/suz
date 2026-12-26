//! Inline SVG icons served through GPUI's asset system.
//!
//! GPUI rasterises SVGs as alpha masks, so every shape is black; the element's
//! `text_color` decides the final colour.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

macro_rules! icons {
    ($($variant:ident => $name:literal, $body:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum IconName {
            $($variant,)*
        }

        impl IconName {
            pub fn path(self) -> SharedString {
                match self {
                    $(IconName::$variant => concat!("icons/", $name, ".svg").into(),)*
                }
            }

            fn from_name(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(IconName::$variant),)*
                    _ => None,
                }
            }

            fn svg(self) -> String {
                let body = match self {
                    $(IconName::$variant => $body,)*
                };
                format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#
                )
            }
        }
    };
}

icons! {
    Shuffle => "shuffle", r#"<path d="M3 7h3.2c1.5 0 2.7.7 3.6 1.9l4.4 6.2c.9 1.2 2.1 1.9 3.6 1.9H21M3 17h3.2c1.5 0 2.7-.7 3.6-1.9l.8-1.1m2.8-4 .8-1.1C15.1 7.7 16.3 7 17.8 7H21M18.2 4 21 7l-2.8 3M18.2 14 21 17l-2.8 3"/>"#;
    Previous => "previous", r#"<path d="M5.5 5v14" stroke-width="2"/><path d="M19 5.7v12.6c0 .8-.9 1.2-1.5.8L8 12.8a1 1 0 0 1 0-1.6l9.5-6.3c.6-.4 1.5 0 1.5.8z" fill="black" stroke="none"/>"#;
    Next => "next", r#"<path d="M18.5 5v14" stroke-width="2"/><path d="M5 5.7v12.6c0 .8.9 1.2 1.5.8L16 12.8a1 1 0 0 0 0-1.6L6.5 4.9C5.9 4.5 5 4.9 5 5.7z" fill="black" stroke="none"/>"#;
    Pause => "pause", r#"<rect x="6" y="4.5" width="4" height="15" rx="1.2" fill="black" stroke="none"/><rect x="14" y="4.5" width="4" height="15" rx="1.2" fill="black" stroke="none"/>"#;
    Play => "play", r#"<path d="M7 4.7v14.6c0 .8.9 1.3 1.6.8l10.8-7.3a1 1 0 0 0 0-1.6L8.6 3.9C7.9 3.4 7 3.9 7 4.7z" fill="black" stroke="none"/>"#;
    PlaySmall => "play-small", r#"<path d="M6 3.6v16.8c0 .6.7 1 1.2.7l12.4-8.4a.8.8 0 0 0 0-1.4L7.2 2.9C6.7 2.6 6 3 6 3.6z" fill="black" stroke="none"/>"#;
    Repeat => "repeat", r#"<path d="M4 11.5v-2A3.5 3.5 0 0 1 7.5 6H20M17.2 3.2 20 6l-2.8 2.8M20 12.5v2a3.5 3.5 0 0 1-3.5 3.5H4M6.8 20.8 4 18l2.8-2.8"/>"#;
    RepeatOne => "repeat-one", r#"<path d="M4 11.5v-2A3.5 3.5 0 0 1 7.5 6H20M17.2 3.2 20 6l-2.8 2.8M20 12.5v2a3.5 3.5 0 0 1-3.5 3.5H4M6.8 20.8 4 18l2.8-2.8"/><path d="M11 10.6 12.7 9.5v5.2" stroke-width="1.6"/>"#;
    MusicNote => "music-note", r#"<ellipse cx="8.5" cy="17.5" rx="3.8" ry="2.9" fill="black" stroke="none"/><path d="M11.8 17.5V3.6l7.5 2.3v3.4l-5-1.5" fill="black" stroke-width="1.5"/>"#;
    Close => "close", r#"<path d="M6 6l12 12M18 6 6 18" stroke-width="2"/>"#;
    Plus => "plus", r#"<path d="M12 5v14M5 12h14" stroke-width="2"/>"#;
    Check => "check", r#"<path d="m5 12.5 4.5 4.5L19 7.5" stroke-width="2"/>"#;
    ChevronRight => "chevron-right", r#"<path d="M9 5l7 7-7 7" stroke-width="2"/>"#;
    Queue => "queue", r#"<path d="M4 6h11M4 11h11M4 16h7"/><path d="M18 16V5l3 1"/><ellipse cx="15.8" cy="16.4" rx="2.5" ry="2" fill="black" stroke="none"/>"#;
    Search => "search", r#"<circle cx="10.5" cy="10.5" r="6.2"/><path d="m15.4 15.4 5 5" stroke-width="2"/>"#;
    Volume => "volume", r#"<path d="M3 9.5v5h3.5l4.5 4V5.5l-4.5 4z" fill="black" stroke="none"/><path d="M15 9a4 4 0 0 1 0 6M17.7 6.5a7.8 7.8 0 0 1 0 11"/>"#;
    Waveform => "waveform", r#"<path d="M3 11v2M6.5 8v8M10 4v16M13.5 7v10M17 10v4M20.5 11v2" stroke-width="2"/>"#;
    ArrowUp => "arrow-up", r#"<path d="M12 19V5M6 11l6-6 6 6" stroke-width="2"/>"#;
    ArrowDown => "arrow-down", r#"<path d="M12 5v14M6 13l6 6 6-6" stroke-width="2"/>"#;
    Trash => "trash", r#"<path d="M4 6.5h16M9.5 6.5v-2h5v2M6 6.5l1 13a1.5 1.5 0 0 0 1.5 1.4h7a1.5 1.5 0 0 0 1.5-1.4l1-13M10 10.5v6.5M14 10.5v6.5"/>"#;
    Help => "help", r#"<circle cx="12" cy="12" r="9"/><path d="M9.3 9.2a2.8 2.8 0 1 1 4.2 2.4c-.9.5-1.5 1-1.5 2.1"/><circle cx="12" cy="17" r="1.1" fill="black" stroke="none"/>"#;
    Server => "server", r#"<rect x="3" y="4" width="18" height="7" rx="1.6"/><rect x="3" y="13" width="18" height="7" rx="1.6"/><circle cx="7" cy="7.5" r="1" fill="black"/><circle cx="7" cy="16.5" r="1" fill="black"/>"#;
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let icon = path
            .strip_prefix("icons/")
            .and_then(|p| p.strip_suffix(".svg"))
            .and_then(IconName::from_name);
        Ok(icon.map(|icon| Cow::Owned(icon.svg().into_bytes())))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_resolves() {
        for icon in [
            IconName::Shuffle,
            IconName::Previous,
            IconName::Next,
            IconName::Pause,
            IconName::Play,
            IconName::Repeat,
            IconName::RepeatOne,
            IconName::MusicNote,
            IconName::Close,
            IconName::Queue,
        ] {
            let bytes = Assets.load(&icon.path()).unwrap().unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(text.starts_with("<svg"));
            assert!(text.ends_with("</svg>"));
        }
        assert!(Assets.load("icons/missing.svg").unwrap().is_none());
    }
}

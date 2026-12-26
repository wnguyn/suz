use gpui::{App, Global, Hsla, Pixels, SharedString, hsla, px, rgb};

#[derive(Clone)]
pub struct Theme {
    pub font_family: SharedString,
    pub japanese_font: Option<SharedString>,
    pub font_mono: SharedString,

    pub bg: Hsla,
    pub glass: Hsla,
    pub titlebar: Hsla,
    pub border: Hsla,
    pub divider: Hsla,
    pub hover: Hsla,
    pub selected: Hsla,
    pub command_bg: Hsla,
    pub overlay: Hsla,
    pub toast_bg: Hsla,

    pub text_bright: Hsla,
    pub text_track: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub text_header: Hsla,
    pub accent: Hsla,
    pub accent_dim: Hsla,
    pub danger: Hsla,
    pub warning: Hsla,
    pub success: Hsla,

    pub header_height: Pixels,
    pub track_height: Pixels,
    pub queue_row_height: Pixels,
    pub titlebar_height: Pixels,
}

impl Theme {
    pub fn family_for(&self, text: &str) -> SharedString {
        if let Some(face) = &self.japanese_font {
            if has_cjk(text) {
                return face.clone();
            }
        }
        self.font_family.clone()
    }

    pub fn dark(
        font_family: SharedString,
        font_mono: SharedString,
        japanese_font: Option<SharedString>,
    ) -> Self {
        Self {
            japanese_font,
            font_mono,
            font_family,
            bg: rgb(0x000000).into(),
            glass: hsla(0., 0., 0., 0.78),
            titlebar: rgb(0x000000).into(),
            border: hsla(0., 0., 0.65, 0.22),
            divider: rgb(0x202020).into(),
            hover: hsla(0., 0., 0., 0.38),
            selected: rgb(0x101E2B).into(),
            command_bg: rgb(0x000000).into(),
            overlay: hsla(0., 0., 0., 0.72),
            toast_bg: hsla(0., 0., 0., 0.82),
            text_bright: rgb(0xFFFFFF).into(),
            text_track: rgb(0xBFBFBF).into(),
            text_secondary: rgb(0x808080).into(),
            text_muted: rgb(0x808080).into(),
            text_header: rgb(0x808080).into(),
            accent: rgb(0x0078D7).into(),
            accent_dim: hsla(206.5 / 360.0, 1.0, 0.42, 0.25),
            danger: rgb(0xff6b66).into(),
            warning: rgb(0xf0b35c).into(),
            success: rgb(0x7bd88f).into(),
            header_height: px(37.),
            track_height: px(24.),
            queue_row_height: px(28.),
            titlebar_height: px(30.),
        }
    }
}

pub fn has_cjk(text: &str) -> bool {
    !text.is_ascii()
        && text.chars().any(|c| {
            matches!(c as u32,
        0x3000..=0x30ff | 0x31f0..=0x31ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff |
        0xf900..=0xfaff | 0xff01..=0xff9f | 0x20000..=0x323af)
        })
}

impl Global for Theme {}

pub trait ActiveTheme {
    fn theme(&self) -> &Theme;
}

impl ActiveTheme for App {
    fn theme(&self) -> &Theme {
        self.global::<Theme>()
    }
}

//! Retain shaped text near the viewport, never cover textures. Width and
//! library/queue changes invalidate the respective cache.
use crate::model::{Album, Track, format_duration};
use crate::theme::Theme;
use gpui::{
    App, Bounds, FontWeight, Hsla, Pixels, ShapedLine, SharedString, TextRun, Window, font, point,
    px,
};
use std::{collections::HashMap, rc::Rc};

#[derive(Default)]
pub struct TrackRows {
    width: f32,
    rows: HashMap<usize, Rc<Row>>,
    albums: HashMap<usize, Rc<AlbumText>>,
}

fn shape(
    window: &Window,
    theme: &Theme,
    text: &str,
    size: f32,
    color: Hsla,
    max: f32,
) -> ShapedLine {
    let mut face = font(theme.family_for(text));
    face.weight = FontWeight::LIGHT;
    let text: SharedString = text.replace(['\r', '\n'], " ").into();
    let mut run = TextRun {
        len: text.len(),
        font: face,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let system = window.text_system();
    let line = system.shape_line(text, px(size), std::slice::from_ref(&run), None);
    if line.width <= px(max) {
        return line;
    }
    let cut = line.index_for_x(px((max - size).max(0.))).unwrap_or(0);
    let text: SharedString = format!("{}…", &line.text[..cut]).into();
    run.len = text.len();
    system.shape_line(text, px(size), &[run], None)
}

impl TrackRows {
    pub fn viewport(&mut self, width: f32, first: usize, end: usize) {
        if self.width != width {
            self.width = width;
            self.rows.clear();
            self.albums.clear();
        } else {
            let keep = first.saturating_sub(12)..end + 12;
            self.rows.retain(|ix, _| keep.contains(ix));
            self.albums.retain(|ix, _| keep.contains(ix));
        }
    }

    pub fn contains(&self, ix: usize) -> bool {
        self.rows.contains_key(&ix) || self.albums.contains_key(&ix)
    }

    pub fn album(
        &mut self,
        ix: usize,
        album: &Album,
        theme: &Theme,
        window: &Window,
    ) -> Rc<AlbumText> {
        self.albums
            .entry(ix)
            .or_insert_with(|| {
                let width = self.width - 71. - 16.;
                Rc::new(AlbumText {
                    title: shape(
                        window,
                        theme,
                        &album.display_name(),
                        16.,
                        theme.text_bright,
                        width,
                    ),
                    artist: shape(
                        window,
                        theme,
                        &album.artist,
                        13.,
                        theme.text_secondary,
                        width,
                    ),
                })
            })
            .clone()
    }

    pub fn get(
        &mut self,
        ix: usize,
        track: &Track,
        index: usize,
        album_artist: Option<&str>,
        current: bool,
        theme: &Theme,
        window: &Window,
    ) -> Rc<Row> {
        if let Some(row) = self.rows.get(&ix) {
            if row.current == current {
                return row.clone();
            }
        }
        // Queue rows have their own padding and always show the artist.
        let queue = album_artist.is_none();
        let number_end: f32 = if queue { 38. } else { 58. };
        let title_start = if queue { 52. } else { 71. };
        let padding = if queue { 0. } else { 20. };
        let muted = theme.text_muted;
        let number = track
            .track_number
            .map_or_else(|| (index + 1).to_string(), |n| n.to_string());
        let number_color = if current && queue {
            theme.accent
        } else {
            muted
        };
        let number = shape(
            window,
            theme,
            &number,
            12.5,
            number_color,
            number_end.min(48.),
        );
        let time = shape(
            window,
            theme,
            &format_duration(track.duration),
            12.5,
            muted,
            96.,
        );
        let right =
            self.width - padding - f32::from(time.width).max(42.) - if queue { 12. } else { 14. };
        let artist_width = (right - title_start - 69.).min(if queue { 140. } else { 160. });
        let show_artist = artist_width > 20.
            && !track.artist.trim().is_empty()
            && album_artist
                .is_none_or(|name| !track.artist.trim().eq_ignore_ascii_case(name.trim()));
        let artist =
            show_artist.then(|| shape(window, theme, &track.artist, 12.5, muted, artist_width));
        let title_width =
            right - title_start - artist.as_ref().map_or(0., |a| f32::from(a.width) + 12.);
        let title = shape(
            window,
            theme,
            &track.title,
            14.,
            if current {
                theme.accent
            } else {
                theme.text_track
            },
            title_width,
        );
        let row = Rc::new(Row {
            current,
            number,
            number_end,
            title,
            title_start,
            artist,
            right,
            time,
            padding,
        });
        self.rows.insert(ix, row.clone());
        row
    }
}

pub struct AlbumText {
    title: ShapedLine,
    artist: ShapedLine,
}

impl AlbumText {
    pub fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let origin = bounds.origin + point(px(71.), px(7.));
        let _ = self.title.paint(origin, px(21.), window, cx);
        let _ = self
            .artist
            .paint(origin + point(px(0.), px(23.)), px(17.), window, cx);
    }
}

pub struct Row {
    current: bool,
    number: ShapedLine,
    number_end: f32,
    title: ShapedLine,
    title_start: f32,
    artist: Option<ShapedLine>,
    right: f32,
    time: ShapedLine,
    padding: f32,
}

impl Row {
    pub fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let mut draw = |line: &ShapedLine, x: Pixels| {
            let _ = line.paint(
                bounds.origin + point(x, px(0.)),
                bounds.size.height,
                window,
                cx,
            );
        };
        draw(&self.number, px(self.number_end) - self.number.width);
        draw(&self.title, px(self.title_start));
        if let Some(artist) = &self.artist {
            draw(artist, px(self.right) - artist.width);
        }
        draw(
            &self.time,
            bounds.size.width - px(self.padding) - self.time.width,
        );
    }
}

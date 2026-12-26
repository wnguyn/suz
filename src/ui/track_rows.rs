//! Cache only nearby shaped track rows. Scrolling changes their origins, not
//! the glyphs, so a cache hit needs neither a text layout nor a flex tree.
use crate::model::{Track, format_duration};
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
}

impl TrackRows {
    pub fn viewport(&mut self, width: f32, first: usize, end: usize) {
        if self.width != width {
            self.width = width;
            self.rows.clear();
        } else {
            let keep = first.saturating_sub(12)..end + 12;
            self.rows.retain(|ix, _| keep.contains(ix));
        }
    }

    pub fn contains(&self, ix: usize) -> bool {
        self.rows.contains_key(&ix)
    }

    pub fn get(
        &mut self,
        ix: usize,
        track: &Track,
        index: usize,
        artist: &str,
        current: bool,
        theme: &Theme,
        window: &Window,
    ) -> Rc<Row> {
        if let Some(row) = self.rows.get(&ix) {
            if row.current == current {
                return row.clone();
            }
        }
        let shape = |text: &str, size: f32, color: Hsla, max: f32| {
            let mut face = font(theme.family_for(text));
            face.weight = FontWeight::LIGHT;
            let text: SharedString = text.replace(['\r', '\n'], " ").into();
            let mut run = TextRun {
                len: text.len(),
                font: face.clone(),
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
        };
        let muted = theme.text_muted;
        let number = track
            .track_number
            .map_or_else(|| (index + 1).to_string(), |n| n.to_string());
        let number = shape(&number, 12.5, muted, 48.);
        let time = shape(&format_duration(track.duration), 12.5, muted, 96.);
        let right = self.width - 20. - f32::from(time.width).max(42.) - 14.;
        let show_artist = !track.artist.trim().is_empty()
            && !track.artist.trim().eq_ignore_ascii_case(artist.trim())
            && right > 160.;
        let artist =
            show_artist.then(|| shape(&track.artist, 12.5, muted, (right - 140.).min(160.)));
        let title_width = right - 71. - artist.as_ref().map_or(0., |a| f32::from(a.width) + 12.);
        let title = shape(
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
            title,
            artist,
            right,
            time,
        });
        self.rows.insert(ix, row.clone());
        row
    }
}

pub struct Row {
    current: bool,
    number: ShapedLine,
    title: ShapedLine,
    artist: Option<ShapedLine>,
    right: f32,
    time: ShapedLine,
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
        draw(&self.number, px(58.) - self.number.width);
        draw(&self.title, px(71.));
        if let Some(artist) = &self.artist {
            draw(artist, px(self.right) - artist.width);
        }
        draw(&self.time, bounds.size.width - px(20.) - self.time.width);
    }
}

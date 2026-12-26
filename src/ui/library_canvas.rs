//! One layout node and hit region for the visible library. Painting and
//! input use the same fractional offsets, including both clipped edges.
use crate::app::{CenterRow, SuzApp};
use crate::assets::IconName;
use crate::library_scroll::{ALBUM, TRACK};
use crate::theme::Theme;
use crate::track_rows::{AlbumText, Row};
use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, Context, EntityId, MouseButton, ObjectFit, Pixels, Point, RenderImage,
    Window, canvas, div, fill, hsla, point, px, rgb, size,
};
use std::{cell::Cell, rc::Rc, sync::Arc};

enum Content {
    Album {
        text: Rc<AlbumText>,
        cover: Option<Arc<RenderImage>>,
        selected: bool,
    },
    Track(Rc<Row>),
}

struct VisibleRow {
    row: CenterRow,
    top: f32,
    height: f32,
    content: Content,
}

fn hit(rows: &[VisibleRow], y: f32) -> Option<CenterRow> {
    let ix = rows.partition_point(|r| r.top + r.height <= y);
    rows.get(ix).filter(|r| y >= r.top).map(|r| r.row)
}

impl SuzApp {
    pub(super) fn library_canvas(
        &mut self,
        width: f32,
        height: f32,
        requester: EntityId,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (first, end, mut top) = self.scroll.viewport(height);
        self.track_rows.viewport(width, first, end);
        // Warm at most one line group ahead. Don't scan ahead on every
        // idle playback repaint or while the user is resizing a column.
        let direction = self.scroll.direction();
        if !direction.is_eq() && self.drag_split.is_none() {
            for distance in 0..12 {
                let ix = if direction.is_lt() {
                    let Some(ix) = first.checked_sub(distance + 1) else {
                        break;
                    };
                    ix
                } else {
                    end + distance
                };
                if self.track_rows.contains(ix) {
                    continue;
                }
                match self.center_row(ix) {
                    Some(CenterRow::Album { album_idx }) => {
                        self.track_rows
                            .album(ix, &self.library[album_idx], theme, window);
                    }
                    Some(CenterRow::Track {
                        album_idx,
                        track_index,
                    }) => {
                        self.library_track(ix, album_idx, track_index, theme, window);
                    }
                    None => break,
                }
                break;
            }
        }
        let mut rows = Vec::with_capacity(end - first);
        for ix in first..end {
            let Some(row) = self.center_row(ix) else {
                break;
            };
            let (height, content) = match row {
                CenterRow::Album { album_idx } => {
                    let album = &self.library[album_idx];
                    let text = self.track_rows.album(ix, album, theme, window);
                    let cover = self
                        .artwork
                        .update(cx, |store, cx| store.tile(album, false, requester, cx));
                    (
                        ALBUM,
                        Content::Album {
                            text,
                            cover,
                            selected: self.selected_album == Some(album.id),
                        },
                    )
                }
                CenterRow::Track {
                    album_idx,
                    track_index,
                } => (
                    TRACK,
                    Content::Track(self.library_track(ix, album_idx, track_index, theme, window)),
                ),
            };
            rows.push(VisibleRow {
                row,
                top,
                height,
                content,
            });
            top += height;
        }
        // Keep the blank area below a short list non-interactive.
        let height = top.min(height).max(0.);
        let rows = Rc::new(rows);
        let origin = Rc::new(Cell::new(point(px(0.), px(0.))));
        let pick = {
            let origin = origin.clone();
            let rows = rows.clone();
            move |p: Point<Pixels>| {
                let local = p - origin.get();
                if local.x < px(0.)
                    || local.x >= px(width)
                    || local.y < px(0.)
                    || local.y >= px(height)
                {
                    return None;
                }
                hit(&rows, local.y.into())
            }
        };
        let hover = theme.hover;
        let note = theme.text_muted.opacity(0.5);
        let hovered = Rc::new(Cell::new(None));
        let paint_hover = hovered.clone();
        let paint_pick = pick.clone();
        let body = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                origin.set(bounds.origin);
                let active = paint_pick(window.mouse_position());
                paint_hover.set(active);
                for item in rows.iter() {
                    let area = Bounds {
                        origin: bounds.origin + point(px(0.), px(item.top)),
                        size: size(bounds.size.width, px(item.height)),
                    };
                    if active == Some(item.row) {
                        window.paint_quad(fill(area, hover));
                    } else if matches!(item.content, Content::Album { selected: true, .. }) {
                        window.paint_quad(fill(area, hsla(0., 0., 1., 0.035)));
                    }
                    match &item.content {
                        Content::Track(text) => text.paint(area, window, cx),
                        Content::Album { text, cover, .. } => {
                            let tile = Bounds {
                                origin: area.origin + point(px(16.), px(6.)),
                                size: size(px(44.), px(44.)),
                            };
                            if let Some(image) = cover {
                                let fitted = ObjectFit::Cover.get_bounds(tile, image.size(0));
                                window.with_content_mask(
                                    Some(gpui::ContentMask { bounds: tile }),
                                    |window| {
                                        let _ = window.paint_image(
                                            fitted,
                                            Default::default(),
                                            image.clone(),
                                            0,
                                            false,
                                        );
                                    },
                                );
                            } else {
                                window.paint_quad(fill(tile, rgb(0x1a1a1a)));
                                let icon = Bounds {
                                    origin: tile.center() - point(px(7.5), px(7.5)),
                                    size: size(px(15.), px(15.)),
                                };
                                let _ = window.paint_svg(
                                    icon,
                                    IconName::MusicNote.path(),
                                    Default::default(),
                                    note,
                                    cx,
                                );
                            }
                            text.paint(area, window, cx);
                        }
                    }
                }
            },
        )
        .size_full();
        let hover_pick = pick.clone();
        let down_pick = pick.clone();
        let middle_pick = pick.clone();
        div()
            .id("library-rows")
            .w_full()
            .h(px(height))
            .cursor_pointer()
            .on_mouse_move(cx.listener(move |_, event: &gpui::MouseMoveEvent, _, cx| {
                let next = hover_pick(event.position);
                if hovered.replace(next) != next {
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, _| {
                    this.pressed_row = down_pick(event.position);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(row) = middle_pick(event.position) {
                        this.activate_row(row, true, 1, cx);
                    }
                }),
            )
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                let row = pick(event.position());
                if this.pressed_row.take() != row {
                    return;
                }
                if let Some(row) = row {
                    this.activate_row(row, false, event.click_count(), cx);
                }
            }))
            .child(body)
            .into_any_element()
    }

    fn activate_row(
        &mut self,
        row: CenterRow,
        enqueue: bool,
        clicks: usize,
        cx: &mut Context<Self>,
    ) {
        let (index, track) = match row {
            CenterRow::Album { album_idx } => (album_idx, None),
            CenterRow::Track {
                album_idx,
                track_index,
            } => (album_idx, Some(track_index)),
        };
        let Some(album) = self.library.get(index) else {
            return;
        };
        let id = album.id;
        match (enqueue, track) {
            (true, None) => self.queue_add_album(id, cx),
            (true, Some(i)) => self.enqueue_song(id, i, cx),
            (false, None) => self.on_album_clicked(id, clicks, cx),
            (false, Some(i)) => self.on_track_clicked(id, i, cx),
        }
    }

    fn library_track(
        &mut self,
        ix: usize,
        album_idx: usize,
        track_index: usize,
        theme: &Theme,
        window: &Window,
    ) -> Rc<Row> {
        let album = &self.library[album_idx];
        let current = self.is_current_track(album.id, track_index);
        self.track_rows.get(
            ix,
            &album.tracks[track_index],
            track_index,
            Some(&album.artist),
            current,
            theme,
            window,
        )
    }
}

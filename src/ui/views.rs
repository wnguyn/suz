use gpui::prelude::*;
use gpui::{
    canvas, div, hsla, img, list, px, quad, rgb, transparent_black, AnyElement, BorderStyle,
    Bounds, Context, Div, EntityId, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    ObjectFit, ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled,
    Svg, Window,
};

use crate::app::{layout_widths, CenterRow, DragSplit, QueueRow, SuzApp, SPLITTER_WIDTH};
use crate::assets::IconName;
use crate::commands::{self, COMMANDS};
use crate::library_scroll::{ALBUM, HEADER, TRACK};
use crate::model::{format_duration, format_left};
use crate::theme::{ActiveTheme, Theme};

#[derive(Clone)]
struct QueueDrag {
    index: usize,
    song: Option<usize>,
    album_id: i64,
    title: String,
}

impl Render for QueueDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .w(px(270.))
            .h(px(36.))
            .px(px(10.))
            .flex()
            .items_center()
            .bg(rgb(0x000000))
            .border_1()
            .border_color(rgb(0xFFFFFF))
            .text_color(rgb(0xFFFFFF))
            .font_family(theme.family_for(&self.title))
            .child(div().one_line().child(self.title.clone()))
    }
}

impl Render for SuzApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_root(window, cx)
    }
}

fn icon(name: IconName, size: f32, color: Hsla) -> Svg {
    gpui::svg()
        .path(name.path())
        .size(px(size))
        .flex_none()
        .text_color(color)
}

trait TextExt: Styled + Sized {
    fn one_line(self) -> Self {
        self.whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .line_clamp(1)
    }
}

impl<E: Styled> TextExt for E {}

impl SuzApp {
    fn window_title_text(&self) -> &'static str {
        "suz"
    }

    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let now = std::time::Instant::now();
        let animating = self.volume_hud.update(now);

        let theme = cx.theme().clone();
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let content_height = f32::from(viewport.height).max(120.0);
        let (left_width, center_width, right_width) =
            layout_widths(width, self.left_frac, self.center_frac);
        let right_origin_x = left_width + SPLITTER_WIDTH + center_width + SPLITTER_WIDTH;

        let title = self.window_title_text();
        if self.last_window_title != title {
            window.set_window_title(title);
            self.last_window_title = title.to_owned();
        }
        let requester = window.current_view();

        let columns = ((left_width / 134.).round() as usize).clamp(2, 10);
        let tile = (left_width / columns as f32).max(1.);
        let grid_height = self.visible.len().div_ceil(columns) as f32 * tile;
        // Include the partially clipped row at the far edge.
        let covers = ((content_height / tile).ceil() as usize + 1) * columns;
        self.artwork.update(cx, |store, cx| {
            store.begin_frame(covers.min(self.visible.len()), cx)
        });
        if self.scroll.frame(now, content_height, grid_height) || animating {
            window.request_animation_frame();
        }
        let mosaic = self.render_mosaic(
            left_width,
            content_height,
            columns,
            tile,
            requester,
            &theme,
            cx,
        );
        let center =
            self.render_center(center_width, content_height, requester, &theme, window, cx);
        self.waveform.update(&self.moodbar_cells, window);
        let right = self.render_right(
            right_width,
            content_height,
            right_origin_x,
            requester,
            &theme,
            cx,
        );

        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.bg)
            .font_family(theme.font_family.clone())
            .font_weight(FontWeight::LIGHT)
            .text_color(theme.text_bright)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down_root))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up));
        if let Some(wallpaper) = self.wallpaper.clone() {
            root = root.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w_full()
                    .h_full()
                    .opacity(0.45)
                    .overflow_hidden()
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                let image_size = wallpaper.size(0);
                                let (w, h) =
                                    (image_size.width.0 as u32, image_size.height.0 as u32);
                                if w.max(h) <= crate::artwork::TILE_EDGE && w > 0 && h > 0 {
                                    let size = gpui::size(px(w as f32), px(h as f32));
                                    let mut y = px(0.);
                                    while y < bounds.size.height {
                                        let mut x = px(0.);
                                        while x < bounds.size.width {
                                            let tile = Bounds {
                                                origin: bounds.origin + gpui::point(x, y),
                                                size,
                                            };
                                            let _ = window.paint_image(
                                                tile,
                                                Default::default(),
                                                wallpaper.clone(),
                                                0,
                                                false,
                                            );
                                            x += size.width;
                                        }
                                        y += size.height;
                                    }
                                    return;
                                }
                                let area = ObjectFit::Cover.get_bounds(bounds, image_size);
                                let _ = window.paint_image(
                                    area,
                                    Default::default(),
                                    wallpaper,
                                    0,
                                    false,
                                );
                            },
                        )
                        .size_full(),
                    ),
            );
        }
        root = root.child(
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .overflow_hidden()
                .child(mosaic)
                .child(splitter_line(&theme))
                .child(center)
                .child(splitter_line(&theme))
                .child(right)
                .child(splitter_handle(DragSplit::Left, left_width, cx))
                .child(splitter_handle(
                    DragSplit::Right,
                    right_origin_x - SPLITTER_WIDTH,
                    cx,
                )),
        );

        if self.command.open {
            let overlay = self.render_command_overlay(width, content_height, &theme, cx);
            root = root.child(overlay);
        }
        if self.help_open {
            let overlay = self.render_help(width, content_height, &theme, cx);
            root = root.child(overlay);
        }
        if self.toast.is_some() && !self.command.open {
            let toast = self.render_toast(&theme, cx);
            root = root.child(
                div()
                    .absolute()
                    .left_0()
                    .w_full()
                    .bottom(px(18.))
                    .flex()
                    .justify_center()
                    .child(toast),
            );
        }
        root
    }
    // mosaic

    fn scroll_library(
        &mut self,
        event: &gpui::ScrollWheelEvent,
        grid: bool,
        cx: &mut Context<Self>,
    ) {
        let delta = match event.delta {
            gpui::ScrollDelta::Lines(lines) => -lines.y * if grid { 40. } else { 32. },
            gpui::ScrollDelta::Pixels(pixels) => -f32::from(pixels.y) * 0.8,
        };
        if delta != 0. {
            cx.stop_propagation();
            if self.scroll.input(delta, grid, std::time::Instant::now()) {
                cx.notify();
            }
        }
    }

    fn render_mosaic(
        &mut self,
        width: f32,
        height: f32,
        columns: usize,
        tile: f32,
        requester: EntityId,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let display = &self.visible;
        if self.library.is_empty() || self.order.is_empty() {
            let rows = (height / tile).ceil() as usize + 1;
            let shades = [0x121212u32, 0x0c0c0c, 0x181818, 0x0f0f0f];
            let mut grid = Vec::new();
            for row in 0..rows {
                let mut cells = Vec::new();
                for col in 0..columns {
                    let shade = shades[(row * 3 + col) % shades.len()];
                    cells.push(
                        div()
                            .w(px(tile))
                            .h(px(tile))
                            .flex_none()
                            .bg(rgb(shade))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(
                                IconName::MusicNote,
                                (tile * 0.22).max(12.0),
                                theme.text_muted.opacity(0.22),
                            ))
                            .into_any_element(),
                    );
                }
                grid.push(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .children(cells)
                        .into_any_element(),
                );
            }
            return div()
                .w(px(width))
                .h(px(height))
                .flex_none()
                .overflow_hidden()
                .bg(theme.glass)
                .flex()
                .flex_col()
                .children(grid)
                .into_any_element();
        }
        if display.is_empty() {
            return div()
                .w(px(width))
                .h(px(height))
                .flex_none()
                .bg(theme.glass)
                .into_any_element();
        }

        // The mosaic lists the library in album order (or the matching albums
        // when a search is active). Only visible rows are built.
        let row_count = display.len().div_ceil(columns);
        let offset_y = self.scroll.grid_y();
        let first_row = ((offset_y / tile).floor() as usize).min(row_count.saturating_sub(1));
        let last_row = (((offset_y + height) / tile).ceil() as usize).clamp(first_row, row_count);
        let top_spacer = first_row as f32 * tile;
        let focus = self.scroll.y + (height - HEADER) * 0.5;

        // Resolve the viewport in one GPUI entity update, not one per cover.
        let start_ix = first_row * columns;
        let end_ix = (last_row * columns).min(display.len());
        let images = self.artwork.update(cx, |store, cx| {
            let visible = display[start_ix..end_ix]
                .iter()
                .enumerate()
                .map(|(n, &idx)| {
                    let album = &self.library[idx];
                    let ix = start_ix + n;
                    let top = self.scroll.albums[ix];
                    let bottom = self.scroll.albums.get(ix + 1).copied().unwrap_or(f32::MAX);
                    let distance = (top - focus).max(focus - bottom).max(0.);
                    let shade = 0.62 * (distance / (height * 0.55)).min(1.);
                    (
                        store.get(
                            album.server_id,
                            album.cover_id.as_deref(),
                            &album.remote_id,
                            album.tracks.first().map(|track| track.remote_id.as_str()),
                            requester,
                            cx,
                        ),
                        shade,
                    )
                })
                .collect::<Vec<_>>();
            // Prime the next screen before it enters view, with a bias toward
            // downward scrolling at rest. Reuse spare slots at either boundary.
            let budget = crate::artwork::MEMORY_CAPACITY
                .saturating_sub(visible.len() + 16)
                .min(5 * columns);
            let desired_after = match self.scroll.direction() {
                std::cmp::Ordering::Greater => budget,
                std::cmp::Ordering::Less => 0,
                std::cmp::Ordering::Equal => budget * 3 / 5,
            };
            let before = start_ix.min(budget - desired_after.min(display.len() - end_ix));
            let after = (budget - before).min(display.len() - end_ix);
            let previous = display[start_ix - before..start_ix].iter().rev();
            let next = &display[end_ix..end_ix + after];
            for &idx in next.iter().chain(previous) {
                let album = &self.library[idx];
                store.prefetch(
                    album.server_id,
                    album.cover_id.as_deref(),
                    &album.remote_id,
                    album.tracks.first().map(|track| track.remote_id.as_str()),
                    cx,
                );
            }
            visible
        });
        // One layout node and one hit region for the whole mosaic. Keep all
        // geometry relative to the painted viewport, including the clipped row.
        let origin = std::rc::Rc::new(std::cell::Cell::new(gpui::point(px(0.), px(0.))));
        let paint_origin = origin.clone();
        let hit = move |p: gpui::Point<Pixels>| {
            let local = p - origin.get();
            let x = f32::from(local.x);
            let y = f32::from(local.y);
            if x < 0. || x >= width || y < 0. || y >= height {
                return None;
            }
            let ix = ((y + offset_y) / tile) as usize * columns + (x / tile) as usize;
            (ix < end_ix).then_some(ix)
        };
        let hover_hit = hit.clone();
        let paint_hit = hit.clone();
        let hovered = std::rc::Rc::new(std::cell::Cell::new(None));
        let paint_hover = hovered.clone();
        let muted = theme.text_muted.opacity(0.35);
        let grid = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                paint_origin.set(bounds.origin);
                let pointer = window.mouse_position();
                paint_hover.set(paint_hit(pointer));
                for (n, (image, shade)) in images.into_iter().enumerate() {
                    let x = (n % columns) as f32 * tile;
                    let y = top_spacer - offset_y + (n / columns) as f32 * tile;
                    let area = Bounds {
                        origin: bounds.origin + gpui::point(px(x), px(y)),
                        size: gpui::size(px(tile), px(tile)),
                    };
                    if let Some(image) = image {
                        let fitted = ObjectFit::Cover.get_bounds(area, image.size(0));
                        window.with_content_mask(
                            Some(gpui::ContentMask { bounds: area }),
                            |window| {
                                let _ =
                                    window.paint_image(fitted, Default::default(), image, 0, false);
                            },
                        );
                    } else {
                        window.paint_quad(gpui::fill(area, rgb(0x121212)));
                        let side = px((tile * 0.22).max(12.));
                        let note = Bounds {
                            origin: area.center() - gpui::point(side / 2., side / 2.),
                            size: gpui::size(side, side),
                        };
                        let _ = window.paint_svg(
                            note,
                            IconName::MusicNote.path(),
                            Default::default(),
                            muted,
                            cx,
                        );
                    }
                    if shade > 0. && !area.contains(&pointer) {
                        window.paint_quad(gpui::fill(area, hsla(0., 0., 0., shade)));
                    }
                }
            },
        )
        .size_full();

        div()
            .id("mosaic-scroll")
            .w(px(width))
            .h(px(height))
            .flex_none()
            .bg(theme.glass)
            .relative()
            .overflow_hidden()
            .on_scroll_wheel(cx.listener(|this, event, _, cx| this.scroll_library(event, true, cx)))
            .cursor_pointer()
            .on_mouse_move(cx.listener(move |_, event: &gpui::MouseMoveEvent, _, cx| {
                let ix = hover_hit(event.position);
                if hovered.replace(ix) != ix {
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                if let Some(&idx) = hit(event.position()).and_then(|ix| this.visible.get(ix)) {
                    this.on_album_clicked(this.library[idx].id, event.click_count(), cx);
                }
            }))
            .child(grid)
            .into_any_element()
    }

    // ----------------------------------------------------------------- center

    fn render_center(
        &mut self,
        width: f32,
        height: f32,
        requester: EntityId,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let header = self.render_center_header(requester, theme, cx);
        let body: AnyElement = if self.library.is_empty() {
            self.render_onboarding(theme).into_any_element()
        } else if self.visible.is_empty() {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .text_color(theme.text_secondary)
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight::LIGHT)
                        .child(format!("No albums match “{}”", self.search)),
                )
                .child(
                    div()
                        .mt(px(8.))
                        .text_size(px(12.5))
                        .text_color(theme.text_muted)
                        .child("Press Esc to clear the filter"),
                )
                .into_any_element()
        } else {
            let y = self.scroll.y;
            let offsets = &self.scroll.rows;
            let first = offsets.partition_point(|&p| p <= y).saturating_sub(1);
            let end = offsets
                .partition_point(|&p| p < y + height - HEADER)
                .min(self.center_rows.len());
            self.track_rows.viewport(width, first, end);
            // Spread shaping over preceding frames instead of doing an entire
            // album at the boundary. Reuse the normal bounded row cache.
            let up = self.scroll.direction() == std::cmp::Ordering::Less;
            for distance in 0..12 {
                let ix = if up {
                    let Some(ix) = first.checked_sub(distance + 1) else {
                        break;
                    };
                    ix
                } else {
                    end + distance
                };
                let Some(&CenterRow::Track {
                    album_idx,
                    track_index,
                }) = self.center_rows.get(ix)
                else {
                    continue;
                };
                if self.track_rows.contains(ix) {
                    continue;
                }
                let album = &self.library[album_idx];
                let track = &album.tracks[track_index];
                if !crate::theme::has_cjk(&track.title) && !crate::theme::has_cjk(&track.artist) {
                    continue;
                }
                let current = self.is_current_track(album.id, track_index);
                self.track_rows.get(
                    ix,
                    track,
                    track_index,
                    &album.artist,
                    current,
                    theme,
                    window,
                );
                break;
            }
            div()
                .absolute()
                .top(px(offsets[first] - y))
                .w_full()
                .flex()
                .flex_col()
                .children(
                    (first..end).map(|ix| self.render_center_row(ix, requester, theme, window, cx)),
                )
                .into_any_element()
        };

        div()
            .on_scroll_wheel(
                cx.listener(|this, event, _, cx| this.scroll_library(event, false, cx)),
            )
            .w(px(width))
            .h(px(height))
            .flex_none()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.glass)
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .child(body),
            )
    }

    fn render_center_header(
        &self,
        _requester: EntityId,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editing = self.search_editing;
        let query = self.search.clone();
        let filtered = !self.search.trim().is_empty();

        let content: AnyElement = if editing {
            let mut row = div()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden();
            if query.is_empty() {
                row = row.child(
                    div()
                        .flex_none()
                        .text_size(px(14.5))
                        .line_height(px(20.))
                        .text_color(theme.text_muted)
                        .child("Search albums…"),
                );
            } else {
                row = row.child(
                    div()
                        .flex_none()
                        .text_size(px(14.5))
                        .line_height(px(20.))
                        .text_color(theme.text_bright)
                        .whitespace_nowrap()
                        .when(self.command.selected, |s| s.bg(theme.accent))
                        .child(query),
                );
            }
            row.child(
                div()
                    .ml(px(2.))
                    .w(px(1.5))
                    .h(px(16.))
                    .flex_none()
                    .bg(theme.accent),
            )
            .into_any_element()
        } else if filtered {
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(14.5))
                .line_height(px(20.))
                .text_color(theme.accent)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .line_clamp(1)
                .child(format!(": {}", self.search.trim()))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .text_size(px(14.5))
                .line_height(px(20.))
                .text_color(theme.text_header)
                .child("search")
                .into_any_element()
        };

        div()
            .id("search-panel")
            .h(px(HEADER))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .px(px(12.))
            .border_b_2()
            .border_color(theme.border)
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.begin_search_edit(window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(content)
            .into_any_element()
    }

    fn render_onboarding(&self, theme: &Theme) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .pl(px(30.))
            .pr(px(30.))
            .child(
                div()
                    .text_size(px(19.))
                    .line_height(px(24.))
                    .font_weight(FontWeight::LIGHT)
                    .text_color(theme.text_bright)
                    .child("No albums yet"),
            )
            .child(
                div()
                    .mt(px(8.))
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .text_color(theme.text_secondary)
                    .child("Connect to a Navidrome / Subsonic server from the command bar."),
            )
            .child(
                div()
                    .mt(px(16.))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(6.))
                    .bg(rgb(0x121212))
                    .border_1()
                    .border_color(theme.divider)
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(theme.text_track)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .line_clamp(1)
                    .child(":connect http://localhost:4533"),
            )
            .child(
                div()
                    .mt(px(16.))
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(theme.text_muted)
                    .child("Press : anywhere to open commands, or / to search."),
            )
            .child(
                div()
                    .mt(px(4.))
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(theme.text_muted)
                    .child("Then select an album with j / k, press Enter to play, a to queue."),
            )
    }

    fn render_center_row(
        &mut self,
        ix: usize,
        requester: EntityId,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.center_rows.get(ix).copied() else {
            return div().into_any_element();
        };
        match row {
            CenterRow::Album { album_idx } => {
                let Some(album) = self.library.get(album_idx) else {
                    return div().into_any_element();
                };
                let album_id = album.id;
                let server_id = album.server_id;
                let cover_id = album.cover_id.clone();
                let album_remote = album.remote_id.clone();
                let track_remote = album.tracks.first().map(|track| track.remote_id.clone());
                let display_name = album.display_name();
                let artist_name = album.artist.clone();
                let selected = self.selected_album == Some(album_id);
                let image = self.artwork.update(cx, |store, cx| {
                    store.get(
                        server_id,
                        cover_id.as_deref(),
                        &album_remote,
                        track_remote.as_deref(),
                        requester,
                        cx,
                    )
                });
                let cover: AnyElement = match image {
                    Some(image) => img(image)
                        .size(px(44.))
                        .flex_none()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                    None => div()
                        .size(px(44.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgb(0x1a1a1a))
                        .child(icon(
                            IconName::MusicNote,
                            15.0,
                            theme.text_muted.opacity(0.5),
                        ))
                        .into_any_element(),
                };
                div()
                    .id(("center-album", album_id as u64))
                    .w_full()
                    .h(px(ALBUM))
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_start()
                    .pt(px(6.))
                    .pl(px(16.))
                    .pr(px(16.))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.queue_add_album(album_id, cx);
                        }),
                    )
                    .when(selected, |s| s.bg(hsla(0., 0., 1., 0.035)))
                    .hover(|s| s.bg(theme.hover))
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, _window, cx| {
                            this.on_album_clicked(album_id, event.click_count(), cx);
                        }),
                    )
                    .child(cover)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.))
                            .ml(px(11.))
                            .pt(px(1.))
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .line_height(px(21.))
                                    .w_full()
                                    .font_family(theme.family_for(&display_name))
                                    .font_weight(FontWeight::LIGHT)
                                    .text_color(theme.text_bright)
                                    .one_line()
                                    .child(display_name),
                            )
                            .child(
                                div()
                                    .mt(px(2.))
                                    .w_full()
                                    .font_family(theme.family_for(&artist_name))
                                    .text_size(px(13.))
                                    .line_height(px(17.))
                                    .text_color(theme.text_secondary)
                                    .one_line()
                                    .child(artist_name),
                            ),
                    )
                    .into_any_element()
            }
            CenterRow::Track {
                album_idx,
                track_index,
            } => {
                let Some(album) = self.library.get(album_idx) else {
                    return div().into_any_element();
                };
                let Some(track) = album.tracks.get(track_index) else {
                    return div().into_any_element();
                };
                let album_id = album.id;
                let current = self.is_current_track(album_id, track_index);
                let row = self.track_rows.get(
                    ix,
                    track,
                    track_index,
                    &album.artist,
                    current,
                    theme,
                    window,
                );
                div()
                    .id(("center-track", track.id as u64))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.enqueue_song(album_id, track_index, cx);
                        }),
                    )
                    .w_full()
                    .h(px(TRACK))
                    .flex_none()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.hover))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.on_track_clicked(album_id, track_index, cx);
                    }))
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, cx| {
                                row.paint(bounds, window, cx);
                            },
                        )
                        .size_full(),
                    )
                    .into_any_element()
            }
        }
    }

    // ------------------------------------------------------------------ right

    fn render_right(
        &mut self,
        width: f32,
        height: f32,
        origin_x: f32,
        requester: EntityId,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let cover = (width * 0.407).min(height * 0.30).clamp(150.0, 272.0);
        let now = self.render_now_playing(width, cover, origin_x, requester, theme, cx);
        let divider = div().h(px(2.)).w_full().flex_none().bg(theme.border);
        let queue_header = self.render_queue_header(theme);
        let queue_body: AnyElement = if self.queue_rows.is_empty() {
            div()
                .flex_1()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .pt(px(30.))
                .text_size(px(12.5))
                .text_color(theme.text_muted.opacity(0.8))
                .child("Queue is empty")
                .child(
                    div()
                        .mt(px(4.))
                        .text_size(px(11.5))
                        .child("Select an album and press a to add it"),
                )
                .into_any_element()
        } else {
            let entity = cx.entity();
            let list_state = self.queue_list_state.clone();
            list(list_state, move |ix, window, cx| {
                entity.update(cx, |app, cx| app.render_queue_row(ix, window, cx))
            })
            .size_full()
            .into_any_element()
        };
        div()
            .w(px(width))
            .h(px(height))
            .flex_none()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.glass)
            .child(now)
            .child(divider)
            .child(queue_header)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .overflow_hidden()
                    .child(queue_body),
            )
    }

    fn render_now_playing(
        &mut self,
        width: f32,
        cover: f32,
        origin_x: f32,
        requester: EntityId,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let cover_meta = self
            .current_track_ref()
            .map(|(album, track, _, _)| (album.remote_id.clone(), track.remote_id.clone()));
        let current = self.current_track_ref().map(|(album, track, _, _)| {
            (
                album.server_id,
                album.cover_id.clone(),
                album.display_name(),
                track.clone(),
            )
        });
        let player_cover = current.as_ref().zip(cover_meta.as_ref()).map(
            |((server_id, cover, _, _), (album_id, track_id))| {
                (
                    *server_id,
                    cover.as_deref(),
                    album_id.as_str(),
                    Some(track_id.as_str()),
                )
            },
        );
        let image = self.artwork.update(cx, |store, cx| {
            store.player_cover(player_cover, requester, cx)
        });

        let cover_el: AnyElement = match image {
            Some(image) => div()
                .w(px(cover))
                .h(px(cover))
                .flex_none()
                .overflow_hidden()
                .child(img(image).size(px(cover)).object_fit(ObjectFit::Cover))
                .into_any_element(),
            None => div()
                .w(px(cover))
                .h(px(cover))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(0x121212))
                .child(icon(
                    IconName::MusicNote,
                    (cover * 0.26).max(28.0),
                    theme.text_muted.opacity(0.35),
                ))
                .into_any_element(),
        };

        let text_width = (width - cover - 14.0 - 24.0).max(80.0);
        let text_x = origin_x + cover + 14.0;
        // Geometry of the seek track, used by the root mouse handlers while
        // dragging.
        self.seek_slider_x = text_x;
        self.seek_slider_w = text_width;
        let top_pad = (cover * 0.185).clamp(16.0, 54.0);
        let seek_mt = (cover * 0.055).clamp(6.0, 14.0);
        let controls_mt = (cover * 0.035).clamp(4.0, 10.0);

        let (title, artist, album_name) = match &current {
            Some((_, _, album_name, track)) => (
                track.title.clone(),
                track.artist.clone(),
                album_name.clone(),
            ),
            None => (
                "Nothing playing".to_string(),
                "Select an album to begin".to_string(),
                "Press : for commands".to_string(),
            ),
        };

        let duration_ms = if self.duration_ms > 0 {
            self.duration_ms
        } else {
            current
                .as_ref()
                .map(|(_, _, _, track)| track.duration as u64 * 1000)
                .unwrap_or(0)
        };
        let progress = if duration_ms > 0 {
            (self.position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let active = current.is_some() && duration_ms > 0;
        let moodbar_height = (cover * 0.18).clamp(34.0, 50.0);
        let waveform = self.waveform.image();
        let bar_track: Hsla = hsla(0., 0., 1., 0.16);
        let bar_fill: Hsla = theme.accent;
        let bar_knob: Hsla = theme.text_bright;
        let seek_bar = div()
            .id("seek-bar")
            .mt(px(seek_mt))
            .w_full()
            .h(px(moodbar_height))
            .flex_none()
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event, window, cx| {
                    this.on_seek_mouse_down(event, window, cx);
                }),
            )
            .child(
                canvas(
                    move |_, _, _| {},
                    move |bounds, _, window, _| {
                        if let Some(image) = waveform {
                            crate::waveform::paint(window, bounds, image, progress, active);
                        } else {
                            paint_track_bar(
                                window, bounds, progress, active, bar_track, bar_fill, bar_knob,
                            );
                        }
                    },
                )
                .size_full(),
            );

        let pos_text = format_duration((self.position_ms / 1000) as u32);
        let dur_text = format_duration((duration_ms / 1000) as u32);

        let playing = self.status == crate::audio::PlaybackState::Playing
            || self.status == crate::audio::PlaybackState::Loading;
        let shuffle_on = self.queue_shuffle;
        let repeat = self.repeat;

        let requested = if self.transcode { "Data Saver" } else { "" };
        let stream = if matches!(
            self.status,
            crate::audio::PlaybackState::Playing | crate::audio::PlaybackState::Paused
        ) {
            self.stream_label.as_deref().unwrap_or(requested)
        } else {
            requested
        };
        let stream_info = div()
            .text_size(px(11.))
            .line_height(px(15.))
            .text_color(theme.text_secondary)
            .whitespace_nowrap()
            .child(stream.to_owned());
        let mut controls = div()
            .h(px(24.))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .child(
                div()
                    .min_w(px(42.))
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(theme.text_secondary)
                    .child(pos_text),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .child(playback_button(
                        "np-shuffle",
                        IconName::Shuffle,
                        17.0,
                        if shuffle_on {
                            theme.accent
                        } else {
                            theme.text_bright
                        },
                        theme,
                        cx,
                        |this, cx| this.toggle_queue_shuffle(cx),
                    ))
                    .child(playback_button(
                        "np-prev",
                        IconName::Previous,
                        16.0,
                        theme.text_bright,
                        theme,
                        cx,
                        |this, cx| this.prev_track(cx),
                    ))
                    .child(playback_button(
                        "np-toggle",
                        if playing {
                            IconName::Pause
                        } else {
                            IconName::Play
                        },
                        18.0,
                        theme.text_bright,
                        theme,
                        cx,
                        |this, cx| this.toggle_playback(cx),
                    ))
                    .child(playback_button(
                        "np-next",
                        IconName::Next,
                        16.0,
                        theme.text_bright,
                        theme,
                        cx,
                        |this, cx| this.next_track(cx),
                    ))
                    .child(playback_button(
                        "np-repeat",
                        if repeat == crate::app::RepeatMode::One {
                            IconName::RepeatOne
                        } else {
                            IconName::Repeat
                        },
                        17.0,
                        if repeat == crate::app::RepeatMode::Off {
                            theme.text_bright
                        } else {
                            theme.accent
                        },
                        theme,
                        cx,
                        |this, cx| this.cycle_repeat(cx),
                    )),
            )
            .child(
                div()
                    .min_w(px(42.))
                    .flex()
                    .justify_end()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(theme.text_secondary)
                    .child(dur_text),
            );

        if text_width >= 384. {
            controls = controls.child(stream_info.ml(px(10.)));
        } else {
            controls = controls
                .relative()
                .child(stream_info.absolute().right_0().top(px(24.)));
        }

        let text_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .h(px(cover))
            .pl(px(14.))
            .pr(px(24.))
            .pt(px(top_pad))
            .overflow_hidden()
            .child(
                div()
                    .text_size(px(21.))
                    .line_height(px(27.))
                    .font_weight(FontWeight::LIGHT)
                    .w_full()
                    .text_color(if current.is_some() {
                        theme.text_bright
                    } else {
                        theme.text_secondary
                    })
                    .one_line()
                    .font_family(theme.family_for(&title))
                    .child(title),
            )
            .child(
                div()
                    .mt(px(3.))
                    .text_size(px(14.5))
                    .line_height(px(20.))
                    .w_full()
                    .text_color(if current.is_some() {
                        theme.text_secondary
                    } else {
                        theme.text_muted
                    })
                    .one_line()
                    .font_family(theme.family_for(&artist))
                    .child(artist),
            )
            .child(
                div()
                    .mt(px(2.))
                    .w_full()
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .text_color(theme.text_muted)
                    .one_line()
                    .font_family(theme.family_for(&album_name))
                    .child(album_name),
            )
            .child(seek_bar)
            .child(div().mt(px(controls_mt)).w_full().child(controls))
            .when(self.volume_hud.value() > 0.004, |column| {
                let volume = self.volume.clamp(0.0, 1.0);
                let percent = (volume * 100.0).round() as u32;
                let motion = self.volume_hud.value().clamp(0.0, 1.0);
                let opacity = motion;
                let slide = (motion - 1.0) * 4.0;
                column.child(
                    div()
                        .mt(px(10.0 + slide))
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .opacity(opacity)
                        .child(icon(IconName::Volume, 12.0, theme.text_secondary))
                        .child(
                            div()
                                .ml(px(6.))
                                .text_size(px(11.))
                                .line_height(px(14.))
                                .text_color(theme.text_secondary)
                                .child(format!("{percent}%")),
                        ),
                )
            });

        div()
            .w_full()
            .h(px(cover))
            .flex_none()
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(cover_el)
            .child(text_column)
    }

    fn render_queue_header(&self, theme: &Theme) -> Div {
        let (tracks, seconds) = self.remaining_summary();
        let count = format!(
            "{} track{} · {} left",
            tracks,
            if tracks == 1 { "" } else { "s" },
            format_left(seconds)
        );
        div()
            .h(px(36.))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .pl(px(20.))
            .pr(px(20.))
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .font_weight(FontWeight::LIGHT)
                    .text_color(theme.text_bright)
                    .flex_none()
                    .child("Queue"),
            )
            .child(
                div()
                    .ml(px(10.))
                    .text_size(px(13.5))
                    .line_height(px(20.))
                    .text_color(theme.text_secondary)
                    .flex_1()
                    .min_w(px(0.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .line_clamp(1)
                    .child(count),
            )
    }

    fn remaining_summary(&self) -> (usize, u32) {
        if let Some(current) = self.current {
            let mut tracks = 0usize;
            let mut seconds = 0u32;
            if let Some(album) = self.queue_album(current.queue_index) {
                if let Some(track) = album.tracks.get(current.track_index) {
                    let dur_ms = if self.duration_ms > 0 {
                        self.duration_ms
                    } else {
                        track.duration as u64 * 1000
                    };
                    let rem_ms = dur_ms.saturating_sub(self.position_ms);
                    seconds = seconds.saturating_add(((rem_ms + 999) / 1000) as u32);
                }
                for track in album.tracks.iter().skip(current.track_index + 1) {
                    tracks += 1;
                    seconds = seconds.saturating_add(track.duration);
                }
            }
            for queue_index in current.queue_index + 1..self.queue.len() {
                if let Some(album) = self.queue_album(queue_index) {
                    tracks += album.tracks.len();
                    seconds = seconds.saturating_add(album.total_duration());
                }
            }
            (tracks, seconds)
        } else {
            let mut tracks = 0usize;
            let mut seconds = 0u32;
            for queue_index in 0..self.queue.len() {
                if let Some(album) = self.queue_album(queue_index) {
                    tracks += album.tracks.len();
                    seconds = seconds.saturating_add(album.total_duration());
                }
            }
            (tracks, seconds)
        }
    }

    fn drop_queue_item(
        &mut self,
        drag: &QueueDrag,
        to: usize,
        song: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.queue.get(drag.index).map(|item| item.album_id) != Some(drag.album_id) {
            return;
        }
        if let Some(track_index) = drag.song {
            let dest = song.unwrap_or_else(|| {
                if drag.index < to {
                    self.queue_album(to)
                        .map_or(0, |album| album.tracks.len().saturating_sub(1))
                } else {
                    0
                }
            });
            self.edit_song(
                crate::app::Current {
                    queue_index: drag.index,
                    track_index,
                },
                Some(crate::app::Current {
                    queue_index: to,
                    track_index: dest,
                }),
                cx,
            );
        } else if let Err(message) = self.queue_move(drag.index, to, cx) {
            self.toast_error(message, cx);
        }
    }

    fn render_queue_row(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let requester = window.current_view();
        let Some(row) = self.queue_rows.get(ix).copied() else {
            return div().into_any_element();
        };
        match row {
            QueueRow::Album { queue_index } => {
                let Some(album) = self.queue_album(queue_index) else {
                    return div().into_any_element();
                };
                let album_id = album.id;
                let server_id = album.server_id;
                let cover_id = album.cover_id.clone();
                let album_remote = album.remote_id.clone();
                let track_remote = album.tracks.first().map(|track| track.remote_id.clone());
                let display_name = album.display_name();
                let artist_name = album.artist.clone();
                let image = self.artwork.update(cx, |store, cx| {
                    store.get(
                        server_id,
                        cover_id.as_deref(),
                        &album_remote,
                        track_remote.as_deref(),
                        requester,
                        cx,
                    )
                });
                let cover: AnyElement = match image {
                    Some(image) => img(image)
                        .size(px(39.))
                        .flex_none()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                    None => div()
                        .size(px(39.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgb(0x1a1a1a))
                        .child(icon(
                            IconName::MusicNote,
                            13.0,
                            theme.text_muted.opacity(0.5),
                        ))
                        .into_any_element(),
                };
                div()
                    .id(("queue-album", (queue_index as u64) << 32 | album_id as u64))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Err(message) = this.queue_remove(queue_index, cx) {
                                this.toast_error(message, cx);
                            }
                        }),
                    )
                    .on_drag(
                        QueueDrag {
                            index: queue_index,
                            song: None,
                            album_id,
                            title: display_name.clone(),
                        },
                        |drag, _, _, cx| cx.new(|_| drag.clone()),
                    )
                    .drag_over::<QueueDrag>(|s, _, _, _| {
                        s.bg(rgb(0x000000)).border_1().border_color(rgb(0xFFFFFF))
                    })
                    .on_drop(cx.listener(move |this, drag: &QueueDrag, _, cx| {
                        this.drop_queue_item(drag, queue_index, None, cx);
                    }))
                    .w_full()
                    .h(px(46.))
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_start()
                    .pl(px(20.))
                    .pr(px(20.))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_and_reveal(album_id, cx);
                    }))
                    .child(cover)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.))
                            .ml(px(13.))
                            .child(
                                div()
                                    .text_size(px(16.5))
                                    .font_family(theme.family_for(&display_name))
                                    .line_height(px(21.))
                                    .w_full()
                                    .font_weight(FontWeight::LIGHT)
                                    .text_color(theme.text_bright)
                                    .one_line()
                                    .child(display_name),
                            )
                            .child(
                                div()
                                    .mt(px(1.))
                                    .w_full()
                                    .font_family(theme.family_for(&artist_name))
                                    .text_size(px(13.))
                                    .line_height(px(17.))
                                    .text_color(theme.text_secondary)
                                    .one_line()
                                    .child(artist_name),
                            ),
                    )
                    .into_any_element()
            }
            QueueRow::Track {
                queue_index,
                track_index,
            } => {
                let Some(track) = self
                    .queue_album(queue_index)
                    .and_then(|album| album.tracks.get(track_index))
                    .cloned()
                else {
                    return div().into_any_element();
                };
                let current = self.current
                    == Some(crate::app::Current {
                        queue_index,
                        track_index,
                    });
                let number = track
                    .track_number
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| (track_index + 1).to_string());
                div()
                    .w_full()
                    .h(px(28.))
                    .flex_none()
                    .px(px(12.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "queue-track-{queue_index}-{track_index}"
                            )))
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.edit_song(
                                        crate::app::Current {
                                            queue_index,
                                            track_index,
                                        },
                                        None,
                                        cx,
                                    );
                                }),
                            )
                            .on_drag(
                                QueueDrag {
                                    index: queue_index,
                                    song: Some(track_index),
                                    album_id: track.album_id,
                                    title: track.title.clone(),
                                },
                                |drag, _, _, cx| cx.new(|_| drag.clone()),
                            )
                            .drag_over::<QueueDrag>(|s, _, _, _| {
                                s.rounded(px(0.))
                                    .bg(rgb(0x000000))
                                    .border_1()
                                    .border_color(rgb(0xFFFFFF))
                            })
                            .on_drop(cx.listener(move |this, drag: &QueueDrag, _, cx| {
                                this.drop_queue_item(drag, queue_index, Some(track_index), cx);
                            }))
                            .relative()
                            .w_full()
                            .h(px(27.))
                            .rounded(px(4.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .pl(px(8.))
                            .pr(px(10.))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.on_queue_track_clicked(queue_index, track_index, cx);
                            }))
                            .when(current, |s| {
                                s.child(
                                    div()
                                        .absolute()
                                        .left(px(0.))
                                        .top(px(0.))
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .child(icon(IconName::PlaySmall, 9.0, theme.accent)),
                                )
                            })
                            .child(
                                div()
                                    .w(px(38.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .line_height(px(24.))
                                            .text_color(if current {
                                                theme.accent
                                            } else {
                                                theme.text_muted
                                            })
                                            .child(number),
                                    ),
                            )
                            .child(
                                div()
                                    .ml(px(14.))
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(px(14.))
                                    .line_height(px(24.))
                                    .text_color(if current {
                                        theme.accent
                                    } else {
                                        theme.text_track
                                    })
                                    .one_line()
                                    .font_family(theme.family_for(&track.title))
                                    .child(track.title.clone()),
                            )
                            .child(
                                div()
                                    .ml(px(10.))
                                    .flex_none()
                                    .max_w(px(140.))
                                    .text_size(px(12.5))
                                    .line_height(px(24.))
                                    .text_color(theme.text_secondary)
                                    .text_ellipsis()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .line_clamp(1)
                                    .font_family(theme.family_for(&track.artist))
                                    .child(track.artist.clone()),
                            )
                            .child(
                                div()
                                    .ml(px(12.))
                                    .min_w(px(42.))
                                    .flex_none()
                                    .flex()
                                    .justify_end()
                                    .text_size(px(12.5))
                                    .line_height(px(24.))
                                    .text_color(theme.text_secondary)
                                    .child(format_duration(track.duration)),
                            ),
                    )
                    .into_any_element()
            }
        }
    }

    // --------------------------------------------------------------- overlays

    fn render_command_overlay(
        &mut self,
        viewport_width: f32,
        viewport_height: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        // Sioyek-style menu: hard black panel, white ink, no accent colours.
        let black = rgb(0x000000);
        let white = rgb(0xFFFFFF);
        let grey = rgb(0xA8A8A8);
        use crate::app::LoginPrompt;
        let (prefix, placeholder) = match &self.command.prompt {
            None if self.command.picker.is_some() => ("bg", "filter files and folders…"),
            None => (":", "type a command…"),
            Some(LoginPrompt::ServerUrl) => ("URL", "enter server address…"),
            Some(LoginPrompt::Username(_)) => ("Username", "enter username…"),
            Some(LoginPrompt::Password { .. }) => ("Password", "enter password…"),
        };
        let (suggestions, highlighted) = if let Some(picker) = &self.command.picker {
            picker.rows()
        } else if self.command.prompt.is_some() {
            (Vec::new(), 0)
        } else {
            (commands::suggestions(&self.command.input), 0)
        };
        let bar_width = (viewport_width * 0.38)
            .clamp(400.0, 600.0)
            .min(viewport_width - 16.);
        // Reserve the top inset, input, separator and borders.
        let rows = ((viewport_height * 0.90 - 63.) / 31.).floor().max(1.);
        let input = if matches!(self.command.prompt, Some(LoginPrompt::Password { .. })) {
            "•".repeat(self.command.input.chars().count())
        } else {
            self.command.input.clone()
        };
        let empty = input.is_empty();

        let suggestion_rows: Vec<AnyElement> = suggestions
            .into_iter()
            .enumerate()
            .map(|(index, suggestion)| {
                let fill = suggestion.fill.clone();
                let selected = index == highlighted;
                let primary = if selected { black } else { white };
                let secondary = if selected { black } else { grey };
                div()
                    .id(SharedString::from(format!("suggestion-{index}")))
                    .h(px(31.))
                    .flex_none()
                    .w_full()
                    .px(px(12.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .cursor_pointer()
                    .when(selected, |s| s.bg(white))
                    .when(!selected, |s| s.hover(|s| s.bg(hsla(0., 0., 1., 0.14))))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.command.picker.is_some() {
                            this.choose_background(Some(index), cx);
                            return;
                        }
                        this.command.selected = false;
                        this.command.input = fill.clone();
                        this.command.history_pos = None;
                        window.focus(&this.focus_handle);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(bar_width * 0.60))
                            .font_family(theme.font_mono.clone())
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(primary)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .line_clamp(1)
                            .child(suggestion.display),
                    )
                    .child(
                        div()
                            .ml(px(12.))
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(11.5))
                            .line_height(px(18.))
                            .text_color(secondary)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .line_clamp(1)
                            .child(suggestion.detail),
                    )
                    .into_any_element()
            })
            .collect();

        let mut island = div()
            .bg(black)
            .border_1()
            .border_color(white)
            .w(px(bar_width))
            .flex()
            .flex_col()
            .overflow_hidden();

        let input_area = if empty {
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.))
                .ml(px(6.))
                .child(div().w(px(1.5)).h(px(16.)).bg(white).flex_none())
                .child(
                    div()
                        .ml(px(4.))
                        .font_family(theme.font_mono.clone())
                        .text_size(px(13.5))
                        .line_height(px(20.))
                        .text_color(grey)
                        .child(placeholder),
                )
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.))
                .ml(px(6.))
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .min_w(px(0.))
                        .flex_shrink()
                        .child(
                            div()
                                .flex_none()
                                .font_family(theme.font_mono.clone())
                                .text_size(px(13.5))
                                .line_height(px(20.))
                                .text_color(white)
                                .whitespace_nowrap()
                                .when(self.command.selected, |s| s.bg(theme.accent))
                                .child(input),
                        ),
                )
                .child(div().ml(px(2.)).w(px(1.5)).h(px(16.)).bg(white).flex_none())
        };

        let bar = div()
            .h(px(40.))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .px(px(14.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(
                div()
                    .font_family(theme.font_mono.clone())
                    .text_size(px(15.))
                    .line_height(px(20.))
                    .font_weight(FontWeight::LIGHT)
                    .text_color(white)
                    .flex_none()
                    .child(prefix),
            )
            .child(input_area);

        island = island.child(bar);
        if !suggestion_rows.is_empty() {
            island = island.child(div().h(px(1.)).w_full().flex_none().bg(white));
        }
        if let Some(picker) = &self.command.picker {
            island = island.child(
                div()
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .text_color(grey)
                    .one_line()
                    .id("background-parent")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.parent_directory(cx)))
                    .child(picker.location()),
            );
        }
        if !suggestion_rows.is_empty() {
            island = island.child(
                div()
                    .id("command-results")
                    .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                        if let Some(picker) = &mut this.command.picker {
                            let dy = f32::from(e.delta.pixel_delta(px(31.)).y);
                            if dy != 0. {
                                picker.move_by(if dy > 0. { -1 } else { 1 });
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }
                    }))
                    .w_full()
                    .max_h(px(rows * 31. + 4.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .pb(px(4.))
                    .children(suggestion_rows),
            );
        }
        let mut popup = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .child(island);
        if self
            .toast
            .as_ref()
            .is_some_and(|toast| matches!(toast.kind, crate::app::ToastKind::Error))
        {
            popup = popup.child(self.render_toast(theme, cx));
        }
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h_full()
            .flex()
            .items_start()
            .pt(px(16.))
            .justify_center()
            .child(popup)
    }

    fn render_help(
        &self,
        viewport_width: f32,
        content_height: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const KEYS: &[(&str, &str)] = &[
            (":", "open command palette"),
            ("/", "search albums"),
            ("j / k", "next / previous album"),
            ("gg / G", "first / last album"),
            ("Enter", "play selected album"),
            ("a", "add selected album to queue"),
            ("e", "play selected album next"),
            ("Space", "play / pause"),
            ("n / p", "next / previous track"),
            ("Shift ← / →", "seek -5s / +5s"),
            ("+ / -", "volume up / down"),
            ("r / s", "cycle repeat / toggle shuffle"),
            ("Esc", "close overlay / clear search"),
        ];

        let keys: Vec<AnyElement> = KEYS
            .iter()
            .map(|(key, description)| {
                div()
                    .h(px(29.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(
                        div()
                            .min_w(px(62.))
                            .flex_none()
                            .px(px(7.))
                            .py(px(3.))
                            .rounded(px(4.))
                            .bg(rgb(0x202020))
                            .border_1()
                            .border_color(theme.divider)
                            .text_size(px(11.5))
                            .line_height(px(15.))
                            .text_color(theme.text_track)
                            .flex()
                            .justify_center()
                            .child(*key),
                    )
                    .child(
                        div()
                            .ml(px(12.))
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(theme.text_secondary)
                            .child(*description),
                    )
                    .into_any_element()
            })
            .collect();

        let command_rows: Vec<AnyElement> = COMMANDS
            .iter()
            .map(|spec| {
                div()
                    .h(px(25.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(
                        div()
                            .w(px(250.))
                            .flex_none()
                            .font_family(theme.font_mono.clone())
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(theme.text_bright)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .line_clamp(1)
                            .child(spec.display_usage()),
                    )
                    .child(
                        div()
                            .ml(px(12.))
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(11.5))
                            .line_height(px(17.))
                            .text_color(theme.text_secondary)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .line_clamp(1)
                            .child(spec.summary),
                    )
                    .into_any_element()
            })
            .collect();

        let panel_width = (viewport_width - 120.0).clamp(620.0, 920.0);
        let panel_height = (content_height - 80.0).clamp(420.0, 720.0);
        let panel = div()
            .id("help-panel")
            .w(px(panel_width))
            .h(px(panel_height))
            .rounded(px(12.))
            .bg(rgb(0x121212))
            .border_1()
            .border_color(theme.border)
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(24.))
                    .pt(px(20.))
                    .pb(px(14.))
                    .border_b_1()
                    .border_color(theme.divider)
                    .child(
                        div()
                            .text_size(px(19.))
                            .line_height(px(24.))
                            .font_weight(FontWeight::LIGHT)
                            .text_color(theme.text_bright)
                            .child("suz — commands & keys"),
                    )
                    .child(
                        div()
                            .mt(px(4.))
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(theme.text_secondary)
                            .child("Navidrome / Subsonic player · Sioyek-style command palette · Esc to close"),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_row()
                    .px(px(24.))
                    .pt(px(16.))
                    .pb(px(16.))
                    .overflow_hidden()
                    .child(
                        div()
                            .w(px(276.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .pr(px(20.))
                            .child(
                                div()
                                    .mb(px(6.))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::LIGHT)
                                    .text_color(theme.text_muted)
                                    .child("KEYS"),
                            )
                            .children(keys),
                    )
                    .child(div().w(px(1.)).flex_none().h_full().bg(theme.divider))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .pl(px(20.))
                            .child(
                                div()
                                    .mb(px(6.))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::LIGHT)
                                    .text_color(theme.text_muted)
                                    .child("COMMANDS (type : then Tab to complete)"),
                            )
                            .child(
                                div()
                                    .id("help-command-list")
                                    .flex_1()
                                    .min_h(px(0.))
                                    .overflow_y_scroll()
                                    .scrollbar_width(px(0.))
                                    .children(command_rows),
                            ),
                    ),
            );

        div()
            .id("help-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.58))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.help_open = false;
                    cx.notify();
                }),
            )
            .child(panel)
            .into_any_element()
    }

    fn render_toast(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(toast) = &self.toast else {
            return div().into_any_element();
        };
        // Match the Sioyek-style command menu: square black panel, 1px white
        // rule, white monospace ink, square marker, no rounded corners/shadow.
        let black = rgb(0x000000);
        let white = rgb(0xFFFFFF);
        let text = toast.text.clone();
        div()
            .id("toast")
            .max_w(px(520.))
            .flex()
            .flex_row()
            .items_center()
            .px(px(14.))
            .py(px(9.))
            .bg(black)
            .border_1()
            .border_color(white)
            .rounded(px(0.))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.toast = None;
                cx.notify();
            }))
            .child(div().w(px(8.)).h(px(8.)).flex_none().bg(white))
            .child(
                div()
                    .ml(px(10.))
                    .font_family(theme.font_mono.clone())
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(white)
                    .child(text),
            )
            .into_any_element()
    }
}

fn playback_button(
    id: &'static str,
    icon_name: IconName,
    size: f32,
    color: Hsla,
    theme: &Theme,
    cx: &mut Context<SuzApp>,
    handler: impl Fn(&mut SuzApp, &mut Context<SuzApp>) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(31.))
        .h(px(28.))
        .flex_none()
        .rounded(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(theme.hover))
        .on_click(cx.listener(move |this, _, _, cx| handler(this, cx)))
        .child(icon(icon_name, size, color))
}

fn splitter_line(theme: &Theme) -> impl IntoElement {
    div()
        .w(px(SPLITTER_WIDTH))
        .h_full()
        .flex_none()
        .bg(theme.glass)
        .child(div().size_full().bg(theme.border))
}

// Keep the resize target wider than the line without leaving gaps at junctions.
fn splitter_handle(which: DragSplit, x: f32, cx: &mut Context<SuzApp>) -> impl IntoElement {
    const HIT_WIDTH: f32 = 6.;
    let id = match which {
        DragSplit::Left => "split-left",
        DragSplit::Right => "split-right",
    };
    div()
        .id(id)
        .absolute()
        .top_0()
        .left(px(x - (HIT_WIDTH - SPLITTER_WIDTH) * 0.5))
        .w(px(HIT_WIDTH))
        .h_full()
        .occlude()
        .cursor_col_resize()
        .hover(|s| s.bg(hsla(0., 0., 1., 0.06)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event, window, cx| {
                this.on_splitter_mouse_down(which, event, window, cx);
            }),
        )
}

fn paint_track_bar(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    progress: f32,
    active: bool,
    track: Hsla,
    fill_color: Hsla,
    knob: Hsla,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if width < 2.0 || height < 2.0 {
        return;
    }
    let progress = progress.clamp(0.0, 1.0);
    let origin_x = f32::from(bounds.origin.x);
    let origin_y = f32::from(bounds.origin.y);
    let track_h = 3.0;
    let track_y = origin_y + (height - track_h) * 0.5;
    window.paint_quad(quad(
        Bounds {
            origin: gpui::point(px(origin_x), px(track_y)),
            size: gpui::size(px(width), px(track_h)),
        },
        px(track_h * 0.5),
        track,
        px(0.),
        transparent_black(),
        BorderStyle::Solid,
    ));
    if active {
        let fill_w = (width * progress)
            .max(if progress > 0.0 { 3.0 } else { 0.0 })
            .min(width);
        if fill_w > 0.0 {
            window.paint_quad(quad(
                Bounds {
                    origin: gpui::point(px(origin_x), px(track_y)),
                    size: gpui::size(px(fill_w), px(track_h)),
                },
                px(track_h * 0.5),
                fill_color,
                px(0.),
                transparent_black(),
                BorderStyle::Solid,
            ));
        }
        let knob_d = 8.0;
        let knob_x =
            (origin_x + width * progress - knob_d * 0.5).clamp(origin_x, origin_x + width - knob_d);
        window.paint_quad(quad(
            Bounds {
                origin: gpui::point(px(knob_x), px(origin_y + (height - knob_d) * 0.5)),
                size: gpui::size(px(knob_d), px(knob_d)),
            },
            px(knob_d * 0.5),
            knob,
            px(0.),
            transparent_black(),
            BorderStyle::Solid,
        ));
    }
}

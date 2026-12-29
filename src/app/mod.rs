//! Application state, playback/queue orchestration and command execution.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use gpui::{
    AppContext as _, Context, Entity, KeyDownEvent, ListAlignment, ListState, MouseButton,
    Subscription, Task, Window, px,
};
use rand::seq::SliceRandom as _;
use tokio::sync::oneshot;

use crate::artwork::{ArtworkStore, SharedClient};
use crate::audio::{AudioEngine, AudioEvent, PlaybackState};
mod background;
pub(crate) mod commands;
mod network;
#[cfg(target_os = "macos")]
mod now_playing;
mod playback;
mod queue;
use crate::db::Db;
use crate::model::{Album, Server, Track};
use crate::moodbar::MoodbarCell;
use crate::subsonic::{SubsonicClient, SyncProgress, normalize_base_url};
use commands::{LibrarySort, ParsedCommand, RepeatSetting, ShuffleTarget};
use queue::QueueItem;

// Keep decoding, FFT work and SQLite off GPUI's executor, which also serves
// artwork. A skipped track releases its shared audio buffer at the next cell.
async fn waveform_job(
    runtime: &tokio::runtime::Handle,
    db: Db,
    server: i64,
    id: String,
    data: bytes::Bytes,
    duration_ms: u64,
    generation: Arc<AtomicU64>,
    expected: u64,
) -> Vec<MoodbarCell> {
    let writer = runtime.clone();
    runtime
        .spawn_blocking(move || {
            let cancelled = || generation.load(Ordering::Acquire) != expected;
            if cancelled() {
                return Vec::new();
            }
            if let Ok(Some(bytes)) = db.load_moodbar(server, &id) {
                let cells = crate::moodbar::decode_cells(&bytes);
                if !cells.is_empty() {
                    return cells;
                }
            }
            let cells = crate::moodbar::analyze_until(data, duration_ms.max(500), &id, cancelled);
            if !cells.is_empty() && !cancelled() {
                let encoded = crate::moodbar::encode_cells(&cells);
                // Publish the waveform without waiting for an audio-cache write lock.
                writer.spawn_blocking(move || {
                    if let Err(error) = db.save_moodbar(server, &id, &encoded) {
                        log::warn!("could not cache moodbar: {error}");
                    }
                });
            }
            cells
        })
        .await
        .unwrap_or_default()
}

pub const SPLITTER_WIDTH: f32 = 2.0;

/// Give the three columns sensible minimums while respecting the user's saved
/// fractions, then return their pixel widths (splitters excluded).
pub fn layout_widths(width: f32, left_frac: f32, center_frac: f32) -> (f32, f32, f32) {
    let usable = (width - 2.0 * SPLITTER_WIDTH).max(120.0);
    let min_left = 210.0_f32.min(usable * 0.28);
    let min_center = 300.0_f32.min(usable * 0.34);
    let min_right = 320.0_f32.min(usable * 0.30);
    let max_left = (usable - min_center - min_right).max(min_left);
    let left = (left_frac.clamp(0.10, 0.70) * usable).clamp(min_left, max_left);
    let max_center = (usable - left - min_right).max(min_center);
    let center = (center_frac.clamp(0.10, 0.70) * usable).clamp(min_center, max_center);
    let right = (usable - left - center).max(60.0_f32);
    (left, center, right)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragSplit {
    Left,
    Right,
}

pub(crate) struct SplitDrag {
    which: DragSplit,
    press_x: f32,
    start_width: f32,
    moved: bool,
}

impl SplitDrag {
    fn width_at(&mut self, x: f32) -> Option<f32> {
        let delta = x - self.press_x;
        // Ignore click jitter and preserve the grab point within the handle.
        if !self.moved && delta.abs() < 4.0 {
            return None;
        }
        self.moved = true;
        Some(self.start_width + delta)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn as_setting(self) -> &'static str {
        match self {
            RepeatMode::Off => "off",
            RepeatMode::All => "all",
            RepeatMode::One => "one",
        }
    }

    fn from_setting(value: Option<String>) -> Self {
        match value.as_deref() {
            Some("all") => RepeatMode::All,
            Some("one") => RepeatMode::One,
            _ => RepeatMode::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Current {
    pub queue_index: usize,
    pub track_index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CenterRow {
    Album {
        album_idx: usize,
    },
    Track {
        album_idx: usize,
        track_index: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueRow {
    Album {
        queue_index: usize,
    },
    Track {
        queue_index: usize,
        track_index: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub expires: Option<Instant>,
}

pub enum LoginPrompt {
    ServerUrl,
    Username(String),
    Password { base: String, username: String },
}

#[derive(Default)]
pub struct CommandState {
    pub prompt: Option<LoginPrompt>,
    server_name: Option<String>,
    pub picker: Option<background::Picker>,
    pub selected: bool,
    pub open: bool,
    pub input: String,
    pub history: Vec<String>,
    pub history_pos: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct SyncState {
    pub done: usize,
    pub total: usize,
    pub phase: &'static str,
}

pub struct SuzApp {
    pub db: Db,
    persistence: crate::persistence::Persistence,
    pub tokio: tokio::runtime::Handle,
    pub client: SharedClient,
    pub artwork: Entity<ArtworkStore>,

    pub server: Option<Server>,
    pub library: Vec<Album>,
    pub by_id: HashMap<i64, usize>,
    /// Display order (album indices into `library`), shuffled or sorted.
    pub order: Vec<usize>,
    /// `order` after applying the search filter.
    pub visible: Vec<usize>,
    library_sort: LibrarySort,
    pub search: String,
    pub search_editing: bool,
    pub selected_album: Option<i64>,
    pub track_rows: crate::track_rows::TrackRows,
    pub pressed_row: Option<CenterRow>,
    pub scroll: crate::library_scroll::LibraryScroll,

    pub queue: Vec<QueueItem>,
    pub current: Option<Current>,
    pub queue_rows: Vec<QueueRow>,
    pub queue_text: crate::track_rows::TrackRows,
    pub queue_tail: Option<(Option<Current>, usize, u32)>,
    pub queue_list_state: ListState,
    pub queue_shuffle: bool,
    pub transcode: bool,
    pub stream_label: Option<String>,
    album_check: Option<Task<()>>,
    pub repeat: RepeatMode,

    pub audio: AudioEngine,
    audio_events: std::sync::mpsc::Receiver<AudioEvent>,
    pub status: PlaybackState,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: f32,
    pub play_token: u64,

    pub command: CommandState,
    pub help_open: bool,
    pub toast: Option<Toast>,
    pub sync: Option<SyncState>,

    pub focus_handle: gpui::FocusHandle,
    pub g_pending: bool,
    pub last_window_title: String,
    pub last_saved: Instant,
    #[cfg(target_os = "macos")]
    controls: now_playing::Controls,
    tick_task: Option<Task<()>>,
    _quit: Subscription,

    // Resizable columns and draggable controls
    pub left_frac: f32,
    pub center_frac: f32,
    pub(crate) drag_split: Option<SplitDrag>,
    pub dragging_seek: bool,
    pending_seek: Option<(u64, u64, Instant)>,
    pub seek_slider_x: f32,
    pub seek_slider_w: f32,
    pub volume_hud_until: Option<Instant>,
    pub volume_hud: crate::motion::CubicTimeline,
    pub moodbar_cells: std::sync::Arc<[MoodbarCell]>,
    pub waveform: crate::waveform::Waveform,
    pub moodbar_track: Option<String>,
    pub moodbar_is_analysis: bool,
    pub wallpaper: Option<std::sync::Arc<gpui::RenderImage>>,
    wallpaper_task: Option<Task<()>>,
    current_audio: Option<playback::CurrentAudio>,
    preload: Option<playback::Preload>,
    loading: Option<Task<()>>,
    streaming: bool,
    preload_generation: u64,
    analysis_token: Arc<AtomicU64>,
}

impl SuzApp {
    pub fn new(
        db: Db,
        tokio: tokio::runtime::Handle,
        client: SharedClient,
        artwork: Entity<ArtworkStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (audio, audio_events) = AudioEngine::new();
        let focus_handle = cx.focus_handle();
        let quit = cx.on_app_quit(|this: &mut Self, cx| {
            this.save_playback_state(cx);
            let flushed = this.persistence.flush();
            async move {
                let _ = flushed.await;
            }
        });
        let mut app = Self {
            persistence: crate::persistence::Persistence::new(db.clone()),
            db,
            tokio,
            client,
            artwork,
            server: None,
            library: Vec::new(),
            by_id: HashMap::new(),
            order: Vec::new(),
            visible: Vec::new(),
            library_sort: LibrarySort::Random,
            search: String::new(),
            search_editing: false,
            selected_album: None,
            track_rows: Default::default(),
            pressed_row: None,
            scroll: Default::default(),
            queue: Vec::new(),
            current: None,
            queue_rows: Vec::new(),
            queue_text: Default::default(),
            queue_tail: None,
            queue_list_state: ListState::new(0, ListAlignment::Top, px(168.)),
            queue_shuffle: false,
            transcode: false,
            stream_label: None,
            album_check: None,
            repeat: RepeatMode::Off,

            audio,
            audio_events,
            status: PlaybackState::Stopped,
            position_ms: 0,
            duration_ms: 0,
            volume: 0.8,
            play_token: 0,
            command: CommandState::default(),
            help_open: false,
            toast: None,
            sync: None,
            focus_handle,
            g_pending: false,
            last_window_title: String::new(),
            last_saved: Instant::now(),
            #[cfg(target_os = "macos")]
            controls: now_playing::Controls::new(),
            tick_task: None,
            _quit: quit,
            left_frac: 0.32,
            center_frac: 0.305,
            drag_split: None,
            dragging_seek: false,
            pending_seek: None,
            seek_slider_x: 0.0,
            seek_slider_w: 1.0,
            volume_hud_until: None,
            volume_hud: crate::motion::CubicTimeline::new(0.0),
            moodbar_cells: Default::default(),
            waveform: Default::default(),
            moodbar_track: None,
            moodbar_is_analysis: false,
            wallpaper_task: None,
            wallpaper: crate::artwork::decode_image(
                include_bytes!("../../assets/player_background.jpg"),
                1920,
            )
            .ok(),
            current_audio: None,
            preload: None,
            loading: None,
            streaming: false,
            preload_generation: 0,
            analysis_token: Arc::new(AtomicU64::new(0)),
        };
        app.load_from_db(cx);
        if let Ok(Some(path)) = app.db.get_setting("wallpaper") {
            app.load_background(path.into(), false, cx);
        }
        app.audio.set_volume(app.volume);

        let task = cx.spawn(async move |this, cx| {
            let mut interval_ms = 33;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(interval_ms))
                    .await;
                let alive = this.update(cx, |app, cx| {
                    if app.tick(cx) {
                        cx.notify();
                    }
                    // Scrolling and animations use frame callbacks, not this timer.
                    interval_ms = if app.pending_seek.is_some()
                        || app.status == PlaybackState::Loading
                    {
                        16
                    } else if app.status == PlaybackState::Playing || app.volume_hud_until.is_some()
                    {
                        33
                    } else {
                        100
                    };
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        app.tick_task = Some(task);
        // Show SQLite immediately, then refresh changed and removed albums
        // as well as new ones. A failed fetch leaves the cached library intact.
        if app.server.is_some() {
            app.sync_library(true, cx);
        }
        window.focus(&app.focus_handle);
        app
    }

    // ------------------------------------------------------------ persistence

    fn load_from_db(&mut self, cx: &mut Context<Self>) {
        self.library_sort = self
            .db
            .get_setting("library_sort")
            .ok()
            .flatten()
            .as_deref()
            .and_then(LibrarySort::parse)
            .unwrap_or_else(|| {
                if self.db.get_bool("shuffled").unwrap_or(true) {
                    LibrarySort::Random
                } else {
                    LibrarySort::Title
                }
            });
        self.queue_shuffle = self.db.get_bool("queue_shuffle").unwrap_or(false);
        self.transcode = self.db.get_bool("transcode").unwrap_or(false);
        self.repeat = RepeatMode::from_setting(self.db.get_setting("repeat").ok().flatten());
        self.moodbar_cells = Default::default();
        self.moodbar_track = None;
        self.moodbar_is_analysis = false;
        self.volume = self
            .db
            .get_setting("volume")
            .ok()
            .flatten()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.8)
            .clamp(0.0, 1.0);
        self.left_frac = self
            .db
            .get_setting("left_frac")
            .ok()
            .flatten()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.32)
            .clamp(0.10, 0.70);
        self.center_frac = self
            .db
            .get_setting("center_frac")
            .ok()
            .flatten()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.305)
            .clamp(0.10, 0.70);
        self.command.history = self
            .db
            .get_setting("command_history")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default();
        // Older versions recorded inline credentials in history. Never show
        // those lines again or copy them back into the command editor.
        let before = self.command.history.len();
        self.command
            .history
            .retain(|line| matches!(commands::parse(line), Ok(cmd) if cmd.record_in_history()));
        if self.command.history.len() != before {
            if let Ok(raw) = serde_json::to_string(&self.command.history) {
                self.persistence.settings([("command_history", Some(raw))]);
            }
        }
        self.command.history_pos = None;
        self.search.clear();
        self.search_editing = false;
        self.selected_album = None;
        self.scroll.reset();
        self.library.clear();
        self.by_id.clear();
        self.order.clear();
        self.visible.clear();
        self.queue.clear();
        self.current = None;
        self.status = PlaybackState::Stopped;
        self.position_ms = 0;
        self.duration_ms = 0;
        self.play_token += 1;
        self.analysis_token
            .store(self.play_token, Ordering::Release);
        self.loading = None;
        self.streaming = false;
        self.preload = None;
        self.current_audio = None;
        self.audio.stop();
        self.sync = None;

        match self.db.active_server() {
            Ok(Some(server)) => {
                match SubsonicClient::new(&server.url, &server.username, &server.password) {
                    Ok(mut client) => {
                        client.transcode = self.transcode;
                        if let Ok(mut slot) = self.client.lock() {
                            *slot = Some(client);
                        }
                    }
                    Err(error) => {
                        log::warn!("saved server has an invalid URL: {error}");
                    }
                }
                self.server = Some(server.clone());
                self.library = self.db.load_library(server.id).unwrap_or_default();
                self.by_id = self
                    .library
                    .iter()
                    .enumerate()
                    .map(|(index, album)| (album.id, index))
                    .collect();
                self.queue = self
                    .db
                    .load_queue(server.id)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|item| {
                        let album = self.album_by_id(item.album_id)?;
                        QueueItem::restore(item, album)
                    })
                    .collect();
                let saved_index = self
                    .db
                    .get_i64("current_queue_index")
                    .and_then(|ix| usize::try_from(ix).ok());
                let saved_album = self.db.get_i64("current_album");
                let saved_track = self.db.get_i64("current_track").unwrap_or(0) as usize;
                let saved_pos = self.db.get_i64("position_ms").unwrap_or(0).max(0) as u64;
                if let Some(album_id) = saved_album {
                    if let Some(queue_index) = saved_index
                        .filter(|&i| {
                            self.queue
                                .get(i)
                                .is_some_and(|entry| entry.album_id == album_id)
                        })
                        .or_else(|| {
                            self.queue
                                .iter()
                                .position(|entry| entry.album_id == album_id)
                        })
                    {
                        if let Some(track) = self
                            .queue_album(queue_index)
                            .and_then(|album| album.tracks.get(saved_track))
                        {
                            let dur = track.duration as u64 * 1000;
                            self.current = Some(Current {
                                queue_index,
                                track_index: saved_track,
                            });
                            self.duration_ms = dur;
                            self.position_ms = saved_pos.min(dur.max(1));
                        }
                    }
                }
                if self.current.is_some() && self.current_track_ref().is_none() {
                    self.current = None;
                }
                self.restore_moodbar_for_current();
            }
            _ => {
                if let Ok(mut slot) = self.client.lock() {
                    *slot = None;
                }
            }
        }

        self.rebuild_order();
        self.rebuild_rows(cx);
        self.rebuild_queue_rows(cx);
        self.artwork.update(cx, |art, cx| {
            art.warm_previews(&self.library, &self.order, cx)
        });
        self.selected_album = self
            .visible
            .first()
            .and_then(|idx| self.library.get(*idx))
            .map(|album| album.id);
        self.audio.set_volume(self.volume);
        cx.notify();
    }

    fn rebuild_order(&mut self) {
        let mut order: Vec<usize> = (0..self.library.len()).collect();
        match self.library_sort {
            LibrarySort::Random => order.shuffle(&mut rand::rng()),
            LibrarySort::Date => order.sort_by_key(|&i| std::cmp::Reverse(self.library[i].year)),
            LibrarySort::Artist | LibrarySort::Title => order.sort_by_cached_key(|&i| {
                let album = &self.library[i];
                let artist = album.artist.to_lowercase();
                let title = album.display_name().to_lowercase();
                if self.library_sort == LibrarySort::Artist {
                    (artist, title)
                } else {
                    (title, artist)
                }
            }),
        }
        self.order = order;
    }

    fn rebuild_visible(&mut self) {
        let query = self.search.trim().to_lowercase();
        self.visible.clear();
        if query.is_empty() {
            self.visible.extend_from_slice(&self.order);
        } else {
            self.visible
                .extend(self.order.iter().copied().filter(|&index| {
                    let album = &self.library[index];
                    album.name.to_lowercase().contains(&query)
                        || album.artist.to_lowercase().contains(&query)
                        || album.year.is_some_and(|y| y.to_string().contains(&query))
                        || album
                            .tracks
                            .iter()
                            .any(|track| track.title.to_lowercase().contains(&query))
                }));
        }
        if let Some(selected) = self.selected_album {
            if !self
                .visible
                .iter()
                .any(|idx| self.library[*idx].id == selected)
            {
                self.selected_album = None;
            }
        }
        self.track_rows = Default::default();
        self.pressed_row = None;
        self.scroll
            .layout(self.visible.iter().map(|&i| self.library[i].tracks.len()));
    }

    pub fn center_row(&self, ix: usize) -> Option<CenterRow> {
        let (album, offset) = self.scroll.row(ix)?;
        let album_idx = *self.visible.get(album)?;
        Some(if offset == 0 {
            CenterRow::Album { album_idx }
        } else {
            CenterRow::Track {
                album_idx,
                track_index: offset - 1,
            }
        })
    }

    fn rebuild_rows(&mut self, _cx: &mut Context<Self>) {
        self.rebuild_visible();
    }

    fn rebuild_queue_rows(&mut self, cx: &mut Context<Self>) {
        self.queue_rows.clear();
        self.queue_text = Default::default();
        self.queue_tail = None;
        for queue_index in 0..self.queue.len() {
            let Some(track_count) = self
                .queue_album(queue_index)
                .map(|album| album.tracks.len())
            else {
                continue;
            };
            if !self.queue[queue_index].standalone() {
                self.queue_rows.push(QueueRow::Album { queue_index });
            }
            for track_index in 0..track_count {
                self.queue_rows.push(QueueRow::Track {
                    queue_index,
                    track_index,
                });
            }
        }
        self.queue_list_state.reset(self.queue_rows.len());
        self.prepare_next(cx);
    }

    pub fn album_by_id(&self, album_id: i64) -> Option<&Album> {
        self.by_id
            .get(&album_id)
            .and_then(|index| self.library.get(*index))
    }

    pub fn queue_album(&self, queue_index: usize) -> Option<&Album> {
        let entry = self.queue.get(queue_index)?;
        Some(entry.album(self.album_by_id(entry.album_id)?))
    }

    pub fn current_track_ref(&self) -> Option<(&Album, &Track, usize, usize)> {
        let current = self.current?;
        let album = self.queue_album(current.queue_index)?;
        let track = album.tracks.get(current.track_index)?;
        Some((album, track, current.queue_index, current.track_index))
    }

    fn restore_moodbar_for_current(&mut self) {
        let info = self.current_track_ref().map(|(album, track, _, _)| {
            (
                album.server_id,
                track.remote_id.clone(),
                track.duration as u64 * 1000,
            )
        });
        match info {
            Some((server_id, remote_id, duration_ms)) => {
                self.set_moodbar_for_track(server_id, &remote_id, duration_ms);
            }
            None => {
                self.moodbar_track = None;
                self.moodbar_cells = Default::default();
            }
        }
    }

    /// Load cached moodbar data; returns true when real analysis was found.
    /// Otherwise installs a deterministic placeholder until analysis finishes.
    fn set_moodbar_for_track(&mut self, server_id: i64, remote_id: &str, duration_ms: u64) -> bool {
        self.moodbar_track = Some(remote_id.to_string());
        if let Ok(Some(bytes)) = self.db.load_moodbar(server_id, remote_id) {
            let cells = crate::moodbar::decode_cells(&bytes);
            if !cells.is_empty() {
                self.moodbar_cells = cells.into();
                self.moodbar_is_analysis = true;
                return true;
            }
        }
        self.moodbar_cells = Default::default();
        self.moodbar_is_analysis = false;
        false
    }

    pub fn is_current_track(&self, album_id: i64, track_index: usize) -> bool {
        let Some(current) = self.current else {
            return false;
        };
        if self
            .queue
            .get(current.queue_index)
            .map(|item| item.album_id)
            != Some(album_id)
        {
            return false;
        }
        self.current_track_ref().is_some_and(|(_, playing, _, _)| {
            self.album_by_id(album_id)
                .and_then(|album| album.tracks.get(track_index))
                .is_some_and(|track| track.remote_id == playing.remote_id)
        })
    }

    fn current_album_id(&self) -> Option<i64> {
        self.current.and_then(|current| {
            self.queue
                .get(current.queue_index)
                .map(|item| item.album_id)
        })
    }

    fn save_queue(&self) {
        if let Some(server) = &self.server {
            self.persistence
                .queue(server.id, self.queue.iter().map(QueueItem::saved).collect());
        }
    }

    pub fn save_playback_state(&mut self, _cx: &mut Context<Self>) {
        self.last_saved = Instant::now();
        if self.server.is_none() {
            return;
        }
        let current = self.current.and_then(|c| {
            self.queue
                .get(c.queue_index)
                .map(|entry| (entry.album_id, c.track_index))
        });
        self.persistence.settings([
            (
                "current_queue_index",
                self.current.map(|c| c.queue_index.to_string()),
            ),
            ("current_album", current.map(|(id, _)| id.to_string())),
            ("current_track", current.map(|(_, ix)| ix.to_string())),
            ("position_ms", current.map(|_| self.position_ms.to_string())),
            ("left_frac", Some(format!("{:.4}", self.left_frac))),
            ("center_frac", Some(format!("{:.4}", self.center_frac))),
        ]);
    }

    fn push_history(&mut self, line: &str) {
        if self.command.history.last().map(String::as_str) == Some(line) {
            return;
        }
        self.command.history.push(line.to_string());
        if self.command.history.len() > 100 {
            let excess = self.command.history.len() - 100;
            self.command.history.drain(0..excess);
        }
        if let Ok(raw) = serde_json::to_string(&self.command.history) {
            self.persistence.settings([("command_history", Some(raw))]);
        }
    }

    // ---------------------------------------------------------------- toasts

    pub fn toast(
        &mut self,
        text: impl Into<String>,
        kind: ToastKind,
        ttl: Option<Duration>,
        cx: &mut Context<Self>,
    ) {
        self.toast = Some(Toast {
            text: text.into(),
            kind,
            expires: ttl.map(|ttl| Instant::now() + ttl),
        });
        cx.notify();
    }

    pub fn toast_info(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.toast(text, ToastKind::Info, Some(Duration::from_secs(3)), cx);
    }

    pub fn toast_success(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.toast(text, ToastKind::Success, Some(Duration::from_secs(3)), cx);
    }

    pub fn toast_error(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.toast(text, ToastKind::Error, Some(Duration::from_secs(6)), cx);
    }

    // --------------------------------------------------------------- ticking

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;

        loop {
            match self.audio_events.try_recv() {
                Ok(AudioEvent::Started { token }) => {
                    if token == self.play_token {
                        if self.status == PlaybackState::Loading {
                            self.status = PlaybackState::Playing;
                            changed = true;
                        }
                        let shared = self.audio.shared();
                        let dur = shared.duration().as_millis() as u64;
                        if dur > 0 {
                            self.duration_ms = dur;
                        }
                        if self.pending_seek.is_none() && !shared.seeking() {
                            self.position_ms = shared.position().as_millis() as u64;
                        }
                    }
                }
                Ok(AudioEvent::Scrobble { token }) => {
                    if token == self.play_token {
                        self.scrobble_current();
                    }
                }
                Ok(AudioEvent::Transition { token, generation }) => {
                    if token == self.play_token {
                        self.transition(generation, cx);
                        changed = true;
                    }
                }
                Ok(AudioEvent::Ended { token }) => {
                    if token == self.play_token {
                        self.advance_after_end(cx);
                        changed = true;
                    }
                }
                Ok(AudioEvent::Error { token, message }) => {
                    if token == self.play_token {
                        self.status = PlaybackState::Error;
                        self.preload = None;
                        self.current_audio = None;
                        self.audio.fail(token, message.clone());
                        self.toast_error(format!("Playback error: {message}"), cx);
                        changed = true;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
        // Keep one preview target. A drag never drives the decoder, and
        // another click replaces the target before the quiet period expires.
        if let Some((token, target, since)) = self.pending_seek {
            if token != self.play_token
                || matches!(self.status, PlaybackState::Stopped | PlaybackState::Error)
            {
                self.pending_seek = None;
            } else if self.status != PlaybackState::Loading
                && !self.dragging_seek
                && since.elapsed() >= Duration::from_millis(90)
            {
                self.pending_seek = None;
                self.audio.seek(target);
                self.save_playback_state(cx);
            }
        } else if matches!(self.status, PlaybackState::Playing | PlaybackState::Paused)
            && !self.audio.shared().seeking()
        {
            // Keep the preview visible until the worker publishes the new clock.
            let shared = self.audio.shared();
            let pos = shared.position().as_millis() as u64;
            let dur = shared.duration().as_millis() as u64;
            if pos != self.position_ms {
                // Advance the playhead in half-pixel increments instead of
                // jumping once per second. Avoid repainting identical frames.
                let steps = (self.seek_slider_w.max(1.) * 2.) as u64;
                let step = |ms: u64| ms.saturating_mul(steps) / dur.max(1);
                if pos / 1000 != self.position_ms / 1000 || step(pos) != step(self.position_ms) {
                    changed = true;
                }
                self.position_ms = pos;
            }
            if dur > 0 && dur != self.duration_ms {
                self.duration_ms = dur;
                changed = true;
            }
        }
        if self.status == PlaybackState::Playing {
            if self.last_saved.elapsed() >= Duration::from_secs(2) {
                self.save_playback_state(cx);
            }
        }
        if let Some(toast) = &self.toast {
            if toast
                .expires
                .is_some_and(|expires| Instant::now() >= expires)
            {
                self.toast = None;
                changed = true;
            }
        }
        let now = Instant::now();
        if self.volume_hud_until.is_some_and(|until| now >= until) {
            self.volume_hud_until = None;
            if self.volume_hud.target() > 0.0 {
                self.volume_hud
                    .animate_to(0.0, Duration::from_millis(150), now);
                changed = true;
            }
        }
        #[cfg(target_os = "macos")]
        self.update_controls(cx);
        changed
    }

    // ------------------------------------------------------------- playback

    pub fn play_album(&mut self, album_id: i64, start_track: usize, cx: &mut Context<Self>) {
        let Some(album_idx) = self.by_id.get(&album_id).copied() else {
            self.toast_error("Album not found", cx);
            return;
        };
        let track_count = self.library[album_idx].tracks.len();
        if track_count == 0 {
            self.toast_error("That album has no tracks", cx);
            return;
        }
        let start = start_track.min(track_count - 1);
        self.queue = vec![QueueItem::whole(album_id)];
        self.current = Some(Current {
            queue_index: 0,
            track_index: start,
        });
        self.follow_album(album_id);
        self.start_current_track(0, cx);
        self.rebuild_queue_rows(cx);
        self.save_queue();
    }

    pub fn play_queue_entry(
        &mut self,
        queue_index: usize,
        track_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(album) = self.queue_album(queue_index) else {
            return;
        };
        if album.tracks.is_empty() {
            return;
        }
        let track_index = track_index.min(album.tracks.len() - 1);
        self.current = Some(Current {
            queue_index,
            track_index,
        });
        if let Some(album_id) = self.queue.get(queue_index).map(|entry| entry.album_id) {
            self.follow_album(album_id);
        }
        self.start_current_track(0, cx);
    }

    pub fn queue_add_album(&mut self, album_id: i64, cx: &mut Context<Self>) {
        let Some(name) = self.album_by_id(album_id).map(Album::display_name) else {
            self.toast_error("Album not found", cx);
            return;
        };
        self.queue.push(QueueItem::whole(album_id));
        self.refresh_queue_in_place(cx);
        self.save_queue();
        self.save_playback_state(cx);
        self.toast_info(format!("Queued {name}"), cx);
        cx.notify();
    }

    pub fn queue_album_next(&mut self, album_id: i64, cx: &mut Context<Self>) {
        let Some(album) = self.album_by_id(album_id).cloned() else {
            self.toast_error("Album not found", cx);
            return;
        };
        let position = self
            .current
            .map(|current| (current.queue_index + 1).min(self.queue.len()))
            .unwrap_or(self.queue.len());
        self.queue.insert(position, QueueItem::whole(album_id));
        self.rebuild_queue_rows(cx);
        self.save_queue();
        self.toast_info(format!("Playing next: {}", album.display_name()), cx);
        cx.notify();
    }

    fn refresh_queue_in_place(&mut self, cx: &mut Context<Self>) {
        let top = self.queue_list_state.logical_scroll_top();
        self.rebuild_queue_rows(cx);
        self.queue_list_state.scroll_to(top);
    }

    pub fn queue_remove(&mut self, index: usize, cx: &mut Context<Self>) -> Result<(), String> {
        if index >= self.queue.len() {
            return Err(format!(
                "queue has {} album{}",
                self.queue.len(),
                if self.queue.len() == 1 { "" } else { "s" }
            ));
        }
        let removed_current = self
            .current
            .is_some_and(|current| current.queue_index == index);
        self.queue.remove(index);
        if removed_current {
            self.current = None;
            self.duration_ms = 0;
            self.stop_playback(cx);
        } else if let Some(current) = &mut self.current {
            if current.queue_index > index {
                current.queue_index -= 1;
            }
        }
        self.refresh_queue_in_place(cx);
        self.save_queue();
        self.save_playback_state(cx);
        cx.notify();
        Ok(())
    }

    pub fn queue_move(
        &mut self,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let len = self.queue.len();
        if from >= len || to >= len {
            return Err(format!(
                "queue has {} album{}",
                len,
                if len == 1 { "" } else { "s" }
            ));
        }
        if from == to {
            return Ok(());
        }
        let album_id = self.queue.remove(from);
        self.queue.insert(to, album_id);
        if let Some(current) = &mut self.current {
            let old = current.queue_index;
            current.queue_index = if old == from {
                to
            } else if from < old && old <= to {
                old - 1
            } else if to <= old && old < from {
                old + 1
            } else {
                old
            };
        }
        self.refresh_queue_in_place(cx);
        self.save_queue();
        self.save_playback_state(cx);
        cx.notify();
        Ok(())
    }

    pub fn queue_clear(&mut self, cx: &mut Context<Self>) {
        self.queue.clear();
        self.current = None;
        self.stop_playback(cx);
        self.duration_ms = 0;
        self.rebuild_queue_rows(cx);
        self.save_queue();
        self.save_playback_state(cx);
    }

    fn shuffle_upcoming(&mut self, cx: &mut Context<Self>) {
        if self.queue.is_empty() {
            return;
        }
        let mut rng = rand::rng();
        match self.current.map(|current| current.queue_index) {
            Some(current_index) if current_index < self.queue.len() => {
                let tail = &mut self.queue[current_index + 1..];
                tail.shuffle(&mut rng);
            }
            _ => self.queue.shuffle(&mut rng),
        }
        self.rebuild_queue_rows(cx);
        self.save_queue();
    }

    pub fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        match self.status {
            PlaybackState::Playing => {
                self.audio.pause();
                self.status = PlaybackState::Paused;
                self.save_playback_state(cx);
                cx.notify();
            }
            PlaybackState::Paused => {
                self.audio.resume();
                self.status = PlaybackState::Playing;
                cx.notify();
            }
            PlaybackState::Loading => {}
            PlaybackState::Stopped | PlaybackState::Error => {
                if self.current.is_some() {
                    let start = if self.duration_ms > 0 && self.position_ms >= self.duration_ms {
                        0
                    } else {
                        self.position_ms
                    };
                    self.start_current_track(start, cx);
                } else if !self.queue.is_empty() {
                    self.current = Some(Current {
                        queue_index: 0,
                        track_index: 0,
                    });
                    self.start_current_track(0, cx);
                } else if self.selected_album.is_some() {
                    self.play_selected(cx);
                } else {
                    self.toast_info("Nothing to play — select an album", cx);
                }
            }
        }
    }

    pub fn pause_playback(&mut self, cx: &mut Context<Self>) {
        if self.status == PlaybackState::Playing {
            self.audio.pause();
            self.status = PlaybackState::Paused;
            self.save_playback_state(cx);
            cx.notify();
        }
    }

    pub fn resume_playback(&mut self, cx: &mut Context<Self>) {
        match self.status {
            PlaybackState::Paused => {
                self.audio.resume();
                self.status = PlaybackState::Playing;
                cx.notify();
            }
            PlaybackState::Stopped | PlaybackState::Error => {
                if self.current.is_some() {
                    self.start_current_track(self.position_ms, cx);
                } else if !self.queue.is_empty() {
                    self.current = Some(Current {
                        queue_index: 0,
                        track_index: 0,
                    });
                    self.start_current_track(0, cx);
                }
            }
            _ => {}
        }
    }

    pub fn stop_playback(&mut self, cx: &mut Context<Self>) {
        // Removing a loading album must also invalidate its pending download.
        self.play_token += 1;
        self.analysis_token
            .store(self.play_token, Ordering::Release);
        self.pending_seek = None;
        self.stream_label = None;
        self.loading = None;
        self.streaming = false;
        self.preload = None;
        self.current_audio = None;
        self.audio.stop();
        self.status = PlaybackState::Stopped;
        self.position_ms = 0;
        self.save_playback_state(cx);
        cx.notify();
    }

    pub fn next_track(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.current else {
            if !self.queue.is_empty() {
                self.current = Some(Current {
                    queue_index: 0,
                    track_index: 0,
                });
                self.start_current_track(0, cx);
            }
            return;
        };
        let track_count = self
            .queue_album(current.queue_index)
            .map(|album| album.tracks.len())
            .unwrap_or(0);
        if current.track_index + 1 < track_count {
            self.current = Some(Current {
                queue_index: current.queue_index,
                track_index: current.track_index + 1,
            });
            self.follow_current_album();
            self.start_current_track(0, cx);
        } else if current.queue_index + 1 < self.queue.len() {
            self.current = Some(Current {
                queue_index: current.queue_index + 1,
                track_index: 0,
            });
            self.follow_current_album();
            self.start_current_track(0, cx);
        } else if self.repeat == RepeatMode::All && !self.queue.is_empty() {
            self.current = Some(Current {
                queue_index: 0,
                track_index: 0,
            });
            self.follow_current_album();
            self.start_current_track(0, cx);
        } else {
            self.toast_info("End of queue", cx);
        }
    }

    pub fn prev_track(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.current else {
            return;
        };
        // Previous always steps back to the previous track (across album
        // boundaries too); only at the very start of the queue does it restart
        // the current track from zero.
        if current.track_index > 0 {
            self.current = Some(Current {
                queue_index: current.queue_index,
                track_index: current.track_index - 1,
            });
            self.follow_current_album();
            self.start_current_track(0, cx);
        } else if current.queue_index > 0 {
            let previous_queue = current.queue_index - 1;
            let track_count = self
                .queue_album(previous_queue)
                .map(|album| album.tracks.len())
                .unwrap_or(0);
            if track_count > 0 {
                self.current = Some(Current {
                    queue_index: previous_queue,
                    track_index: track_count - 1,
                });
                self.follow_current_album();
                self.start_current_track(0, cx);
            } else {
                self.seek_to_ms(0, cx);
            }
        } else {
            self.seek_to_ms(0, cx);
        }
    }

    pub fn seek_to_ms(&mut self, target_ms: u64, cx: &mut Context<Self>) {
        self.pending_seek = None;
        let duration = if self.duration_ms > 0 {
            self.duration_ms
        } else {
            self.current_track_ref()
                .map(|(_, track, _, _)| track.duration as u64 * 1000)
                .unwrap_or(0)
        };
        let target = if duration > 0 {
            target_ms.min(duration)
        } else {
            target_ms
        };
        match self.status {
            PlaybackState::Loading => {
                self.pending_seek = Some((self.play_token, target, Instant::now()));
            }
            PlaybackState::Playing | PlaybackState::Paused => self.audio.seek(target),
            _ => {}
        }
        self.position_ms = target;
        self.save_playback_state(cx);
        cx.notify();
    }

    pub fn seek_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let duration = if self.duration_ms > 0 {
            self.duration_ms
        } else {
            self.current_track_ref()
                .map(|(_, track, _, _)| track.duration as u64 * 1000)
                .unwrap_or(0)
        };
        if duration == 0 {
            return;
        }
        let target = (fraction.clamp(0.0, 1.0) as f64 * duration as f64).round() as u64;
        if matches!(
            self.status,
            PlaybackState::Loading | PlaybackState::Playing | PlaybackState::Paused
        ) {
            self.pending_seek = Some((self.play_token, target, Instant::now()));
        }
        self.position_ms = target;
        cx.notify();
    }

    pub fn set_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        self.volume = volume.clamp(0.0, 1.0);
        self.audio.set_volume(self.volume);
        let now = Instant::now();
        self.volume_hud_until = Some(now + Duration::from_millis(1300));
        if self.volume_hud.target() < 0.5 || !self.volume_hud.is_animating(now) {
            self.volume_hud
                .animate_to(1.0, Duration::from_millis(170), now);
        }
        self.persistence
            .settings([("volume", Some(format!("{:.3}", self.volume)))]);
        cx.notify();
    }

    pub fn set_repeat(&mut self, mode: RepeatMode, cx: &mut Context<Self>) {
        self.repeat = mode;
        self.prepare_next(cx);
        self.persistence
            .settings([("repeat", Some(self.repeat.as_setting().into()))]);
        let label = match mode {
            RepeatMode::Off => "off",
            RepeatMode::All => "all",
            RepeatMode::One => "one",
        };
        self.toast_info(format!("Repeat: {label}"), cx);
    }

    pub fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        let next = match self.repeat {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        };
        self.repeat = next;
        self.prepare_next(cx);
        self.persistence
            .settings([("repeat", Some(self.repeat.as_setting().into()))]);
        cx.notify();
    }

    pub fn toggle_queue_shuffle(&mut self, cx: &mut Context<Self>) {
        let new_value = !self.queue_shuffle;
        self.set_queue_shuffle(new_value, cx);
    }

    pub fn set_queue_shuffle(&mut self, value: bool, cx: &mut Context<Self>) {
        let was = self.queue_shuffle;
        self.queue_shuffle = value;
        self.persistence
            .settings([("queue_shuffle", Some(value.to_string()))]);
        if value && !was {
            self.shuffle_upcoming(cx);
            self.toast_info("Shuffle: on (upcoming albums reordered)", cx);
        } else if !value && was {
            self.toast_info("Shuffle: off", cx);
        }
        cx.notify();
    }

    fn sort_library(&mut self, mode: LibrarySort, cx: &mut Context<Self>) {
        self.library_sort = mode;
        self.persistence
            .settings([("library_sort", Some(mode.name().into()))]);
        self.rebuild_order();
        self.rebuild_rows(cx);
        self.scroll.reset();
        self.selected_album = self.visible.first().map(|&i| self.library[i].id);
        self.toast_info(format!("Library: {}", mode.name()), cx);
        cx.notify();
    }

    // ------------------------------------------------------------- selection

    fn reveal_center_album(&mut self, album_id: i64) {
        if let Some(index) = self
            .visible
            .iter()
            .position(|&i| self.library[i].id == album_id)
        {
            self.scroll.reveal(index);
        }
    }

    pub fn select_and_reveal(&mut self, album_id: i64, cx: &mut Context<Self>) {
        if !self.by_id.contains_key(&album_id) {
            return;
        }
        self.selected_album = Some(album_id);
        self.reveal_center_album(album_id);
        cx.notify();
    }

    fn follow_album(&mut self, album_id: i64) {
        // Playback changes selection, not the user's browsing position.
        self.selected_album = Some(album_id);
    }

    fn follow_current_album(&mut self) {
        if let Some(album_id) = self.current_album_id() {
            self.follow_album(album_id);
        }
    }

    fn select_visible_at(&mut self, position: usize, cx: &mut Context<Self>) {
        if let Some(album_idx) = self.visible.get(position).copied() {
            let album_id = self.library[album_idx].id;
            self.select_and_reveal(album_id, cx);
        }
    }

    fn selected_position(&self) -> Option<usize> {
        let selected = self.selected_album?;
        self.visible
            .iter()
            .position(|index| self.library[*index].id == selected)
    }

    pub fn select_relative(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.visible.is_empty() {
            return;
        }
        let len = self.visible.len();
        let next = match (self.selected_position(), delta >= 0) {
            (Some(position), true) => (position + 1).min(len - 1),
            (Some(position), false) => position.saturating_sub(1),
            (None, true) => 0,
            (None, false) => len - 1,
        };
        self.select_visible_at(next, cx);
    }

    pub fn select_first(&mut self, cx: &mut Context<Self>) {
        self.select_visible_at(0, cx);
    }

    pub fn select_last(&mut self, cx: &mut Context<Self>) {
        if !self.visible.is_empty() {
            self.select_visible_at(self.visible.len() - 1, cx);
        }
    }

    pub fn play_selected(&mut self, cx: &mut Context<Self>) {
        let album_id = self
            .selected_album
            .or_else(|| self.visible.first().map(|index| self.library[*index].id));
        match album_id {
            Some(album_id) => self.play_album(album_id, 0, cx),
            None => self.toast_info("No album selected", cx),
        }
    }

    pub fn queue_selected(&mut self, cx: &mut Context<Self>) {
        match self.selected_album {
            Some(album_id) => self.queue_add_album(album_id, cx),
            None => self.toast_info("Select an album first (j/k or click)", cx),
        }
    }

    pub fn queue_selected_next(&mut self, cx: &mut Context<Self>) {
        match self.selected_album {
            Some(album_id) => self.queue_album_next(album_id, cx),
            None => self.toast_info("Select an album first (j/k or click)", cx),
        }
    }

    // -------------------------------------------------------------- searching

    fn find_album(&self, query: &str) -> Option<i64> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return None;
        }
        let mut best: Option<(i32, i64)> = None;
        for album in &self.library {
            let display = album.display_name().to_lowercase();
            let name = album.name.to_lowercase();
            let artist = album.artist.to_lowercase();
            let score = if name == q
                || display == q
                || album.remote_id.eq_ignore_ascii_case(query.trim())
            {
                120
            } else if display.starts_with(&q) || name.starts_with(&q) {
                100
            } else if display.contains(&q) || name.contains(&q) {
                85
            } else if artist == q {
                70
            } else if artist.contains(&q) {
                55
            } else if album.tracks.iter().any(|t| t.title.to_lowercase() == q) {
                60
            } else if album
                .tracks
                .iter()
                .any(|t| t.title.to_lowercase().contains(&q))
            {
                30
            } else {
                continue;
            };
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, album.id));
            }
        }
        best.map(|(_, id)| id)
    }

    fn resolve_album(&mut self, query: &str, cx: &mut Context<Self>) -> Option<i64> {
        match self.find_album(query) {
            Some(id) => Some(id),
            None => {
                self.toast_error(format!("No album matches “{query}”"), cx);
                None
            }
        }
    }

    fn set_search(&mut self, query: String, cx: &mut Context<Self>) {
        self.search = query;
        self.rebuild_rows(cx);
        // Every new filter starts at the top of the filtered cover mosaic.
        self.scroll.reset();
        if !self.search.trim().is_empty() {
            if let Some(first) = self.visible.first().map(|idx| self.library[*idx].id) {
                self.selected_album = Some(first);
            }
        } else if self.selected_album.is_none() {
            self.selected_album = self.visible.first().map(|idx| self.library[*idx].id);
        }
        cx.notify();
    }

    // -------------------------------------------------------------- commands

    fn submit_prompt(&mut self, prompt: LoginPrompt, input: String, cx: &mut Context<Self>) {
        match prompt {
            LoginPrompt::ServerUrl => match normalize_base_url(&input) {
                Ok(base) => self.command.prompt = Some(LoginPrompt::Username(base)),
                Err(e) => {
                    self.command.prompt = Some(LoginPrompt::ServerUrl);
                    self.toast_error(e.to_string(), cx);
                }
            },
            LoginPrompt::Username(base) if !input.trim().is_empty() => {
                self.command.prompt = Some(LoginPrompt::Password {
                    base,
                    username: input,
                });
            }
            LoginPrompt::Password { base, username } if !input.is_empty() => {
                let save_only = self.command.server_name.take();
                self.close_command(cx);
                if let Some(name) = save_only {
                    match self.db.upsert_server(&name, &base, &username, &input) {
                        Ok(_) => self.toast_success(format!("Saved server {name}"), cx),
                        Err(e) => self.toast_error(e.to_string(), cx),
                    }
                    return;
                }
                let name = self
                    .db
                    .servers()
                    .unwrap_or_default()
                    .into_iter()
                    .find(|server| {
                        normalize_base_url(&server.url).ok().as_deref() == Some(&base)
                            && server.username == username
                    })
                    .map(|server| server.name)
                    .unwrap_or_else(|| "default".to_owned());
                self.begin_connect(name, base, username, input, cx);
            }
            step => {
                self.command.prompt = Some(step);
                self.toast_error("Enter a value or press Esc to cancel", cx);
            }
        }
        cx.notify();
    }

    /// Both bars use the same single-line, end-of-text editor. Selection
    /// replaces the entire value on the next edit, not on modifier presses.
    fn edit_input(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let mods = stroke.modifiers;
        let command = self.command.open;
        if self.command.picker.is_some() && key == "backspace" && self.command.input.is_empty() {
            self.parent_directory(cx);
            return true;
        }
        let value = if command {
            &mut self.command.input
        } else {
            &mut self.search
        };
        let shortcut = mods.control || mods.platform;
        if shortcut && key.eq_ignore_ascii_case("a") {
            self.command.selected = !value.is_empty();
            cx.notify();
            return true;
        }
        let selected = self.command.selected;
        if shortcut && key.eq_ignore_ascii_case("v") {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                if selected {
                    value.clear();
                }
                value.extend(text.chars().filter(|ch| !ch.is_control()));
            }
        } else if mods.control && key.eq_ignore_ascii_case("u") {
            value.clear();
        } else if matches!(key, "backspace" | "delete") {
            if selected {
                value.clear();
            } else if key == "backspace" {
                value.pop();
            }
        } else if matches!(key, "left" | "right" | "home" | "end") {
            self.command.selected = false;
            cx.notify();
            return true;
        } else if !shortcut
            && !mods.alt
            && !matches!(key, "enter" | "escape" | "tab" | "up" | "down")
        {
            let text = if key == "space" {
                " "
            } else {
                stroke.key_char.as_deref().unwrap_or("")
            };
            if text.is_empty() || text.chars().any(char::is_control) {
                return false;
            }
            if selected {
                value.clear();
            }
            value.push_str(text);
        } else {
            return false;
        }
        self.command.selected = false;
        if command {
            if let Some(picker) = &mut self.command.picker {
                picker.filter(&self.command.input);
            }
            self.command.history_pos = None;
            cx.notify();
        } else {
            self.set_search(self.search.clone(), cx);
        }
        true
    }

    pub fn begin_search_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_command(cx);
        self.search_editing = true;
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn on_search_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if matches!(event.keystroke.key.as_str(), "escape" | "enter") {
            self.command.selected = false;
            self.search_editing = false;
            cx.notify();
        }
    }

    pub fn open_command(&mut self, initial: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search_editing = false;
        self.command.selected = false;
        self.command.prompt = None;
        self.command.picker = None;
        self.command.server_name = None;
        self.command.open = true;
        self.command.input = initial.to_string();
        self.command.history_pos = None;
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub fn close_command(&mut self, cx: &mut Context<Self>) {
        self.command.open = false;
        self.command.picker = None;
        self.command.server_name = None;
        self.command.prompt = None;
        self.command.selected = false;
        self.command.input.clear();
        self.command.history_pos = None;
        cx.notify();
    }

    fn on_command_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let modifiers = keystroke.modifiers;
        if modifiers.control && key.eq_ignore_ascii_case("c") {
            self.close_command(cx);
            return;
        }
        if let Some(picker) = &mut self.command.picker {
            match key {
                "escape" => self.close_command(cx),
                "up" => picker.move_by(-1),
                "down" | "tab" => picker.move_by(1),
                "enter" => self.choose_background(None, cx),
                _ => return,
            }
            cx.notify();
            return;
        }
        match key {
            "escape" => {
                self.close_command(cx);
            }
            "enter" => {
                let input = std::mem::take(&mut self.command.input);
                self.command.selected = false;
                if let Some(step) = self.command.prompt.take() {
                    self.submit_prompt(step, input, cx);
                    return;
                }
                self.command.open = false;
                self.command.history_pos = None;
                self.execute_command_line(&input, window, cx);
                cx.notify();
            }
            "tab" | "up" | "down" if self.command.prompt.is_some() => {}
            "tab" => {
                self.command.selected = false;
                if let Some(item) = commands::suggestions(&self.command.input)
                    .into_iter()
                    .next()
                {
                    self.command.input = item.fill;
                }
                cx.notify();
            }
            "up" => {
                self.command.selected = false;
                if !self.command.history.is_empty() {
                    let next = match self.command.history_pos {
                        None => self.command.history.len() - 1,
                        Some(0) => 0,
                        Some(index) => index - 1,
                    };
                    self.command.history_pos = Some(next);
                    self.command.input = self.command.history[next].clone();
                }
                cx.notify();
            }
            "down" => {
                self.command.selected = false;
                match self.command.history_pos {
                    Some(index) if index + 1 < self.command.history.len() => {
                        let next = index + 1;
                        self.command.history_pos = Some(next);
                        self.command.input = self.command.history[next].clone();
                    }
                    Some(_) => {
                        self.command.history_pos = None;
                        self.command.input.clear();
                    }
                    None => {}
                }
                cx.notify();
            }
            _ => {}
        }
    }

    pub fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let modifiers = keystroke.modifiers;

        if self.help_open {
            if key == "escape" || key == "enter" || key == "?" {
                self.help_open = false;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        if (self.command.open || self.search_editing) && self.edit_input(event, cx) {
            cx.stop_propagation();
            return;
        }
        if self.command.open {
            self.on_command_key(event, window, cx);
            cx.stop_propagation();
            return;
        }

        if self.search_editing {
            self.on_search_key(event, cx);
            cx.stop_propagation();
            return;
        }

        if modifiers.secondary() {
            match key.to_ascii_lowercase().as_str() {
                "q" => {
                    self.save_playback_state(cx);
                    cx.quit();
                }
                "l" => {
                    self.begin_search_edit(window, cx);
                }
                "o" => {
                    self.open_command("", window, cx);
                }
                "f" => {
                    self.begin_search_edit(window, cx);
                }
                "left" => {
                    self.prev_track(cx);
                }
                "right" => {
                    self.next_track(cx);
                }
                "up" => {
                    let volume = (self.volume + 0.05).min(1.0);
                    self.set_volume(volume, cx);
                }
                "down" => {
                    let volume = (self.volume - 0.05).max(0.0);
                    self.set_volume(volume, cx);
                }
                _ => {}
            }
            cx.stop_propagation();
            return;
        }

        if modifiers.alt {
            match key {
                "up" => {
                    if let Some(album_id) = self.selected_album {
                        if self.selected_position().is_some() {
                            self.queue_album_next(album_id, cx);
                        }
                    }
                }
                _ => {}
            }
            cx.stop_propagation();
            return;
        }

        if modifiers.shift {
            match key {
                "left" => {
                    self.seek_to_ms(self.position_ms.saturating_sub(5_000), cx);
                    cx.stop_propagation();
                    return;
                }
                "right" => {
                    self.seek_to_ms(self.position_ms + 5_000, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        let mut consumed = true;
        match key {
            "space" => {
                self.g_pending = false;
                self.toggle_playback(cx);
            }
            "enter" => {
                self.g_pending = false;
                self.play_selected(cx);
            }
            "escape" => {
                self.g_pending = false;
                if self.command.open {
                    self.close_command(cx);
                } else if !self.search.is_empty() {
                    self.set_search(String::new(), cx);
                } else {
                    self.selected_album = None;
                    cx.notify();
                }
            }
            "up" => {
                self.g_pending = false;
                self.select_relative(-1, cx);
            }
            "down" => {
                self.g_pending = false;
                self.select_relative(1, cx);
            }
            _ => {
                consumed = false;
            }
        }
        if consumed {
            cx.stop_propagation();
            return;
        }

        if let Some(text) = keystroke.key_char.as_deref() {
            match text {
                ":" => {
                    self.g_pending = false;
                    self.open_command("", window, cx);
                }
                "/" => {
                    self.g_pending = false;
                    self.begin_search_edit(window, cx);
                }
                "?" => {
                    self.g_pending = false;
                    self.help_open = true;
                    cx.notify();
                }
                "j" => {
                    self.g_pending = false;
                    self.select_relative(1, cx);
                }
                "k" => {
                    self.g_pending = false;
                    self.select_relative(-1, cx);
                }
                "g" => {
                    if self.g_pending {
                        self.g_pending = false;
                        self.select_first(cx);
                    } else {
                        self.g_pending = true;
                    }
                }
                "G" => {
                    self.g_pending = false;
                    self.select_last(cx);
                }
                "a" => {
                    self.g_pending = false;
                    self.queue_selected(cx);
                }
                "e" => {
                    self.g_pending = false;
                    self.queue_selected_next(cx);
                }
                "n" => {
                    self.g_pending = false;
                    self.next_track(cx);
                }
                "p" => {
                    self.g_pending = false;
                    self.prev_track(cx);
                }
                "+" | "=" => {
                    self.g_pending = false;
                    let volume = (self.volume + 0.05).min(1.0);
                    self.set_volume(volume, cx);
                }
                "-" => {
                    self.g_pending = false;
                    let volume = (self.volume - 0.05).max(0.0);
                    self.set_volume(volume, cx);
                }
                "s" => {
                    self.g_pending = false;
                    self.toggle_queue_shuffle(cx);
                }
                "r" => {
                    self.g_pending = false;
                    self.cycle_repeat(cx);
                }
                _ => {
                    self.g_pending = false;
                }
            }
        }
        cx.stop_propagation();
    }

    fn execute_command_line(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.command.history_pos.is_some() {
            self.command.history_pos = None;
        }
        match commands::parse(trimmed) {
            Ok(command) => {
                if command.record_in_history() {
                    self.push_history(trimmed);
                }
                if let Err(error) = self.execute_command(command, window, cx) {
                    self.toast_error(error, cx);
                }
            }
            Err(error) => {
                self.toast_error(error, cx);
            }
        }
    }

    fn execute_command(
        &mut self,
        command: ParsedCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match command {
            ParsedCommand::AlbumTop | ParsedCommand::AlbumBottom => {
                let album = if command == ParsedCommand::AlbumBottom {
                    self.scroll.jump_bottom();
                    self.visible.last()
                } else {
                    self.scroll.reset();
                    self.visible.first()
                };
                self.selected_album = album.map(|&i| self.library[i].id);
                cx.notify();
            }
            ParsedCommand::Connect { url } => {
                let base = normalize_base_url(&url).map_err(|e| e.to_string())?;
                self.open_command("", window, cx);
                self.command.prompt = Some(LoginPrompt::Username(base));
            }
            ParsedCommand::Servers => {
                let servers = self.db.servers().map_err(|e| e.to_string())?;
                if servers.is_empty() {
                    self.toast_info("No saved servers. Use :connect <url>", cx);
                } else {
                    let list = servers
                        .iter()
                        .map(|server| format!("{} ({})", server.name, server.url))
                        .collect::<Vec<_>>()
                        .join("  ·  ");
                    self.toast_info(format!("Servers: {list}"), cx);
                }
            }
            ParsedCommand::ServerUse { name } => {
                let server = self
                    .db
                    .server_by_name(&name)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("no saved server named {name:?}"))?;
                self.begin_use_server(server, cx);
            }
            ParsedCommand::ServerAdd { name } => {
                self.open_command("", window, cx);
                self.command.server_name = Some(name);
                self.command.prompt = Some(LoginPrompt::ServerUrl);
            }
            ParsedCommand::Background => {
                let home = dirs::home_dir().ok_or("Home directory unavailable")?;
                self.open_command("", window, cx);
                self.browse(home, cx);
            }
            ParsedCommand::CycleRepeat => self.cycle_repeat(cx),
            ParsedCommand::ServerRemove { name } => {
                let removed = self
                    .db
                    .servers()
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|server| server.name.eq_ignore_ascii_case(&name));
                let removed_active = removed.as_ref().is_some_and(|server| {
                    self.server
                        .as_ref()
                        .is_some_and(|active| active.id == server.id)
                });
                let existed = self.db.remove_server(&name).map_err(|e| e.to_string())?;
                if !existed {
                    return Err(format!("no saved server named {name:?}"));
                }
                if removed_active {
                    if let Ok(mut slot) = self.client.lock() {
                        *slot = None;
                    }
                    self.server = None;
                    self.library.clear();
                    self.by_id.clear();
                    self.order.clear();
                    self.visible.clear();
                    self.queue.clear();
                    self.current = None;
                    self.stop_playback(cx);
                    self.duration_ms = 0;
                    self.rebuild_rows(cx);
                    self.rebuild_queue_rows(cx);
                }
                self.toast_info(format!("Removed server {name}"), cx);
            }
            ParsedCommand::Disconnect => {
                self.db.set_active_server(None).map_err(|e| e.to_string())?;
                if let Ok(mut slot) = self.client.lock() {
                    *slot = None;
                }
                self.server = None;
                self.stop_playback(cx);
                self.toast_info("Disconnected — cached library stays available", cx);
            }
            ParsedCommand::Sync => {
                if self.server.is_none() {
                    return Err("No active server. Use :connect <url>".into());
                }
                self.start_sync(cx);
            }
            ParsedCommand::Next => self.next_track(cx),
            ParsedCommand::Prev => self.prev_track(cx),
            ParsedCommand::Pause => self.pause_playback(cx),
            ParsedCommand::Resume => self.resume_playback(cx),
            ParsedCommand::Volume { percent } => {
                self.set_volume(percent as f32 / 100.0, cx);
                self.toast_info(format!("Volume {percent}%"), cx);
            }
            ParsedCommand::Repeat { mode } => {
                let mode = match mode {
                    RepeatSetting::Off => RepeatMode::Off,
                    RepeatSetting::All => RepeatMode::All,
                    RepeatSetting::One => RepeatMode::One,
                };
                self.set_repeat(mode, cx);
            }
            ParsedCommand::Sort(mode) => self.sort_library(mode, cx),
            ParsedCommand::Shuffle { target, value } => match target {
                ShuffleTarget::Queue => {
                    let desired = value.unwrap_or(!self.queue_shuffle);
                    self.set_queue_shuffle(desired, cx);
                }
                ShuffleTarget::Library => {
                    let random = self.library_sort == LibrarySort::Random;
                    let desired = value.unwrap_or(!random);
                    if desired != random {
                        self.sort_library(
                            if desired {
                                LibrarySort::Random
                            } else {
                                LibrarySort::Title
                            },
                            cx,
                        );
                    } else {
                        self.toast_info(format!("Library: {}", self.library_sort.name()), cx);
                    }
                }
            },
            ParsedCommand::Reload => {
                self.reload_library_from_db(cx);
                self.check_new_albums(cx);
                if let Some(server) = &self.server {
                    let requester = cx.entity_id();
                    self.artwork.update(cx, |art, cx| {
                        art.scan_missing_covers(server.id, requester, cx)
                    });
                    self.toast_info(
                        format!(
                            "Reloaded {} albums; checking missing covers",
                            self.library.len()
                        ),
                        cx,
                    );
                } else {
                    self.toast_info("No active server", cx);
                }
            }
            ParsedCommand::Transcode(enabled) => {
                self.transcode = enabled;
                if let Ok(mut slot) = self.client.lock() {
                    if let Some(client) = slot.as_mut() {
                        client.transcode = enabled;
                    }
                }
                self.persistence
                    .settings([("transcode", Some(enabled.to_string()))]);
                self.prepare_next(cx);
                let mode = if enabled {
                    "Opus 128 kbps"
                } else {
                    "original audio"
                };
                self.toast_info(format!("Next track: {mode}"), cx);
            }
            ParsedCommand::Quit => {
                self.save_playback_state(cx);
                cx.quit();
            }
        }
        let _ = window;
        Ok(())
    }

    fn reload_library_from_db(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            self.library.clear();
            self.by_id.clear();
            self.rebuild_order();
            self.rebuild_rows(cx);
            self.rebuild_queue_rows(cx);
            return;
        };
        let previous_track = self
            .current_track_ref()
            .map(|(_, track, _, _)| track.remote_id.clone());
        let old_order = if self.library_sort == LibrarySort::Random {
            self.order
                .iter()
                .map(|&ix| self.library[ix].id)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let Ok(library) = self.db.load_library(server.id) else {
            return;
        };
        self.library = library;
        self.by_id = self
            .library
            .iter()
            .enumerate()
            .map(|(index, album)| (album.id, index))
            .collect();
        self.validate_queue(previous_track, cx);
        self.rebuild_order();
        // A background refresh should not reshuffle the view under the pointer.
        if !old_order.is_empty() {
            let positions: HashMap<_, _> = old_order
                .into_iter()
                .enumerate()
                .map(|(i, id)| (id, i))
                .collect();
            self.order.sort_by_key(|&ix| {
                positions
                    .get(&self.library[ix].id)
                    .copied()
                    .unwrap_or(usize::MAX)
            });
        }
        self.rebuild_rows(cx);
        self.refresh_queue_in_place(cx);
        self.artwork.update(cx, |art, cx| {
            art.warm_previews(&self.library, &self.order, cx)
        });
        if self.selected_album.is_none() {
            self.selected_album = self.visible.first().map(|idx| self.library[*idx].id);
        }
    }

    fn validate_queue(&mut self, previous_track: Option<String>, cx: &mut Context<Self>) {
        // Preserve the exact occurrence of duplicated albums and follow a
        // playing track even if the server changed the album's track order.
        let mut next = None;
        let mut changed = false;
        for (index, item) in std::mem::take(&mut self.queue).into_iter().enumerate() {
            let saved = item.saved();
            let Some(album) = self.album_by_id(item.album_id) else {
                changed = true;
                continue;
            };
            let Some(entry) = QueueItem::restore(saved, album) else {
                changed = true;
                continue;
            };
            let tracks = &entry.album(album).tracks;
            changed |= item.album(album).tracks.len() != tracks.len();
            if self.current.is_some_and(|c| c.queue_index == index) {
                next = tracks
                    .iter()
                    .position(|t| Some(&t.remote_id) == previous_track.as_ref())
                    .map(|track_index| Current {
                        queue_index: self.queue.len(),
                        track_index,
                    });
            }
            self.queue.push(entry);
        }
        if changed {
            self.save_queue();
        }
        if self.current != next {
            self.current = next;
            if next.is_none() {
                self.duration_ms = 0;
                self.stop_playback(cx);
            } else {
                self.save_playback_state(cx);
            }
        }
    }

    // ------------------------------------------------------- network / sync

    fn begin_connect(
        &mut self,
        name: String,
        base: String,
        username: String,
        password: String,
        cx: &mut Context<Self>,
    ) {
        if self.sync.is_some() {
            self.toast_error("A sync is already running", cx);
            return;
        }
        let client = match SubsonicClient::new(&base, &username, &password) {
            Ok(client) => client,
            Err(error) => {
                self.toast_error(error.to_string(), cx);
                return;
            }
        };
        self.toast_info(format!("Connecting to {base}…"), cx);
        let tokio = self.tokio.clone();
        let db = self.db.clone();
        let task = cx.spawn(async move |this, cx| {
            let ping = await_tokio(&tokio, {
                let client = client.clone();
                async move { client.ping().await }
            })
            .await;
            match ping {
                None => {
                    let _ = this.update(cx, |app, cx| {
                        app.toast_error("Connection was cancelled", cx);
                    });
                    return;
                }
                Some(Err(error)) => {
                    let _ = this.update(cx, |app, cx| {
                        app.toast_error(format!("Could not connect: {error}"), cx);
                    });
                    return;
                }
                Some(Ok(())) => {}
            }
            let db_save = db.clone();
            let save_name = name.clone();
            let save_base = base.clone();
            let save_user = username.clone();
            let save_pass = password.clone();
            let saved = cx
                .background_spawn(async move {
                    let server =
                        db_save.upsert_server(&save_name, &save_base, &save_user, &save_pass)?;
                    db_save.set_active_server(Some(server.id))?;
                    Ok::<_, anyhow::Error>(server)
                })
                .await;
            let _ = this.update(cx, |app, cx| match saved {
                Ok(server) => app.finish_connect(server, client.clone(), cx),
                Err(error) => app.toast_error(format!("Could not save server: {error}"), cx),
            });
        });
        task.detach();
    }

    fn begin_use_server(&mut self, server: Server, cx: &mut Context<Self>) {
        if self.sync.is_some() {
            self.toast_error("A sync is already running", cx);
            return;
        }
        let client = match SubsonicClient::new(&server.url, &server.username, &server.password) {
            Ok(client) => client,
            Err(error) => {
                self.toast_error(error.to_string(), cx);
                return;
            }
        };
        self.toast_info(format!("Connecting to {}…", server.name), cx);
        let tokio = self.tokio.clone();
        let task = cx.spawn(async move |this, cx| {
            let ping = await_tokio(&tokio, {
                let client = client.clone();
                async move { client.ping().await }
            })
            .await;
            match ping {
                None => {
                    let _ = this.update(cx, |app, cx| {
                        app.toast_error("Connection was cancelled", cx);
                    });
                }
                Some(Err(error)) => {
                    let _ = this.update(cx, |app, cx| {
                        app.toast_error(format!("Could not connect: {error}"), cx);
                    });
                }
                Some(Ok(())) => {
                    let _ = this.update(cx, |app, cx| {
                        let _ = app.db.set_active_server(Some(server.id));
                        app.finish_connect(server.clone(), client.clone(), cx);
                    });
                }
            }
        });
        task.detach();
    }

    fn finish_connect(
        &mut self,
        server: Server,
        mut client: SubsonicClient,
        cx: &mut Context<Self>,
    ) {
        client.transcode = self.transcode;
        if let Ok(mut slot) = self.client.lock() {
            *slot = Some(client);
        }
        self.server = Some(server.clone());
        let _ = self.db.set_active_server(Some(server.id));
        self.audio.stop();
        self.status = PlaybackState::Stopped;
        self.position_ms = 0;
        self.duration_ms = 0;
        self.play_token += 1;
        self.artwork.update(cx, |art, cx| art.clear(cx));
        self.load_from_db(cx);
        self.toast_success(format!("Connected to {} ({})", server.name, server.url), cx);
        self.start_sync(cx);
    }

    /// Compare remote IDs, not counts: an addition can coincide with a removal.
    fn check_new_albums(&mut self, cx: &mut Context<Self>) {
        if self.sync.is_some() {
            return;
        }
        let Some(server_id) = self.server.as_ref().map(|s| s.id) else {
            return;
        };
        let Some(client) = self.client.lock().ok().and_then(|slot| slot.clone()) else {
            return;
        };
        let known = self
            .library
            .iter()
            .map(|album| album.remote_id.clone())
            .collect();
        let db = self.db.clone();
        let runtime = self.tokio.clone();
        self.album_check = Some(cx.spawn(async move |this, cx| {
            let (mut tx, rx) = oneshot::channel();
            runtime.spawn(async move {
                tokio::select! {
                    _ = tx.closed() => (),
                    result = client.fetch_excluding(None, &known) => { let _ = tx.send(result); }
                }
            });
            let albums = match rx.await {
                Ok(Ok(albums)) if !albums.is_empty() => albums,
                Ok(Err(error)) => {
                    log::warn!("checking new albums: {error}");
                    return;
                }
                _ => return,
            };
            let count = albums.len();
            if let Err(error) = cx
                .background_spawn(async move { db.add_missing_albums(server_id, &albums) })
                .await
            {
                log::warn!("saving new albums: {error}");
                return;
            }
            let _ = this.update(cx, |app, cx| {
                if app.server.as_ref().map(|s| s.id) == Some(server_id) {
                    app.reload_library_from_db(cx);
                    app.toast_success(format!("Added {count} new albums"), cx);
                }
            });
        }));
    }

    pub fn start_sync(&mut self, cx: &mut Context<Self>) {
        self.sync_library(false, cx);
    }

    fn sync_library(&mut self, quiet: bool, cx: &mut Context<Self>) {
        self.album_check = None;
        let Some(server) = self.server.clone() else {
            self.toast_error("No active server", cx);
            return;
        };
        if self.sync.is_some() {
            return;
        }
        let Some(client) = self.client.lock().ok().and_then(|slot| slot.clone()) else {
            self.toast_error("No active server", cx);
            return;
        };
        self.sync = Some(SyncState {
            done: 0,
            total: 0,
            phase: "Starting",
        });
        if !quiet {
            self.toast(
                format!("Syncing {}…", server.name),
                ToastKind::Info,
                None,
                cx,
            );
        }
        let db = self.db.clone();
        let server_id = server.id;
        let server_name = server.name.clone();
        // Always enter the Tokio runtime through its handle: GPUI's foreground
        // executor is not a Tokio runtime context.
        let tokio = self.tokio.clone();
        let task = cx.spawn(async move |this, cx| {
            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel::<SyncProgress>();
            let (result_tx, mut result_rx) = oneshot::channel();
            let fetch_client = client.clone();
            tokio.spawn(async move {
                let result = fetch_client.fetch_library((!quiet).then_some(progress_tx)).await;
                let _ = result_tx.send(result);
            });
            // Don't redraw the library once per album while scrolling during a sync.
            let mut last_progress = None::<Instant>;
            let result = loop {
                tokio::select! {
                    Some(progress) = progress_rx.recv() => {
                        if progress.done < progress.total && last_progress.is_some_and(|last| {
                            last.elapsed() < Duration::from_millis(100)
                        }) {
                            continue;
                        }
                        last_progress = Some(Instant::now());
                        let _ = this.update(cx, |app, cx| {
                            if app.server.as_ref().map(|s| s.id) != Some(server_id) { return; }
                            if let Some(sync) = &mut app.sync {
                                sync.done = progress.done;
                                sync.total = progress.total;
                                sync.phase = progress.phase;
                            }
                            if progress.total > 0 {
                                app.toast = Some(Toast {
                                    text: format!("Syncing {} — {}/{} albums", server_name, progress.done, progress.total),
                                    kind: ToastKind::Info,
                                    expires: None,
                                });
                                cx.notify();
                            }
                        });
                    }
                    res = &mut result_rx => {
                        break match res {
                            Ok(result) => result,
                            Err(_) => Err(anyhow::anyhow!("sync task was cancelled")),
                        };
                    }
                }
            };
            let finish = match result {
                Ok(albums) => {
                    let count = albums.len();
                    let db_write = db.clone();
                    match cx
                        .background_spawn(async move { db_write.sync_library(server_id, &albums) })
                        .await
                    {
                        Ok(()) => Ok(count),
                        Err(error) => Err(error.to_string()),
                    }
                }
                Err(error) => Err(error.to_string()),
            };
            let _ = this.update(cx, |app, cx| {
                app.finish_sync(server_id, server_name, finish, quiet, cx);
            });
        });
        task.detach();
    }

    fn finish_sync(
        &mut self,
        server_id: i64,
        server_name: String,
        result: Result<usize, String>,
        quiet: bool,
        cx: &mut Context<Self>,
    ) {
        if self.server.as_ref().map(|server| server.id) != Some(server_id) {
            return;
        }
        self.sync = None;
        match result {
            Ok(_count) => {
                self.reload_library_from_db(cx);
                if self.selected_album.is_none() {
                    self.selected_album = self.visible.first().map(|idx| self.library[*idx].id);
                }
                if !quiet {
                    let albums = self.library.len();
                    let tracks: usize = self.library.iter().map(|album| album.tracks.len()).sum();
                    self.toast_success(
                        format!("Synced {server_name}: {albums} albums, {tracks} tracks"),
                        cx,
                    );
                }
            }
            Err(error) => {
                self.toast_error(format!("Sync failed: {error}"), cx);
            }
        }
        cx.notify();
    }

    // ----------------------------------------------------------- click hooks

    pub fn on_album_clicked(&mut self, album_id: i64, click_count: usize, cx: &mut Context<Self>) {
        // The mosaic shows the whole collection; if a filter is hiding this
        // album from the centre list, clear it so we can forward to the album.
        let hidden_by_filter = !self.search.is_empty()
            && !self
                .visible
                .iter()
                .any(|index| self.library[*index].id == album_id);
        if hidden_by_filter {
            self.set_search(String::new(), cx);
        }
        if click_count >= 2 {
            self.play_album(album_id, 0, cx);
        } else {
            self.select_and_reveal(album_id, cx);
        }
    }

    pub fn on_track_clicked(&mut self, album_id: i64, track_index: usize, cx: &mut Context<Self>) {
        self.play_album(album_id, track_index, cx);
    }

    pub fn on_queue_track_clicked(
        &mut self,
        queue_index: usize,
        track_index: usize,
        cx: &mut Context<Self>,
    ) {
        self.play_queue_entry(queue_index, track_index, cx);
    }

    pub fn on_waveform_click(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if self.current.is_some() {
            self.seek_fraction(fraction, cx);
        }
    }

    pub fn on_key_button(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_key_down(event, window, cx);
    }

    pub fn close_window(&mut self, cx: &mut Context<Self>) {
        self.save_playback_state(cx);
        cx.quit();
    }

    pub fn on_mouse_down_root(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_editing {
            self.search_editing = false;
            cx.notify();
        }
        window.focus(&self.focus_handle);
    }

    fn apply_seek_from_x(&mut self, x: f32, cx: &mut Context<Self>) {
        if self.seek_slider_w <= 0.0 || self.current.is_none() {
            return;
        }
        let fraction = ((x - self.seek_slider_x) / self.seek_slider_w).clamp(0.0, 1.0);
        self.seek_fraction(fraction, cx);
    }

    pub fn on_seek_mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dragging_seek = true;
        self.apply_seek_from_x(f32::from(event.position.x), cx);
        cx.stop_propagation();
    }

    pub fn on_splitter_mouse_down(
        &mut self,
        which: DragSplit,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let width = f32::from(window.viewport_size().width);
        let (left, center, _) = layout_widths(width, self.left_frac, self.center_frac);
        self.drag_split = Some(SplitDrag {
            which,
            press_x: f32::from(event.position.x),
            start_width: match which {
                DragSplit::Left => left,
                DragSplit::Right => center,
            },
            moved: false,
        });
        cx.stop_propagation();
    }

    pub fn on_mouse_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.finish_drag(cx);
            return;
        }
        let x = f32::from(event.position.x);
        if self.dragging_seek {
            self.apply_seek_from_x(x, cx);
            cx.stop_propagation();
        } else if let Some(drag) = &mut self.drag_split {
            cx.stop_propagation();
            let Some(new_width) = drag.width_at(x) else {
                return;
            };
            let width = f32::from(window.viewport_size().width);
            let usable = (width - 2.0 * SPLITTER_WIDTH).max(120.0);
            let (left, center, _) = layout_widths(width, self.left_frac, self.center_frac);
            let (left, center, _) = match drag.which {
                DragSplit::Left => layout_widths(width, new_width / usable, center / usable),
                DragSplit::Right => layout_widths(width, left / usable, new_width / usable),
            };
            self.left_frac = left / usable;
            self.center_frac = center / usable;
            cx.notify();
        }
    }

    pub fn finish_drag(&mut self, cx: &mut Context<Self>) {
        let resized = self.drag_split.take().is_some_and(|drag| drag.moved);
        if resized {
            self.save_playback_state(cx);
        }
        if self.dragging_seek || resized {
            self.dragging_seek = false;
            cx.notify();
        }
    }
}

async fn await_tokio<T: Send + 'static>(
    handle: &tokio::runtime::Handle,
    future: impl std::future::Future<Output = T> + Send + 'static,
) -> Option<T> {
    let (tx, rx) = oneshot::channel();
    handle.spawn(async move {
        let result = future.await;
        let _ = tx.send(result);
    });
    rx.await.ok()
}

/// Indirection so `Render` can live in `views.rs`; keeps this module focused
/// on state.
impl SuzApp {
    pub fn album_matches_search(album: &Album, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        album.name.to_lowercase().contains(query)
            || album.artist.to_lowercase().contains(query)
            || album
                .tracks
                .iter()
                .any(|track| track.title.to_lowercase().contains(query))
    }
}

// silence unused-import lints for items used only by the renderer
#[allow(unused_imports)]
use gpui::prelude::*;
#[allow(unused_imports)]
use gpui::{div, rgb};
#[allow(dead_code)]
fn _assert_mouse_button(_: MouseButton) {}

#[cfg(test)]
#[test]
fn divider_clicks_preserve_width_and_drags_follow_the_press_offset() {
    let mut drag = SplitDrag {
        which: DragSplit::Right,
        press_x: 903.,
        start_width: 500.,
        moved: false,
    };
    assert_eq!(drag.width_at(903.), None);
    assert_eq!(drag.width_at(900.), None);
    assert_eq!(drag.width_at(953.), Some(550.));
    assert_eq!(drag.width_at(903.), Some(500.));
}

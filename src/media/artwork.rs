//! Cover art store: memory -> SQLite -> server.
//!
//! Requests are deduplicated per (server, cover id). A rendered cover is
//! fetched at most once, cached as a BLOB in SQLite and decoded off the UI
//! thread into a GPUI `RenderImage`. Views that asked while an image was in
//! flight are notified when it lands.

use hashbrown::{Equivalent, HashMap};
use std::borrow::Cow;
use std::hash::RandomState;
use std::sync::{Arc, Mutex};

use gpui::{App, AppContext as _, Context, EntityId, RenderImage, Subscription, Task};
use image::imageops::FilterType;
use tokio::sync::Semaphore;

use crate::db::Db;
use crate::subsonic::SubsonicClient;

pub type SharedClient = Arc<Mutex<Option<SubsonicClient>>>;

pub(crate) const MEMORY_CAPACITY: usize = 72;
const MAX_CONCURRENT_FETCHES: usize = 6;
// A whole screen of covers can change between frames during a fling. Keep
// tiny stand-ins independent of the full thumbnail cache (1.5 MiB max).
const PREVIEW_EDGE: u32 = 32;
const PREVIEW_LIMIT: usize = 384;
const WARM_LIMIT: usize = 160;
const PREVIEW_BATCH: usize = 16;
// 72 BGRA thumbnails at 160px use at most 7.04 MiB before GPU upload.
const DECODE_EDGE: u32 = 160;
const FETCH_SIZE: u32 = DECODE_EDGE;
// One 1080px BGRA image uses at most 4.45 MiB before GPU upload.
const PLAYER_EDGE: u32 = 1080;
const EMBEDDED_PREFIX: &str = "@embedded-metadata/";

fn metadata_cover_id(album_id: &str) -> String {
    format!("{EMBEDDED_PREFIX}{album_id}")
}
fn is_metadata_cover(cover_id: &str) -> bool {
    cover_id.starts_with(EMBEDDED_PREFIX)
}
fn cover_key(
    server_id: i64,
    cover_id: Option<&str>,
    album_id: &str,
    track_id: Option<&str>,
) -> Option<ArtKey> {
    let cover_id = cover_id.map(str::trim).filter(|id| !id.is_empty());
    let id = match cover_id {
        Some(id) => id.to_owned(),
        None if track_id.is_some_and(|id| !id.trim().is_empty()) => metadata_cover_id(album_id),
        None => return None,
    };
    Some(ArtKey {
        server_id,
        cover_id: id,
    })
}

fn lookup_id<'a>(
    cover_id: Option<&'a str>,
    album_id: &'a str,
    track_id: Option<&str>,
) -> Option<Cow<'a, str>> {
    if let Some(id) = cover_id.map(str::trim).filter(|id| !id.is_empty()) {
        return Some(Cow::Borrowed(id));
    }
    if track_id.is_some_and(|id| !id.trim().is_empty()) {
        return Some(Cow::Owned(metadata_cover_id(album_id)));
    }
    None
}

enum PlayerArt {
    Loading { _task: Task<()> },
    Ready(Arc<RenderImage>),
    Failed(std::time::Instant),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ArtKey {
    pub server_id: i64,
    pub cover_id: String,
}

// Same field order and hash as ArtKey, without allocating on a cache hit.
#[derive(Hash)]
struct CoverRef<'a>(i64, &'a str);

impl Equivalent<ArtKey> for CoverRef<'_> {
    fn equivalent(&self, key: &ArtKey) -> bool {
        self.0 == key.server_id && self.1 == key.cover_id
    }
}

enum Slot {
    Loading {
        waiters: Vec<EntityId>,
        promote: Option<tokio::sync::oneshot::Sender<()>>,
        last_frame: u64,
        _task: Task<()>,
    },
    Ready {
        image: Arc<RenderImage>,
        last_used: u64,
    },
    Failed(std::time::Instant),
}

pub struct ArtworkStore {
    db: Db,
    tokio: tokio::runtime::Handle,
    client: SharedClient,
    slots: HashMap<ArtKey, Slot, RandomState>,
    player: Option<(ArtKey, PlayerArt)>,
    previews: HashMap<ArtKey, Arc<RenderImage>, RandomState>,
    // A tiny preview can otherwise keep a whole GPU atlas page alive long
    // after every full-size tile on the page has been evicted.
    painted_previews: HashMap<usize, (u64, Arc<RenderImage>), RandomState>,
    preview_task: Option<Task<()>>,
    metadata_scan: Option<Task<()>>,
    ready: usize,
    capacity: usize,
    clock: u64,
    frame: u64,
    permits: Arc<Semaphore>,
    prefetch_permits: Arc<Semaphore>,
    decoders: Arc<Semaphore>,
    metadata_permits: Arc<Semaphore>,
    _release: Subscription,
}

impl ArtworkStore {
    pub fn new(
        db: Db,
        tokio: tokio::runtime::Handle,
        client: SharedClient,
        cx: &mut Context<Self>,
    ) -> Self {
        let release = cx.on_release(|this: &mut Self, cx: &mut App| {
            this.clear_player(cx);
            this.clear_previews(cx);
            for (_, slot) in this.slots.drain() {
                if let Slot::Ready { image, .. } = slot {
                    cx.drop_image(image, None);
                }
            }
        });
        Self {
            db,
            tokio,
            client,
            slots: HashMap::default(),
            player: None,
            previews: HashMap::default(),
            painted_previews: HashMap::default(),
            preview_task: None,
            metadata_scan: None,
            ready: 0,
            capacity: MEMORY_CAPACITY,
            clock: 0,
            frame: 0,
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_FETCHES)),
            prefetch_permits: Arc::new(Semaphore::new(2)),
            decoders: Arc::new(Semaphore::new(4)),
            // Downloading a track for its embedded artwork is deliberately serialized.
            metadata_permits: Arc::new(Semaphore::new(1)),
            _release: release,
        }
    }

    /// Forget all decoded images (used when switching servers).
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.metadata_scan = None;
        self.clear_player(cx);
        self.clear_previews(cx);
        let old = std::mem::take(&mut self.slots);
        self.ready = 0;
        for (_, slot) in old {
            if let Slot::Ready { image, .. } = slot {
                cx.drop_image(image, None);
            }
        }
        cx.notify();
    }

    pub fn scan_missing_covers(
        &mut self,
        server_id: i64,
        requester: EntityId,
        cx: &mut Context<Self>,
    ) {
        let db = self.db.clone();
        let runtime = self.tokio.clone();
        let client = self.client.clone();
        let permits = self.metadata_permits.clone();
        self.metadata_scan = Some(cx.spawn(async move |this, cx| {
            let query = db.clone();
            let candidates = match cx
                .background_spawn(
                    async move { query.missing_cover_tracks(server_id, EMBEDDED_PREFIX) },
                )
                .await
            {
                Ok(rows) => rows,
                Err(error) => {
                    log::warn!("could not scan for missing covers: {error}");
                    return;
                }
            };
            let mut found = std::collections::HashSet::new();
            for (cover_id, track) in candidates {
                if found.contains(&cover_id) {
                    continue;
                }
                let key = ArtKey {
                    server_id,
                    cover_id,
                };
                // Recheck SQLite under the shared permit in case playback filled the gap.
                if fetch_embedded_cover(
                    &runtime, &db, &client, server_id, &key, &track, &permits, true,
                )
                .await
                .is_err()
                {
                    continue;
                }
                if this
                    .update(cx, |store, cx| {
                        if matches!(
                            store.slots.get(&key),
                            Some(Slot::Failed(_) | Slot::Loading { .. })
                        ) {
                            store.slots.remove(&key);
                            App::notify(cx, requester);
                        }
                    })
                    .is_err()
                {
                    break;
                }
                found.insert(key.cover_id);
            }
        }));
    }

    fn clear_previews(&mut self, cx: &mut App) {
        self.preview_task = None;
        self.previews.clear();
        for (_, (_, image)) in self.painted_previews.drain() {
            cx.drop_image(image, None);
        }
    }

    /// One sequential worker warms only locally cached art. Never issue a
    /// server request or keep compressed bytes for a whole batch in memory.
    pub fn warm_previews(
        &mut self,
        library: &[crate::model::Album],
        order: &[usize],
        cx: &mut Context<Self>,
    ) {
        self.preview_task = None;
        // Warm a few screens, not the entire budget. Fill the rest from
        // thumbnails decoded for browsing, without a second disk read.
        let keys: Vec<_> = order
            .iter()
            .take(WARM_LIMIT)
            .filter_map(|&idx| {
                let album = &library[idx];
                let track = album.tracks.first().map(|track| track.remote_id.as_str());
                let id = lookup_id(album.cover_id.as_deref(), &album.remote_id, track)?;
                let key = CoverRef(album.server_id, &id);
                if self.previews.contains_key(&key) || self.slots.contains_key(&key) {
                    return None;
                }
                Some(ArtKey {
                    server_id: album.server_id,
                    cover_id: id.into_owned(),
                })
            })
            .take(PREVIEW_LIMIT.saturating_sub(self.previews.len()))
            .collect();
        if keys.is_empty() {
            return;
        }
        let db = self.db.clone();
        let runtime = self.tokio.clone();
        self.preview_task = Some(cx.spawn(async move |this, cx| {
            let mut keys = keys.into_iter();
            while keys.len() > 0 {
                let batch: Vec<_> = keys.by_ref().take(PREVIEW_BATCH).collect();
                let db = db.clone();
                let Ok(images) = runtime
                    .spawn_blocking(move || {
                        batch
                            .into_iter()
                            .filter_map(|key| {
                                let bytes =
                                    db.load_cover_art(key.server_id, &key.cover_id).ok()??;
                                let image = decode_image(&bytes, PREVIEW_EDGE).ok()?;
                                Some((key, image))
                            })
                            .collect::<Vec<_>>()
                    })
                    .await
                else {
                    break;
                };
                if this
                    .update(cx, |store, _| {
                        for (key, image) in images {
                            if store.previews.len() >= PREVIEW_LIMIT {
                                break;
                            }
                            store.previews.entry(key).or_insert(image);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    /// Dropping a stale GPUI task also withdraws its queued network permit.
    /// Allow a frame of grace for late-rendered queue rows.
    pub fn begin_frame(
        &mut self,
        viewport: usize,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        // A tall mosaic must not evict its own visible covers on every repaint.
        self.capacity = MEMORY_CAPACITY.max(viewport + 16);
        self.evict(cx, Some(window));
        self.frame += 1;
        let frame = self.frame;
        self.painted_previews.retain(|_, (last, image)| {
            if frame - *last <= 2 {
                return true;
            }
            // Keep the CPU copy for a reversal, but release its atlas entry.
            let _ = window.drop_image(image.clone());
            false
        });
        self.slots.retain(|_, slot| match slot {
            Slot::Loading { last_frame, .. } => frame - *last_frame <= 2,
            _ => true,
        });
    }

    fn clear_player(&mut self, cx: &mut App) {
        // Dropping a Loading task closes the receiver and cancels its fetch.
        if let Some((_, PlayerArt::Ready(image))) = self.player.take() {
            cx.drop_image(image, None);
        }
    }

    /// Keep the player independent from the thumbnail LRU and SQLite blobs.
    /// Changing tracks on the same album reuses the texture and in-flight work.
    pub fn player_cover(
        &mut self,
        cover: Option<(i64, Option<&str>, &str, Option<&str>)>,
        requester: EntityId,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let Some((server_id, cover_id, album_id, track_id)) = cover else {
            self.clear_player(cx);
            return None;
        };
        let Some(key) = cover_key(server_id, cover_id, album_id, track_id) else {
            self.clear_player(cx);
            return None;
        };
        let mut load = true;
        if let Some((active, state)) = &self.player {
            if active == &key {
                match state {
                    PlayerArt::Ready(image) => return Some(image.clone()),
                    PlayerArt::Loading { .. } => load = false,
                    PlayerArt::Failed(at) => load = at.elapsed().as_secs() >= 60,
                }
            }
        }
        if load {
            self.clear_player(cx);
            let direct = !is_metadata_cover(&key.cover_id);
            let track = track_id.map(str::to_owned);
            let task = self.load_player(key.clone(), direct, track, requester, cx);
            self.player = Some((key, PlayerArt::Loading { _task: task }));
        }
        self.get(server_id, cover_id, album_id, track_id, requester, cx)
    }

    fn load_player(
        &self,
        key: ArtKey,
        direct: bool,
        track_id: Option<String>,
        requester: EntityId,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let client_slot = self.client.clone();
        let runtime = self.tokio.clone();
        let db = self.db.clone();
        let metadata_permits = self.metadata_permits.clone();
        let decoders = self.decoders.clone();
        cx.spawn(async move |this, cx| {
            let fetched = if direct {
                let client = client_slot.lock().ok().and_then(|slot| slot.clone());
                if let Some(client) = client {
                    let (mut tx, rx) = tokio::sync::oneshot::channel();
                    let id = key.cover_id.clone();
                    runtime.spawn(async move {
                        tokio::select! {
                            _ = tx.closed() => (),
                            result = client.cover_art(&id, PLAYER_EDGE) => { let _ = tx.send(result); }
                        }
                    });
                    match rx.await {
                        Ok(Ok(bytes)) => Ok(bytes),
                        Ok(Err(error)) => Err(error.to_string()),
                        Err(_) => return,
                    }
                } else {
                    Err("not connected to a server".to_owned())
                }
            } else {
                Err("no server artwork id".to_owned())
            };
            let decoded = async {
                let from_server = fetched.is_ok();
                let bytes = match fetched {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        let track_id = track_id?;
                        fetch_embedded_cover(
                            &runtime, &db, &client_slot, key.server_id, &key, &track_id,
                            &metadata_permits, true,
                        ).await.map_err(|fallback| format!("{error}; {fallback}")).ok()?
                    }
                };
                let permit = decoders.clone().acquire_owned().await.ok()?;
                let cache_key = key.clone();
                cx.background_spawn(async move {
                    let _permit = permit;
                    let image = decode_image(&bytes, PLAYER_EDGE).ok()?;
                    let thumbnail = scaled_cover(&image, DECODE_EDGE);
                    if from_server {
                        // Keep the validated player result across LRU eviction and restarts.
                        runtime.spawn_blocking(move || {
                            if let Err(error) = db.save_cover_art(cache_key.server_id, &cache_key.cover_id, &bytes) {
                                log::warn!("could not cache player artwork: {error}");
                            }
                        });
                    }
                    Some((image, thumbnail))
                }).await
            };
            let decoded = decoded.await;
            let _ = this.update(cx, |store, cx| {
                let Some((active, state)) = &mut store.player else { return };
                if *active != key { return; }
                if let Some((image, thumbnail)) = decoded {
                    *state = PlayerArt::Ready(image);
                    // A successful thumbnail response can still be a placeholder.
                    // Prefer the player's artwork even over an already-ready tile.
                    if let Some(thumbnail) = thumbnail {
                        store.previews.remove(&key);
                        store.finish(key, Ok(thumbnail), cx);
                    }
                } else {
                    *state = PlayerArt::Failed(std::time::Instant::now());
                }
                App::notify(cx, requester);
            });
        })
    }

    fn preview(&mut self, key: &CoverRef<'_>) -> Option<Arc<RenderImage>> {
        let image = self.previews.get(key)?;
        // GPUI 0.2.2's Metal atlas may keep a removed key until the whole
        // texture is freed. Never paint or release that key again. Keep the
        // cached pixels separate and give each residency a fresh image ID.
        let entry = self.painted_previews.entry(image.id.0);
        let (last, painted) = match entry {
            hashbrown::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            hashbrown::hash_map::Entry::Vacant(entry) => {
                entry.insert((self.frame, fresh_preview(image)?))
            }
        };
        *last = self.frame;
        Some(painted.clone())
    }

    /// Passing tiles may reuse a preview until the scroll settles.
    pub fn tile(
        &mut self,
        album: &crate::model::Album,
        passing: bool,
        requester: EntityId,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let track = album.tracks.first().map(|t| t.remote_id.as_str());
        let id = lookup_id(album.cover_id.as_deref(), &album.remote_id, track)?;
        let key = CoverRef(album.server_id, &id);
        // Never replace a sharp image with a preview or interrupt an active
        // fetch. The settling frame upgrades every tile still on screen.
        if passing && !self.slots.contains_key(&key) {
            if let Some(preview) = self.preview(&key) {
                return Some(preview);
            }
        }
        self.request(album.server_id, &id, track, Some(requester), cx)
            .or_else(|| self.preview(&key))
    }

    pub fn get(
        &mut self,
        server_id: i64,
        cover_id: Option<&str>,
        album_id: &str,
        track_id: Option<&str>,
        requester: EntityId,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        // Always start the sharp request. The preview is only used until it
        // finishes, so a cache hit never suppresses the final repaint.
        let id = lookup_id(cover_id, album_id, track_id)?;
        self.request(server_id, &id, track_id, Some(requester), cx)
            .or_else(|| self.preview(&CoverRef(server_id, &id)))
    }

    /// Warm the cache without scheduling a redraw for offscreen artwork.
    pub fn prefetch(
        &mut self,
        server_id: i64,
        cover_id: Option<&str>,
        album_id: &str,
        track_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = lookup_id(cover_id, album_id, track_id) else {
            return;
        };
        let _ = self.request(server_id, &id, track_id, None, cx);
    }

    fn request(
        &mut self,
        server_id: i64,
        cover_id: &str,
        track_id: Option<&str>,
        requester: Option<EntityId>,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        self.clock += 1;
        let now = self.clock;
        if let Some(slot) = self.slots.get_mut(&CoverRef(server_id, cover_id)) {
            match slot {
                Slot::Ready {
                    image, last_used, ..
                } => {
                    *last_used = now;
                    return requester.map(|_| image.clone());
                }
                Slot::Loading {
                    waiters,
                    last_frame,
                    promote,
                    ..
                } => {
                    *last_frame = self.frame;
                    if let Some(view) = requester.filter(|view| !waiters.contains(view)) {
                        if let Some(tx) = promote.take() {
                            let _ = tx.send(());
                        }
                        waiters.push(view);
                    }
                    return None;
                }
                Slot::Failed(at) if at.elapsed().as_secs() < 15 => return None,
                Slot::Failed(_) => {}
            }
        }
        let key = ArtKey {
            server_id,
            cover_id: cover_id.to_owned(),
        };
        let (promote, promoted) = if requester.is_none() {
            let (tx, rx) = tokio::sync::oneshot::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let track = track_id.map(str::to_owned);
        let task = self.load(key.clone(), promoted, track, cx);
        self.slots.insert(
            key,
            Slot::Loading {
                waiters: requester.into_iter().collect(),
                promote,
                last_frame: self.frame,
                _task: task,
            },
        );
        None
    }

    fn load(
        &self,
        key: ArtKey,
        promoted: Option<tokio::sync::oneshot::Receiver<()>>,
        track_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let db = self.db.clone();
        let client_slot = self.client.clone();
        let permits = self.permits.clone();
        let prefetch_permits = self.prefetch_permits.clone();
        let decoders = self.decoders.clone();
        let metadata_permits = self.metadata_permits.clone();
        let tokio = self.tokio.clone();
        let direct = !is_metadata_cover(&key.cover_id);
        let want_preview = self.previews.len() < PREVIEW_LIMIT && !self.previews.contains_key(&key);
        cx.spawn(async move |this, cx| {
            let db_cached = db.clone();
            let key_cached = key.clone();
            // Wait before reading any image bytes. Dropping a stale task removes
            // it from this queue, and an active decode owns its permit until done.
            let Ok(permit) = decoders.clone().acquire_owned().await else { return };
            let cached = cx
                .background_spawn(async move {
                    let _permit = permit;
                    db_cached
                        .load_cover_art(key_cached.server_id, &key_cached.cover_id)
                        .ok()
                        .flatten()
                        .map(|bytes| decode_thumbnail(&bytes, want_preview))
                })
                .await;

            let mut preview = None;
            let result = match cached {
                Some((Ok(decoded), small)) => {
                    preview = small;
                    Ok(decoded)
                }
                // A corrupt disk entry should be replaced, not cached as a failure.
                Some((Err(_), _)) | None => {
                    let network_result = if direct {
                        // Speculation can occupy at most two network slots. If a
                        // cover becomes visible, promote the existing request in place.
                        let _prefetch = if let Some(promoted) = promoted {
                            tokio::select! {
                                biased;
                                _ = promoted => None,
                                permit = prefetch_permits.acquire_owned() => permit.ok(),
                            }
                        } else {
                            None
                        };
                        let Ok(permit) = permits.acquire_owned().await else { return };
                        let (mut tx, rx) = tokio::sync::oneshot::channel();
                        let key_fetch = key.clone();
                        let db_fetch = db.clone();
                        let client_slot = client_slot.clone();
                        tokio.spawn(async move {
                            let client = client_slot
                                .lock()
                                .ok()
                                .and_then(|guard| guard.clone());
                            let result = match client {
                                Some(client) => tokio::select! {
                                    _ = tx.closed() => return,
                                    result = client.cover_art(&key_fetch.cover_id, FETCH_SIZE) => result,
                                },
                                None => Err(anyhow::anyhow!("not connected to a server")),
                            };
                            // Start decoding immediately; don't block a network worker on SQLite.
                            let _ = tx.send(result.as_ref().cloned().map_err(|e| e.to_string()));
                            if let Ok(bytes) = result {
                                tokio::task::spawn_blocking(move || {
                                    let _permit = permit;
                                    if let Err(error) = db_fetch.save_cover_art(
                                        key_fetch.server_id, &key_fetch.cover_id, &bytes,
                                    ) {
                                        log::warn!("could not cache cover art: {error}");
                                    }
                                });
                            }
                        });
                        match rx.await {
                            Ok(Ok(bytes)) => {
                                let Ok(permit) = decoders.clone().acquire_owned().await else { return };
                                let (result, small) = cx.background_spawn(async move {
                                    let _permit = permit;
                                    decode_thumbnail(&bytes, want_preview)
                                }).await;
                                preview = small;
                                result
                            }
                            Ok(Err(error)) => Err(error),
                            Err(_) => return,
                        }
                    } else {
                        Err("no server artwork id".to_owned())
                    };

                    if network_result.is_ok() {
                        network_result
                    } else if let Some(track_id) = track_id {
                        // Navidrome has no artwork (or could not serve it):
                        // use the front cover embedded in the first track's tags.
                        match fetch_embedded_cover(
                            &tokio, &db, &client_slot, key.server_id, &key, &track_id,
                            &metadata_permits, false,
                        ).await {
                            Ok(bytes) => {
                                let Ok(permit) = decoders.clone().acquire_owned().await else { return };
                                let (result, small) = cx.background_spawn(async move {
                                    let _permit = permit;
                                    decode_thumbnail(&bytes, want_preview)
                                }).await;
                                preview = small;
                                result
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        network_result
                    }
                }
            };

            this.update(cx, |this, cx| {
                if let Some(image) = preview {
                    if this.previews.len() < PREVIEW_LIMIT {
                        this.previews.entry(key.clone()).or_insert(image);
                    }
                }
                this.finish(key, result, cx);
            }).ok();
        })
    }

    fn finish(
        &mut self,
        key: ArtKey,
        result: Result<Arc<RenderImage>, String>,
        cx: &mut Context<Self>,
    ) {
        let slot = match result {
            Ok(image) => {
                self.ready += 1;
                Slot::Ready {
                    image,
                    last_used: self.clock,
                }
            }
            Err(error) => {
                log::debug!("cover art {} unavailable: {error}", key.cover_id);
                Slot::Failed(std::time::Instant::now())
            }
        };
        match self.slots.insert(key, slot) {
            Some(Slot::Loading { waiters, .. }) => {
                for waiter in waiters {
                    App::notify(cx, waiter);
                }
            }
            Some(Slot::Ready { image, .. }) => {
                self.ready -= 1;
                cx.drop_image(image, None);
            }
            _ => {}
        }
        self.evict(cx, None);
    }

    fn evict(&mut self, cx: &mut Context<Self>, mut window: Option<&mut gpui::Window>) {
        while self.ready > self.capacity {
            let oldest = self
                .slots
                .iter()
                .filter_map(|(key, slot)| match slot {
                    Slot::Ready { last_used, .. } => Some((*last_used, key)),
                    _ => None,
                })
                .min_by_key(|(last_used, _)| *last_used)
                .map(|(_, key)| key.clone());
            let Some(key) = oldest else { break };
            if let Some(Slot::Ready { image, .. }) = self.slots.remove(&key) {
                self.ready -= 1;
                cx.drop_image(image, window.as_deref_mut());
            }
        }
    }
}

/// Read a picture already stored for this artwork key, or extract the front
/// cover from one track's embedded tags. Only one track stream is held at a
/// time; it is never written to the playback audio cache.
async fn fetch_embedded_cover(
    runtime: &tokio::runtime::Handle,
    db: &Db,
    client_slot: &SharedClient,
    server_id: i64,
    key: &ArtKey,
    track_id: &str,
    metadata_permits: &Arc<Semaphore>,
    allow_saved: bool,
) -> Result<bytes::Bytes, String> {
    let permit = metadata_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| "metadata artwork queue closed".to_owned())?;
    if allow_saved {
        let cached_db = db.clone();
        let cached_key = key.clone();
        if let Some(saved) = runtime
            .spawn_blocking(move || {
                cached_db
                    .load_cover_art(cached_key.server_id, &cached_key.cover_id)
                    .ok()
                    .flatten()
            })
            .await
            .ok()
            .flatten()
        {
            return Ok(bytes::Bytes::from(saved));
        }
    }

    let audio_db = db.clone();
    let track = track_id.to_owned();
    let cached_audio = runtime
        .spawn_blocking(move || audio_db.load_cached_audio(server_id, &track).ok().flatten())
        .await
        .ok()
        .flatten();
    let audio = match cached_audio {
        Some(audio) => bytes::Bytes::from(audio),
        None => {
            let client = client_slot.lock().ok().and_then(|slot| slot.clone());
            let Some(client) = client else {
                return Err("not connected to a server".to_owned());
            };
            // Opus transcodes usually strip tags. Never download an entire
            // extra song for a thumbnail while data saver is enabled.
            if client.transcode {
                return Err("no cached original for embedded artwork".into());
            }
            let (mut tx, rx) = tokio::sync::oneshot::channel();
            let track = track_id.to_owned();
            runtime.spawn(async move {
                tokio::select! {
                    _ = tx.closed() => (),
                    result = client.fetch_stream(&track) => { let _ = tx.send(result); }
                }
            });
            match rx.await {
                Ok(Ok(audio)) => audio,
                Ok(Err(error)) => return Err(error.to_string()),
                Err(_) => return Err("artwork request was cancelled".to_owned()),
            }
        }
    };

    let extracted = runtime
        .spawn_blocking(move || {
            let _permit = permit;
            crate::metadata_art::extract(audio)
        })
        .await
        .ok()
        .flatten()
        .ok_or_else(|| "no embedded cover art in track metadata".to_owned())?;
    let data = bytes::Bytes::from(extracted);
    let save_db = db.clone();
    let save_key = key.clone();
    let save_data = data.clone();
    let _ = runtime
        .spawn_blocking(move || {
            if let Err(error) =
                save_db.save_cover_art(save_key.server_id, &save_key.cover_id, &save_data)
            {
                log::warn!("could not cache embedded cover art: {error}");
            }
        })
        .await;
    Ok(data)
}

/// Sample the decoded BGRA pixels once, only when there's cache space.
fn decode_thumbnail(
    bytes: &[u8],
    want_preview: bool,
) -> (Result<Arc<RenderImage>, String>, Option<Arc<RenderImage>>) {
    let image = decode_image(bytes, DECODE_EDGE);
    let preview = if want_preview {
        image
            .as_deref()
            .ok()
            .and_then(|image| scaled_cover(image, PREVIEW_EDGE))
    } else {
        None
    };
    (image, preview)
}

fn fresh_preview(cached: &RenderImage) -> Option<Arc<RenderImage>> {
    let size = cached.size(0);
    let pixels = image::RgbaImage::from_raw(
        size.width.0 as u32,
        size.height.0 as u32,
        cached.as_bytes(0)?.to_vec(),
    )?;
    Some(Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(pixels)
    ])))
}

fn scaled_cover(image: &RenderImage, edge: u32) -> Option<Arc<RenderImage>> {
    let size = image.size(0);
    let (w, h) = (size.width.0 as u32, size.height.0 as u32);
    let pixels = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(w, h, image.as_bytes(0)?)?;
    let scale = edge as f32 / w.max(h).max(edge) as f32;
    let small = image::imageops::thumbnail(
        &pixels,
        (w as f32 * scale).round().max(1.) as u32,
        (h as f32 * scale).round().max(1.) as u32,
    );
    Some(Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(small)
    ])))
}

/// Decode compressed image bytes, downscale huge uploads and swap RGBA -> BGRA
/// as required by GPUI's renderer.
pub fn decode_image(bytes: &[u8], max_edge: u32) -> Result<Arc<RenderImage>, String> {
    let image = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let image = if image.width() > max_edge || image.height() > max_edge {
        if max_edge == PREVIEW_EDGE {
            image.thumbnail(max_edge, max_edge)
        } else {
            image.resize(max_edge, max_edge, FilterType::Triangle)
        }
    } else {
        image
    };
    Ok(render_pixels(image.into_rgba8()))
}

pub const TILE_EDGE: u32 = 640;

pub fn decode_wallpaper(path: &std::path::Path) -> anyhow::Result<Arc<RenderImage>> {
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?;
    let (w, h) = (image.width(), image.height());
    anyhow::ensure!(w > 0 && h > 0, "empty image");
    let pixels = if w.max(h) > 1920 {
        image.resize(1920, 1920, FilterType::Triangle).into_rgba8()
    } else if w.max(h) <= TILE_EDGE && w.min(h) < 128 {
        // Pack tiny patterns into a larger repeating block so even a 1px
        // texture needs only a few dozen draw calls, not millions of them.
        let tile = image.into_rgba8();
        image::RgbaImage::from_fn(128u32.div_ceil(w) * w, 128u32.div_ceil(h) * h, |x, y| {
            *tile.get_pixel(x % w, y % h)
        })
    } else {
        image.into_rgba8()
    };
    Ok(render_pixels(pixels))
}

fn render_pixels(mut pixels: image::RgbaImage) -> Arc<RenderImage> {
    for chunk in pixels.as_chunks_mut::<4>().0 {
        chunk.swap(0, 2);
    }
    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
        pixels
    )]))
}

/// A tiny blurred, darkened rendition used as the ambient glass backdrop.
/// It is intentionally decoded at a very small size; GPUI's bilinear sampler
/// turns it into a smooth atmospheric wash when stretched across the window.
pub fn decode_ambient(bytes: &[u8]) -> Result<Arc<RenderImage>, String> {
    let image = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let small = image.resize_to_fill(48, 48, FilterType::Triangle).blur(1.6);
    let mut pixels = small.into_rgba8();
    for chunk in pixels.as_chunks_mut::<4>().0 {
        chunk.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(pixels)
    ])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repainting_a_cached_preview_uses_a_new_atlas_key() {
        let cached = render_pixels(image::RgbaImage::from_pixel(32, 16, image::Rgba([1, 2, 3, 255])));
        let first = fresh_preview(&cached).unwrap();
        let second = fresh_preview(&cached).unwrap();
        assert_ne!(first.id.0, cached.id.0);
        assert_ne!(first.id.0, second.id.0);
        assert_eq!(second.as_bytes(0), cached.as_bytes(0));
    }

    #[test]
    fn decode_downsizes_and_swaps_to_bgra() {
        let mut source = image::RgbaImage::new(1000, 500);
        for pixel in source.pixels_mut() {
            *pixel = image::Rgba([255, 0, 0, 255]);
        }
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(source)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let image = decode_image(&png, 400).unwrap();
        let size = image.size(0);
        assert_eq!((size.width.0, size.height.0), (400, 200));
        let bytes = image.as_bytes(0).unwrap();
        assert_eq!(&bytes[..4], &[0, 0, 255, 255]);
        let thumbnail = scaled_cover(&image, DECODE_EDGE).unwrap();
        assert_eq!(
            thumbnail.size(0),
            decode_image(&png, DECODE_EDGE).unwrap().size(0)
        );
        assert_eq!(&thumbnail.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
        let (decoded, preview) = decode_thumbnail(&png, true);
        assert_eq!(decoded.unwrap().size(0), thumbnail.size(0));
        assert!(decode_thumbnail(&png, false).1.is_none());
        let preview = preview.unwrap();
        let small = preview.size(0);
        assert_eq!((small.width.0, small.height.0), (32, 16));
        assert_eq!(&preview.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
        let local = decode_image(&png, PREVIEW_EDGE).unwrap();
        assert_eq!(local.size(0), small);
    }

    #[test]
    fn album_art_key_prefers_server_cover_and_falls_back_to_embedded() {
        assert_eq!(
            cover_key(7, Some("cover-1"), "al-1", Some("tr-1")),
            Some(ArtKey {
                server_id: 7,
                cover_id: "cover-1".to_owned()
            })
        );
        assert_eq!(
            cover_key(7, None, "al-1", Some("tr-1")),
            Some(ArtKey {
                server_id: 7,
                cover_id: metadata_cover_id("al-1")
            })
        );
        assert!(cover_key(7, None, "al-1", None).is_none());
        assert!(lookup_id(None, "al-1", Some("tr-1")).is_some_and(|id| is_metadata_cover(&id)));
    }

    #[test]
    fn decode_rejects_error_bodies() {
        assert!(decode_image(br#"{"subsonic-response":{}}"#, 128).is_err());
        assert!(decode_ambient(b"not an image").is_err());
    }
}

//! Share a single cache read/download between lookahead, manual Next, and
//! normal advancement when the current track finishes before lookahead.
use super::*;
use bytes::Bytes;
use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};

type Download = Shared<BoxFuture<'static, Result<Bytes, String>>>;

#[derive(Clone, PartialEq, Eq)]
struct Song {
    server: i64,
    id: String,
    duration_ms: u64,
    transcode: bool,
}

// Bytes is a shared handle to the decoder's existing allocation. Repeat
// and consecutive duplicate tracks never have to race a SQLite cache write.
pub(super) struct CurrentAudio(Song, Bytes);

pub(super) struct Preload {
    song: Song,
    generation: u64,
    download: Download,
    stream: Option<oneshot::Receiver<crate::decoder::Stream>>,
    _task: Task<()>,
}

// Dropping the last consumer cancels even a request still awaiting headers.
struct Cancel(tokio::task::AbortHandle);

impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl SuzApp {
    fn song(&self, at: Current) -> Option<Song> {
        let album = self.queue_album(at.queue_index)?;
        let track = album.tracks.get(at.track_index)?;
        Some(Song {
            server: album.server_id,
            id: track.remote_id.clone(),
            duration_ms: track.duration as u64 * 1000,
            transcode: self.transcode,
        })
    }

    pub(super) fn scrobble_current(&self) {
        let Some((album, track, _, _)) = self.current_track_ref() else { return };
        if self.server.as_ref().map(|server| server.id) != Some(album.server_id) {
            return;
        }
        let Some(client) = self.client.lock().ok().and_then(|slot| slot.clone()) else {
            return;
        };
        let id = track.remote_id.clone();
        self.tokio.spawn(async move {
            if let Err(error) = client.scrobble(&id, true).await {
                log::warn!("could not submit scrobble: {error}");
            }
        });
    }

    fn successor(&self) -> Option<Current> {
        let current = self.current?;
        if self.repeat == RepeatMode::One {
            return Some(current);
        }
        if current.track_index + 1 < self.queue_album(current.queue_index)?.tracks.len() {
            return Some(Current {
                track_index: current.track_index + 1,
                ..current
            });
        }
        let next = current.queue_index + 1;
        if next < self.queue.len() {
            Some(Current {
                queue_index: next,
                track_index: 0,
            })
        } else if self.repeat == RepeatMode::All {
            Some(Current {
                queue_index: 0,
                track_index: 0,
            })
        } else {
            None
        }
    }

    fn download(
        &self,
        song: Song,
        speculative: bool,
        ready: Option<oneshot::Sender<crate::decoder::Stream>>,
    ) -> Download {
        let client = self.client.lock().ok().and_then(|slot| slot.clone());
        let db = self.db.clone();
        let worker = self.tokio.spawn(async move {
            let mut client = client
                .ok_or_else(|| "Not connected to a server. Use :connect <url>".to_string())?;
            client.transcode = song.transcode;
            let key = client.audio_key(&song.id);
            let reader = db.clone();
            let read_key = key.clone();
            let server = song.server;
            let (read, cached) = oneshot::channel();
            tokio::task::spawn_blocking(move || {
                let bytes = reader.load_cached_audio_until(server, &read_key, || read.is_closed());
                let _ = read.send(bytes);
            });
            let cached = cached.await.ok().and_then(Result::ok).flatten();
            if let Some(bytes) = cached {
                return Ok(Bytes::from(bytes));
            }
            if speculative && song.transcode {
                let url = client.base_url().to_owned();
                if !tokio::task::spawn_blocking(move || super::network::allows_prefetch(&url))
                    .await
                    .unwrap_or(false)
                {
                    return Err("Data Saver deferred this download".into());
                }
            }
            let bytes = client
                .fetch_audio(&song.id, ready)
                .await
                .map_err(|e| e.to_string())?;
            let data = bytes.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(error) = db.save_cached_audio(server, &key, &data) {
                    log::warn!("could not cache audio: {error}");
                }
            });
            Ok(bytes)
        });
        let cancel = Cancel(worker.abort_handle());
        async move {
            let _cancel = cancel;
            worker.await.map_err(|e| e.to_string())?
        }
        .boxed()
        .shared()
    }

    pub(super) fn prepare_next(&mut self, cx: &mut Context<Self>) {
        let Some(CurrentAudio(current, data)) = &self.current_audio else {
            return;
        };
        let candidate = self.successor().and_then(|at| self.song(at));
        if candidate.as_ref() == self.preload.as_ref().map(|p| &p.song) {
            return;
        }
        let token = self.play_token;
        if self.preload.take().is_some() {
            self.audio.clear_next(token);
        }
        let Some(song) = candidate else { return };
        self.preload_generation += 1;
        let generation = self.preload_generation;
        // Manual Next can promote an in-flight Opus request without waiting
        // for EOF or issuing a second request to the transcoder.
        let (tx, rx) = oneshot::channel();
        let download = if &song == current {
            futures::future::ready(Ok(data.clone())).boxed().shared()
        } else {
            self.download(song.clone(), true, song.transcode.then_some(tx))
        };
        let pending = download.clone();
        let duration = song.duration_ms;
        let task = cx.spawn(async move |this, cx| {
            if let Ok(bytes) = pending.await {
                let _ = this.update(cx, |app, _| {
                    if app.play_token == token
                        && app
                            .preload
                            .as_ref()
                            .is_some_and(|p| p.generation == generation)
                    {
                        if let Some(preload) = &mut app.preload {
                            preload.stream = None;
                        }
                        app.audio.prepare(token, generation, bytes, duration);
                    }
                });
            }
        });
        self.preload = Some(Preload {
            song,
            generation,
            download,
            stream: Some(rx),
            _task: task,
        });
    }

    pub(super) fn transition(&mut self, generation: u64, cx: &mut Context<Self>) {
        let ready = self.preload.take().filter(|p| p.generation == generation);
        if let Some(next) = self.successor()
            && let Some(prepared) = ready
            && self.song(next).as_ref() == Some(&prepared.song)
            && let Some(Ok(bytes)) = prepared.download.peek()
        {
            self.current = Some(next);
            self.follow_current_album();
            self.play_token += 1;
            self.analysis_token
                .store(self.play_token, Ordering::Release);
            self.pending_seek = None;
            self.position_ms = self.audio.shared().position().as_millis() as u64;
            self.duration_ms = self.audio.shared().duration().as_millis() as u64;
            self.save_playback_state(cx);
            self.track_ready(prepared.song, bytes.clone(), cx);
        } else {
            // A queue edit raced the device consuming the prepared source.
            self.advance_after_end(cx);
        }
    }

    // A seek made while waiting for the first audio should start there
    // directly, without briefly playing the beginning of the song.
    fn initial_position(&mut self, fallback: u64) -> u64 {
        if !self.dragging_seek
            && let Some((token, target, _)) = self.pending_seek
            && token == self.play_token
        {
            self.pending_seek = None;
            return target;
        }
        fallback
    }

    pub(super) fn start_current_track(&mut self, start_ms: u64, cx: &mut Context<Self>) {
        let Some(song) = self.current.and_then(|at| self.song(at)) else {
            self.stop_playback(cx);
            self.toast_error("The current track is missing", cx);
            return;
        };
        self.play_token += 1;
        let token = self.play_token;
        self.analysis_token.store(token, Ordering::Release);
        self.pending_seek = None;
        self.stream_label = None;
        self.streaming = false;
        self.current_audio = None;
        self.audio.stop();
        self.status = PlaybackState::Loading;
        self.position_ms = start_ms;
        self.duration_ms = song.duration_ms;
        self.audio.mark_loading(token, song.duration_ms, start_ms);
        self.save_playback_state(cx);
        self.reset_waveform(&song);
        cx.notify();

        let pending = self
            .preload
            .take()
            .filter(|p| p.song == song)
            .map(|p| (p.download, p.stream));
        self.loading = Some(cx.spawn(async move |this, cx| {
            let mut pending = pending;
            let result = loop {
                let speculative = pending.is_some();
                let (mut work, mut rx) = if let Some(pair) = pending.take() {
                    pair
                } else {
                    let (tx, rx) = oneshot::channel();
                    let Ok(work) = this.update(cx, |app, _| {
                        app.download(song.clone(), false, song.transcode.then_some(tx))
                    }) else {
                        return;
                    };
                    (work, Some(rx))
                };
                let mut started = false;
                let result = if let Some(rx) = rx.take() {
                    tokio::select! {
                        biased;
                        result = &mut work => result,
                        stream = rx => {
                            if let Ok(stream) = stream {
                                started = true;
                                let _ = this.update(cx, |app, _| {
                                    if app.play_token == token {
                                        app.streaming = true;
                                        let target = app.initial_position(start_ms);
                                        let source = if target == 0 {
                                            stream
                                        } else {
                                            stream.handle.restart(target)
                                        };
                                        app.audio.play_stream(token, source, song.duration_ms);
                                    }
                                });
                            }
                            work.await
                        }
                    }
                } else {
                    work.await
                };
                // Data Saver may have deferred the speculative request.
                if !speculative || started || result.is_ok() {
                    break result;
                }
            };
            let _ = this.update(cx, |app, cx| {
                if token != app.play_token {
                    return;
                }
                match result {
                    Ok(bytes) => {
                        if app.streaming {
                            app.streaming = false;
                            app.audio.complete(token, bytes.clone());
                        } else {
                            let target = app.initial_position(start_ms);
                            app.audio
                                .play_bytes(token, bytes.clone(), target, song.duration_ms);
                        }
                        app.track_ready(song, bytes, cx);
                    }
                    Err(error) => {
                        if app.streaming {
                            app.streaming = false;
                            app.audio.stop();
                            app.play_token += 1;
                        }
                        app.status = PlaybackState::Error;
                        app.audio.fail(app.play_token, error.clone());
                        app.toast_error(format!("Could not stream track: {error}"), cx);
                    }
                }
            });
        }));
    }

    fn reset_waveform(&mut self, song: &Song) {
        if self.moodbar_track.as_deref() != Some(&song.id) {
            self.moodbar_track = Some(song.id.clone());
            self.moodbar_cells = Default::default();
            self.moodbar_is_analysis = false;
        }
    }

    fn track_ready(&mut self, song: Song, bytes: Bytes, cx: &mut Context<Self>) {
        self.stream_label = Some(if song.transcode && crate::decoder::is_opus(&bytes) {
            "Data Saver".into()
        } else if song.duration_ms > 0 {
            format!(
                "{} kbps",
                (bytes.len() as u64 * 8 + song.duration_ms / 2) / song.duration_ms
            )
        } else {
            "— kbps".into()
        });
        self.current_audio = Some(CurrentAudio(song.clone(), bytes.clone()));
        self.prepare_next(cx);
        self.reset_waveform(&song);
        cx.notify();
        if self.moodbar_is_analysis {
            return;
        }
        let tokio = self.tokio.clone();
        let db = self.db.clone();
        let active = self.analysis_token.clone();
        let token = self.play_token;
        cx.spawn(async move |this, cx| {
            let cells = waveform_job(
                &tokio,
                db,
                song.server,
                song.id,
                bytes,
                song.duration_ms,
                active,
                token,
            )
            .await;
            let _ = this.update(cx, |app, cx| {
                if app.play_token == token && !cells.is_empty() {
                    app.moodbar_is_analysis = true;
                    app.moodbar_cells = cells.into();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn advance_after_end(&mut self, cx: &mut Context<Self>) {
        if let Some(next) = self.successor() {
            self.current = Some(next);
            self.follow_current_album();
            self.start_current_track(0, cx);
        } else {
            self.stop_playback(cx);
        }
    }
}

//! Keep normal albums as lightweight references. Only a single song or an
//! edited portion of an album needs its own ordered selection of tracks.
use super::{Current, SuzApp};
use crate::model::{Album, SavedQueueItem, Track};
use gpui::Context;
use std::sync::Arc;

#[derive(Clone)]
pub struct QueueItem {
    pub album_id: i64,
    selection: Option<Arc<Album>>,
}

impl QueueItem {
    pub fn whole(album_id: i64) -> Self {
        Self {
            album_id,
            selection: None,
        }
    }

    fn selected(album: &Album, tracks: Vec<Track>) -> Self {
        let slice = Album {
            id: album.id,
            server_id: album.server_id,
            remote_id: album.remote_id.clone(),
            name: album.name.clone(),
            artist: album.artist.clone(),
            year: album.year,
            cover_id: album.cover_id.clone(),
            duration: tracks.iter().map(|t| t.duration).sum(),
            tracks,
        };
        Self {
            album_id: album.id,
            selection: Some(Arc::new(slice)),
        }
    }

    pub fn standalone(&self) -> bool {
        self.selection.as_ref().is_some_and(|a| a.tracks.len() == 1)
    }

    pub fn album<'a>(&'a self, original: &'a Album) -> &'a Album {
        self.selection.as_deref().unwrap_or(original)
    }

    pub fn saved(&self) -> SavedQueueItem {
        SavedQueueItem {
            album_id: self.album_id,
            tracks: self
                .selection
                .as_ref()
                .map(|a| a.tracks.iter().map(|t| t.remote_id.clone()).collect()),
        }
    }

    pub fn restore(item: SavedQueueItem, album: &Album) -> Option<Self> {
        let Some(ids) = item.tracks else {
            return Some(Self::whole(album.id));
        };
        let tracks: Vec<_> = ids
            .iter()
            .filter_map(|id| album.tracks.iter().find(|t| &t.remote_id == id).cloned())
            .collect();
        (!tracks.is_empty()).then(|| Self::selected(album, tracks))
    }
}

impl SuzApp {
    pub fn enqueue_song(&mut self, album_id: i64, index: usize, cx: &mut Context<Self>) {
        let Some(album) = self.album_by_id(album_id) else {
            return;
        };
        let Some(track) = album.tracks.get(index) else {
            return;
        };
        let name = track.title.clone();
        let entry = QueueItem::selected(album, vec![track.clone()]);
        self.queue.push(entry);
        self.finish_song_edit(cx);
        self.toast_info(format!("Queued {name}"), cx);
    }

    fn finish_song_edit(&mut self, cx: &mut Context<Self>) {
        self.refresh_queue_in_place(cx);
        self.save_queue();
        self.save_playback_state(cx);
        self.prefetch_upcoming_moodbars(false, cx);
        cx.notify();
    }

    /// None removes the song. A drop uses the target's position in the
    /// original order, just like moving an entire album. Track the playing
    /// occurrence by its old position, even if the same song appears twice.
    pub fn edit_song(&mut self, from: Current, target: Option<Current>, cx: &mut Context<Self>) {
        if target == Some(from) {
            return;
        }
        let mut order: Vec<_> = self
            .queue_rows
            .iter()
            .filter_map(|row| match *row {
                super::QueueRow::Track {
                    queue_index,
                    track_index,
                } => Some(Current {
                    queue_index,
                    track_index,
                }),
                _ => None,
            })
            .collect();
        let Some(index) = order.iter().position(|&p| p == from) else {
            return;
        };
        if let Some(to) = target {
            let Some(dest) = order.iter().position(|&p| p == to) else {
                return;
            };
            order.remove(index);
            order.insert(dest, from);
        } else {
            order.remove(index);
        }
        let albums: Vec<_> = (0..self.queue.len())
            .filter_map(|i| self.queue_album(i))
            .collect();
        if albums.len() != self.queue.len() {
            return;
        }
        let (queue, current) = regroup(&self.queue, &albums, &order, self.current);
        let stopped = self.current.is_some() && current.is_none();
        self.queue = queue;
        self.current = current;
        if stopped {
            self.duration_ms = 0;
            self.stop_playback(cx);
        }
        self.finish_song_edit(cx);
    }
}

// Splitting at a foreign song keeps every track's original cover and album
// metadata. Contiguous tracks of an album still move together by its header.
fn regroup(
    items: &[QueueItem],
    albums: &[&Album],
    order: &[Current],
    playing: Option<Current>,
) -> (Vec<QueueItem>, Option<Current>) {
    let mut queue = Vec::new();
    let mut current = None;
    for group in order.chunk_by(|a, b| a.queue_index == b.queue_index) {
        let source = group[0].queue_index;
        let album = albums[source];
        if let Some(track_index) = group.iter().position(|&p| Some(p) == playing) {
            current = Some(Current {
                queue_index: queue.len(),
                track_index,
            });
        }
        // Moving one track should not recopy unrelated song metadata.
        if group.len() == album.tracks.len()
            && group.iter().enumerate().all(|(i, p)| p.track_index == i)
        {
            queue.push(items[source].clone());
        } else {
            queue.push(QueueItem::selected(
                album,
                group
                    .iter()
                    .map(|p| album.tracks[p.track_index].clone())
                    .collect(),
            ));
        }
    }
    (queue, current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn album(id: i64) -> Album {
        Album {
            id,
            server_id: 1,
            remote_id: id.to_string(),
            name: String::new(),
            artist: String::new(),
            year: None,
            cover_id: None,
            duration: 6,
            tracks: (1..=3)
                .map(|n| Track {
                    id: n,
                    server_id: 1,
                    album_id: id,
                    remote_id: format!("{id}-{n}"),
                    title: String::new(),
                    artist: String::new(),
                    album: String::new(),
                    track_number: Some(n),
                    disc_number: None,
                    duration: n as u32,
                    cover_id: None,
                })
                .collect(),
        }
    }
    fn at(queue_index: usize, track_index: usize) -> Current {
        Current {
            queue_index,
            track_index,
        }
    }

    #[test]
    fn moving_a_song_between_albums_preserves_playback_and_metadata() {
        let a = album(1);
        let b = album(2);
        let items = [QueueItem::whole(1), QueueItem::whole(2)];
        let order = [at(0, 0), at(0, 2), at(1, 0), at(0, 1), at(1, 1), at(1, 2)];
        let (out, current) = regroup(&items, &[&a, &b], &order, Some(at(0, 1)));
        assert_eq!(current, Some(at(2, 0)));
        assert!(out[2].standalone());
        assert_eq!(out[2].album(&a).tracks[0].remote_id, "1-2");
        assert_eq!(out[3].album(&b).total_duration(), 5);
        let restored = QueueItem::restore(out[0].saved(), &a).unwrap();
        assert_eq!(restored.album(&a).tracks[1].remote_id, "1-3");
    }

    #[test]
    fn removing_one_duplicate_only_stops_that_occurrence() {
        let a = album(1);
        let song = QueueItem::selected(&a, vec![a.tracks[0].clone()]);
        let items = [song.clone(), song];
        let order = [at(1, 0)];
        let albums = [items[0].album(&a), items[1].album(&a)];
        assert_eq!(
            regroup(&items, &albums, &order, Some(at(1, 0))).1,
            Some(at(0, 0))
        );
        assert_eq!(regroup(&items, &albums, &order, Some(at(0, 0))).1, None);
    }
}

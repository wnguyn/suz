//! Plain data types shared by the database, Subsonic client and UI.

use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub username: String,
    pub password: String,
}

/// Playback and display data only. The parent album owns server/cover IDs;
/// disc and row IDs are needed for SQLite ordering, not after loading.
#[derive(Clone, Debug)]
pub struct Track {
    pub remote_id: String,
    pub title: String,
    pub artist: std::sync::Arc<str>,
    pub track_number: Option<i64>,
    pub duration: u32,
}

impl Track {
    pub fn duration(&self) -> Duration {
        Duration::from_secs(self.duration as u64)
    }
}

#[derive(Clone, Debug)]
pub struct Album {
    pub id: i64,
    pub server_id: i64,
    pub remote_id: String,
    pub name: String,
    pub artist: String,
    pub year: Option<i64>,
    pub cover_id: Option<String>,
    pub duration: u32,
    pub tracks: Vec<Track>,
}

/// None follows the whole album. Edited groups use remote IDs because a
/// library sync can assign new SQLite row IDs to the same songs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedQueueItem {
    pub album_id: i64,
    pub tracks: Option<Vec<String>>,
}

impl Album {
    /// qmus shows the release year in parentheses after the album name.
    pub fn display_name(&self) -> String {
        match self.year {
            Some(year) if !self.name.contains(&format!("({year})")) => {
                format!("{} ({})", self.name, year)
            }
            _ => self.name.clone(),
        }
    }

    pub fn total_duration(&self) -> u32 {
        if self.tracks.is_empty() {
            self.duration
        } else {
            self.tracks.iter().map(|t| t.duration).sum()
        }
    }

    pub fn cover(&self) -> Option<&str> {
        self.cover_id.as_deref()
    }

    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }
}

/// Album data as fetched from the server, before it is persisted.
#[derive(Clone, Debug)]
pub struct AlbumData {
    pub remote_id: String,
    pub name: String,
    pub artist: String,
    pub year: Option<i64>,
    pub cover_id: Option<String>,
    pub duration: u32,
    pub tracks: Vec<TrackData>,
}

#[derive(Clone, Debug)]
pub struct TrackData {
    pub remote_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_number: Option<i64>,
    pub disc_number: Option<i64>,
    pub duration: u32,
    pub cover_id: Option<String>,
}

/// Format seconds as qmus does: `4:03`, `6:56`, or `1:02:03`.
pub fn format_duration(seconds: u32) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

pub fn format_duration_long(seconds: u32) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else if seconds >= 3600 {
        format!("{minutes}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// `1:25 left` style summary.
pub fn format_left(seconds: u32) -> String {
    format_duration(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_formatted_like_the_reference() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_duration(415), "6:55");
        assert_eq!(format_duration(3723), "1:02:03");
    }

    #[test]
    fn display_name_appends_year_once() {
        let mut album = Album {
            id: 1,
            server_id: 1,
            remote_id: "a".into(),
            name: "静焔".into(),
            artist: "空夜coo:ya".into(),
            year: Some(2005),
            cover_id: None,
            duration: 0,
            tracks: vec![],
        };
        assert_eq!(album.display_name(), "静焔 (2005)");
        album.name = "静焔 (2005)".into();
        assert_eq!(album.display_name(), "静焔 (2005)");
    }
}

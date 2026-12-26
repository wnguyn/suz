// sqlite thing
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use rusqlite::{params, Connection, OptionalExtension};

use crate::model::{Album, AlbumData, SavedQueueItem, Server, Track};

#[derive(Clone, Debug)]
pub struct Db {
    path: PathBuf,
    writer: std::sync::Arc<std::sync::Mutex<Connection>>,
    cover_reader: std::sync::Arc<std::sync::Mutex<Option<Connection>>>,
}

pub fn default_db_path() -> PathBuf {
    if let Some(home) = std::env::var_os("SUZ_HOME") {
        return PathBuf::from(home).join("suz.sqlite3");
    }
    let base = dirs::data_dir()
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("suz").join("suz.sqlite3")
}
// ignore dumb navidrome default disc thing
const VINYL_LEN: usize = 69_228;
pub(crate) fn is_vinyl_placeholder(bytes: &[u8]) -> bool {
    bytes.len() == VINYL_LEN
        && md5::compute(bytes).0
            == [
                131, 209, 147, 206, 252, 162, 129, 15, 33, 124, 255, 213, 51, 36, 21, 8,
            ]
}

impl Db {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let conn =
            Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(15))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('queue') WHERE name = 'track_ids')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            conn.execute_batch("ALTER TABLE queue ADD COLUMN track_ids TEXT")?;
        }
        Self::remove_placeholder(&conn)?;
        Ok(Self {
            path,
            writer: std::sync::Arc::new(std::sync::Mutex::new(conn)),
            cover_reader: Default::default(),
        })
    }

    fn remove_placeholder(conn: &Connection) -> Result<()> {
        let mut stmt = conn.prepare("SELECT data FROM artwork WHERE length(data) = ?1")?;
        let mut rows = stmt.query([VINYL_LEN as i64])?;
        while let Some(row) = rows.next()? {
            let data: Vec<u8> = row.get(0)?;
            if is_vinyl_placeholder(&data) {
                drop(rows);
                conn.execute(
                    "DELETE FROM artwork WHERE length(data) = ?1 AND data = ?2",
                    params![VINYL_LEN as i64, data],
                )?;
                break;
            }
        }
        Ok(())
    }

    pub fn open_default() -> Result<Self> {
        Self::open(default_db_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn writer(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.writer.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn connect(&self) -> Result<Connection> {
        let conn =
            Connection::open_with_flags(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .with_context(|| format!("reading {}", self.path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(conn)
    }

    // -------------------------------------------------------------- servers

    pub fn servers(&self) -> Result<Vec<Server>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, url, username, password FROM servers ORDER BY name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Server {
                id: row.get(0)?,
                name: row.get(1)?,
                url: row.get(2)?,
                username: row.get(3)?,
                password: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn server_by_name(&self, name: &str) -> Result<Option<Server>> {
        let conn = self.connect()?;
        Ok(conn
            .query_row(
                "SELECT id, name, url, username, password FROM servers WHERE name = ?1 COLLATE NOCASE",
                [name],
                |row| {
                    Ok(Server {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        url: row.get(2)?,
                        username: row.get(3)?,
                        password: row.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn server_by_id(&self, id: i64) -> Result<Option<Server>> {
        let conn = self.connect()?;
        Ok(conn
            .query_row(
                "SELECT id, name, url, username, password FROM servers WHERE id = ?1",
                [id],
                |row| {
                    Ok(Server {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        url: row.get(2)?,
                        username: row.get(3)?,
                        password: row.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn upsert_server(
        &self,
        name: &str,
        url: &str,
        username: &str,
        password: &str,
    ) -> Result<Server> {
        let conn = self.writer();
        conn.execute(
            "INSERT INTO servers (name, url, username, password) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(name) DO UPDATE SET url = excluded.url, username = excluded.username,
                                             password = excluded.password",
            params![name, url, username, password],
        )?;
        let id: i64 = conn.query_row(
            "SELECT id FROM servers WHERE name = ?1 COLLATE NOCASE",
            [name],
            |row| row.get(0),
        )?;
        Ok(Server {
            id,
            name: name.to_string(),
            url: url.to_string(),
            username: username.to_string(),
            password: password.to_string(),
        })
    }

    pub fn remove_server(&self, name: &str) -> Result<bool> {
        let changed = self
            .writer()
            .execute("DELETE FROM servers WHERE name = ?1 COLLATE NOCASE", [name])?;
        if changed > 0 {
            let active = self.get_setting("active_server")?;
            if let Some(active) = active {
                if self.server_by_id(active.parse().unwrap_or(-1))?.is_none() {
                    self.delete_setting("active_server")?;
                }
            }
        }
        Ok(changed > 0)
    }

    pub fn active_server(&self) -> Result<Option<Server>> {
        let Some(id) = self.get_setting("active_server")? else {
            return Ok(None);
        };
        let Ok(id) = id.parse::<i64>() else {
            return Ok(None);
        };
        self.server_by_id(id)
    }

    pub fn set_active_server(&self, id: Option<i64>) -> Result<()> {
        match id {
            Some(id) => self.set_setting("active_server", &id.to_string()),
            None => self.delete_setting("active_server"),
        }
    }

    // -------------------------------------------------------------- library
    pub fn sync_library(&self, server_id: i64, albums: &[AlbumData]) -> Result<()> {
        self.write_albums(server_id, albums, true)
    }

    pub fn add_missing_albums(&self, server_id: i64, albums: &[AlbumData]) -> Result<()> {
        self.write_albums(server_id, albums, false)
    }

    fn write_albums(&self, server_id: i64, albums: &[AlbumData], full: bool) -> Result<()> {
        let mut conn = self.writer();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut seen = HashSet::with_capacity(albums.len());
        for album in albums {
            seen.insert(album.remote_id.clone());
            let album_id: i64 = tx.query_row(
                "INSERT INTO albums (server_id, remote_id, name, artist, year, cover_id, song_count, duration)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(server_id, remote_id) DO UPDATE SET
                    name = excluded.name,
                    artist = excluded.artist,
                    year = excluded.year,
                    cover_id = excluded.cover_id,
                    song_count = excluded.song_count,
                    duration = excluded.duration
                 RETURNING id",
                params![
                    server_id,
                    album.remote_id,
                    album.name,
                    album.artist,
                    album.year,
                    album.cover_id,
                    album.tracks.len() as i64,
                    album.duration,
                ],
                |row| row.get(0),
            )?;
            tx.execute("DELETE FROM tracks WHERE album_id = ?1", [album_id])?;
            {
                let mut insert = tx.prepare_cached(
                    "INSERT INTO tracks
                     (album_id, server_id, remote_id, title, artist, album, track_number,
                      disc_number, duration, cover_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                )?;
                for track in &album.tracks {
                    insert.execute(params![
                        album_id,
                        server_id,
                        track.remote_id,
                        track.title,
                        track.artist,
                        track.album,
                        track.track_number,
                        track.disc_number,
                        track.duration,
                        track.cover_id.as_ref().or(album.cover_id.as_ref()),
                    ])?;
                }
            }
        }

        if !full {
            tx.commit()?;
            return Ok(());
        }
        // Reconcile removals only after all incoming albums were written.
        let existing: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, remote_id FROM albums WHERE server_id = ?1")?;
            let rows = stmt.query_map([server_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, remote_id) in existing {
            if !seen.contains(&remote_id) {
                tx.execute("DELETE FROM albums WHERE id = ?1", [id])?;
            }
        }
        tx.execute(
            "UPDATE servers SET last_sync = unixepoch() WHERE id = ?1",
            [server_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_library(&self, server_id: i64) -> Result<Vec<Album>> {
        let conn = self.connect()?;
        let mut albums;
        {
            let mut stmt = conn.prepare(
                "SELECT id, server_id, remote_id, name, artist, year, cover_id, duration
                 FROM albums WHERE server_id = ?1
                 ORDER BY name COLLATE NOCASE, artist COLLATE NOCASE, id",
            )?;
            let rows = stmt.query_map([server_id], |row| {
                Ok(Album {
                    id: row.get(0)?,
                    server_id: row.get(1)?,
                    remote_id: row.get(2)?,
                    name: row.get(3)?,
                    artist: row.get(4)?,
                    year: row.get(5)?,
                    cover_id: row.get(6)?,
                    duration: row.get(7)?,
                    tracks: Vec::new(),
                })
            })?;
            albums = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        }
        let index: HashMap<i64, usize> = albums
            .iter()
            .enumerate()
            .map(|(i, album)| (album.id, i))
            .collect();
        {
            let mut stmt = conn.prepare(
                "SELECT album_id, remote_id, title, artist, track_number, duration
                 FROM tracks WHERE server_id = ?1
                 ORDER BY album_id, COALESCE(disc_number, 1), COALESCE(track_number, 0), id",
            )?;
            let mut rows = stmt.query([server_id])?;
            while let Some(row) = rows.next()? {
                let Some(&i) = index.get(&row.get::<_, i64>(0)?) else {
                    continue;
                };
                let tracks = &mut albums[i].tracks;
                // Read the artist directly from SQLite and share repeated names
                // without allocating a String for every song on an album.
                let name = row.get_ref(3)?.as_str()?;
                let artist = match tracks.last() {
                    Some(prev) if prev.artist.as_ref() == name => prev.artist.clone(),
                    _ => name.into(),
                };
                tracks.push(Track {
                    remote_id: row.get(1)?,
                    title: row.get(2)?,
                    artist,
                    track_number: row.get(4)?,
                    duration: row.get(5)?,
                });
            }
        }
        for album in &mut albums {
            album.tracks.shrink_to_fit();
        }
        Ok(albums)
    }

    pub fn album_count(&self, server_id: i64) -> Result<i64> {
        let conn = self.connect()?;
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM albums WHERE server_id = ?1",
            [server_id],
            |row| row.get(0),
        )?)
    }

    pub fn track_count(&self, server_id: i64) -> Result<i64> {
        let conn = self.connect()?;
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM tracks WHERE server_id = ?1",
            [server_id],
            |row| row.get(0),
        )?)
    }

    // -------------------------------------------------------------- artwork

    pub fn load_cover_art(&self, server_id: i64, cover_id: &str) -> Result<Option<Vec<u8>>> {
        let mut reader = self
            .cover_reader
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if reader.is_none() {
            let conn = self.connect()?;
            conn.pragma_update(None, "cache_size", -1024)?;
            *reader = Some(conn);
        }
        let mut query = reader
            .as_ref()
            .unwrap()
            .prepare_cached("SELECT data FROM artwork WHERE server_id = ?1 AND cover_id = ?2")?;
        Ok(query
            .query_row(params![server_id, cover_id], |row| row.get(0))
            .optional()?)
    }

    pub fn missing_cover_tracks(
        &self,
        server_id: i64,
        prefix: &str,
    ) -> Result<Vec<(String, String)>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "WITH candidates AS (
                SELECT coalesce(nullif(trim(a.cover_id), ''), ?2 || a.remote_id) AS art_key,
                       t.remote_id AS song, c.track_id IS NOT NULL AS cached,
                       row_number() OVER (PARTITION BY a.id, c.track_id IS NULL ORDER BY t.id) AS n
                FROM albums a JOIN tracks t ON t.album_id = a.id
                LEFT JOIN audio_cache c ON c.server_id = a.server_id AND c.track_id = t.remote_id
                WHERE a.server_id = ?1 AND trim(t.remote_id) <> ''
                  AND NOT EXISTS (SELECT 1 FROM artwork w WHERE w.server_id = a.server_id
                    AND w.cover_id = coalesce(nullif(trim(a.cover_id), ''), ?2 || a.remote_id))
            ) SELECT art_key, song FROM candidates WHERE cached OR n = 1
              ORDER BY cached DESC, art_key, n",
        )?;
        let rows = stmt.query_map(params![server_id, prefix], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_cover_art(&self, server_id: i64, cover_id: &str, data: &[u8]) -> Result<()> {
        let conn = self.writer();
        conn.execute(
            "INSERT INTO artwork (server_id, cover_id, data) VALUES (?1, ?2, ?3)
             ON CONFLICT(server_id, cover_id) DO UPDATE SET data = excluded.data,
                                                          fetched_at = unixepoch()",
            params![server_id, cover_id, data],
        )?;
        Ok(())
    }

    // ---------------------------------------------------------------- queue

    pub fn save_queue(&self, server_id: i64, items: &[SavedQueueItem]) -> Result<()> {
        let mut conn = self.writer();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM queue WHERE server_id = ?1", [server_id])?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO queue (server_id, position, album_id, track_ids) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (position, item) in items.iter().enumerate() {
                let tracks = item
                    .tracks
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?;
                insert.execute(params![server_id, position as i64, item.album_id, tracks])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_queue(&self, server_id: i64) -> Result<Vec<SavedQueueItem>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT q.album_id, q.track_ids FROM queue q
             JOIN albums a ON a.id = q.album_id
             WHERE q.server_id = ?1 ORDER BY q.position",
        )?;
        let mut rows = stmt.query([server_id])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let tracks: Option<String> = row.get(1)?;
            items.push(SavedQueueItem {
                album_id: row.get(0)?,
                tracks: tracks.as_deref().map(serde_json::from_str).transpose()?,
            });
        }
        Ok(items)
    }

    // moodbars

    pub fn load_moodbar(&self, server_id: i64, track_id: &str) -> Result<Option<Vec<u8>>> {
        let conn = self.connect()?;
        Ok(conn
            .query_row(
                "SELECT cells FROM moodbars WHERE server_id = ?1 AND track_id = ?2",
                params![server_id, track_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn save_moodbar(&self, server_id: i64, track_id: &str, cells: &[u8]) -> Result<()> {
        let conn = self.writer();
        conn.execute(
            "INSERT INTO moodbars (server_id, track_id, cells) VALUES (?1, ?2, ?3)
             ON CONFLICT(server_id, track_id) DO UPDATE SET cells = excluded.cells,
                                                          updated_at = unixepoch()",
            params![server_id, track_id, cells],
        )?;
        Ok(())
    }

    // audio cache

    pub fn has_cached_audio(&self, server_id: i64, track_id: &str) -> Result<bool> {
        let conn = self.connect()?;
        let exists: i64 = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM audio_cache WHERE server_id = ?1 AND track_id = ?2)",
            params![server_id, track_id],
            |row| row.get(0),
        )?;
        Ok(exists != 0)
    }

    pub fn load_cached_audio(&self, server_id: i64, track_id: &str) -> Result<Option<Vec<u8>>> {
        self.load_cached_audio_until(server_id, track_id, || false)
    }

    pub fn load_cached_audio_until(
        &self,
        server_id: i64,
        track_id: &str,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<Vec<u8>>> {
        if cancelled() {
            return Ok(None);
        }
        let mut conn = self.connect()?;
        let tx = conn.transaction()?;
        let row: Option<i64> = tx
            .query_row(
                "SELECT rowid FROM audio_cache WHERE server_id = ?1 AND track_id = ?2",
                params![server_id, track_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(row) = row else { return Ok(None) };
        let blob = tx.blob_open("main", "audio_cache", "data", row, true)?;
        let mut data = vec![0; blob.len()];
        const BLOCK: usize = 256 * 1024;
        for (index, chunk) in data.chunks_mut(BLOCK).enumerate() {
            if cancelled() {
                return Ok(None);
            }
            blob.read_at_exact(chunk, index * BLOCK)?;
        }
        Ok(Some(data))
    }

    pub fn save_cached_audio(&self, server_id: i64, track_id: &str, data: &[u8]) -> Result<()> {
        let mut conn = self.writer();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: i64 = tx.query_row(
            "INSERT INTO audio_cache (server_id, track_id, data, size, cached_at)
             VALUES (?1, ?2, zeroblob(?3), ?3, unixepoch())
             ON CONFLICT(server_id, track_id) DO UPDATE SET data = excluded.data,
                                                          size = excluded.size,
                                                          cached_at = unixepoch()
             RETURNING rowid",
            params![server_id, track_id, data.len() as i64],
            |row| row.get(0),
        )?;
        {
            let mut blob = tx.blob_open("main", "audio_cache", "data", row, false)?;
            blob.write_at(data, 0)?;
        }
        tx.execute(
            "DELETE FROM audio_cache WHERE rowid IN (
                SELECT rowid FROM audio_cache ORDER BY cached_at DESC, rowid DESC LIMIT -1 OFFSET 120
             )",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }
    // settings

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.connect()?;
        Ok(conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn save_settings(
        &self,
        values: impl IntoIterator<Item = (&'static str, Option<String>)>,
    ) -> Result<()> {
        let mut conn = self.writer();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (key, value) in values {
            if let Some(value) = value {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                    ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key, value],
                )?;
            } else {
                tx.execute("DELETE FROM settings WHERE key = ?1", [key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.writer();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        let conn = self.writer();
        conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get_setting(key).ok().flatten()?.parse().ok()
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get_setting(key)
            .ok()
            .flatten()
            .map(|v| v == "1" || v == "true")
    }

    pub fn set_bool(&self, key: &str, value: bool) -> Result<()> {
        self.set_setting(key, if value { "1" } else { "0" })
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS servers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    url TEXT NOT NULL,
    username TEXT NOT NULL,
    password TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    last_sync INTEGER
);

CREATE TABLE IF NOT EXISTS albums (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    server_id INTEGER NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL,
    name TEXT NOT NULL,
    artist TEXT NOT NULL DEFAULT '',
    year INTEGER,
    cover_id TEXT,
    song_count INTEGER NOT NULL DEFAULT 0,
    duration INTEGER NOT NULL DEFAULT 0,
    UNIQUE(server_id, remote_id)
);

CREATE TABLE IF NOT EXISTS tracks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    server_id INTEGER NOT NULL,
    remote_id TEXT NOT NULL,
    title TEXT NOT NULL,
    artist TEXT NOT NULL DEFAULT '',
    album TEXT NOT NULL DEFAULT '',
    track_number INTEGER,
    disc_number INTEGER,
    duration INTEGER NOT NULL DEFAULT 0,
    cover_id TEXT
);

CREATE INDEX IF NOT EXISTS idx_tracks_album ON tracks(album_id);
CREATE INDEX IF NOT EXISTS idx_albums_server ON albums(server_id);

CREATE TABLE IF NOT EXISTS artwork (
    server_id INTEGER NOT NULL,
    cover_id TEXT NOT NULL,
    data BLOB NOT NULL,
    fetched_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY(server_id, cover_id)
);

CREATE TABLE IF NOT EXISTS queue (
    server_id INTEGER NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    track_ids TEXT,
    PRIMARY KEY(server_id, position)
);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS moodbars (
    server_id INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    cells BLOB NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY(server_id, track_id)
);

CREATE TABLE IF NOT EXISTS audio_cache (
    server_id INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    data BLOB NOT NULL,
    size INTEGER NOT NULL,
    cached_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY(server_id, track_id)
);
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TrackData;

    fn temp_db(name: &str) -> Db {
        let dir = std::env::temp_dir().join(format!(
            "suz-test-{name}-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        Db::open(dir.join("test.sqlite3")).unwrap()
    }

    fn sample_album(remote_id: &str, title: &str) -> AlbumData {
        AlbumData {
            remote_id: remote_id.into(),
            name: title.into(),
            artist: "Artist".into(),
            year: Some(2020),
            cover_id: Some(format!("cover-{remote_id}")),
            duration: 300,
            tracks: vec![
                TrackData {
                    remote_id: format!("{remote_id}-t1"),
                    title: "One".into(),
                    artist: "Artist".into(),
                    album: title.into(),
                    track_number: Some(1),
                    disc_number: Some(1),
                    duration: 120,
                    cover_id: None,
                },
                TrackData {
                    remote_id: format!("{remote_id}-t2"),
                    title: "Two".into(),
                    artist: "Artist".into(),
                    album: title.into(),
                    track_number: Some(2),
                    disc_number: Some(1),
                    duration: 180,
                    cover_id: None,
                },
            ],
        }
    }

    #[test]
    fn sync_and_cache_writers_wait_without_blocking_readers() {
        let db = temp_db("concurrent-writes");
        let id = db
            .upsert_server("home", "http://localhost:4533", "admin", "test")
            .unwrap()
            .id;
        db.sync_library(id, &[sample_album("a", "First")]).unwrap();
        let album_id = db.load_library(id).unwrap()[0].id;
        let other = Connection::open(db.path()).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let gate = std::sync::Barrier::new(7);
        std::thread::scope(|scope| {
            for worker in 0..6 {
                let db = db.clone();
                let gate = &gate;
                scope.spawn(move || {
                    gate.wait();
                    for i in 0..4 {
                        match worker {
                            0 => db.sync_library(id, &[sample_album("a", "Updated")]),
                            1 => db.save_cached_audio(id, "track", &vec![i; 512 * 1024]),
                            2 => db.save_cover_art(id, "cover", &[i]),
                            3 => db.save_moodbar(id, "track", &[i]),
                            4 => db.save_queue(
                                id,
                                &[SavedQueueItem {
                                    album_id,
                                    tracks: None,
                                }],
                            ),
                            _ => db.save_settings([("position_ms", Some(i.to_string()))]),
                        }
                        .unwrap();
                    }
                });
            }
            gate.wait();
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert_eq!(db.load_library(id).unwrap()[0].name, "First");
            other.execute_batch("COMMIT").unwrap();
        });
        assert_eq!(db.load_library(id).unwrap()[0].name, "Updated");
        assert_eq!(db.load_cached_audio(id, "track").unwrap().unwrap()[0], 3);
        assert_eq!(db.load_cover_art(id, "cover").unwrap(), Some(vec![3]));
        assert_eq!(db.load_moodbar(id, "track").unwrap(), Some(vec![3]));
        assert_eq!(db.load_queue(id).unwrap()[0].album_id, album_id);
        assert_eq!(db.get_i64("position_ms"), Some(3));
        assert!(db.remove_server("home").unwrap());
    }

    #[test]
    fn compact_tracks_share_repeated_artists_and_keep_disc_order() {
        let db = temp_db("artists");
        let id = db
            .upsert_server("test", "http://localhost", "a", "b")
            .unwrap()
            .id;
        let mut album = sample_album("a1", "First");
        let mut guest = album.tracks[0].clone();
        guest.remote_id = "guest".into();
        guest.disc_number = Some(2);
        guest.artist = "Guest Artist".into();
        album.tracks.insert(0, guest);
        db.sync_library(id, &[album]).unwrap();
        let library = db.load_library(id).unwrap();
        let tracks = &library[0].tracks;
        assert_eq!(tracks.len(), 3);
        assert!(std::sync::Arc::ptr_eq(&tracks[0].artist, &tracks[1].artist));
        assert_eq!(&*tracks[0].artist, "Artist");
        assert_eq!(&*tracks[2].artist, "Guest Artist");
        assert_eq!(tracks[2].remote_id, "guest");
    }

    #[test]
    fn server_library_queue_and_art_roundtrip() {
        let db = temp_db("roundtrip");
        let server = db
            .upsert_server("home", "http://localhost:4533", "admin", "secret")
            .unwrap();
        db.set_active_server(Some(server.id)).unwrap();
        assert_eq!(db.active_server().unwrap().unwrap().name, "home");

        db.sync_library(
            server.id,
            &[sample_album("a1", "First"), sample_album("a2", "Second")],
        )
        .unwrap();
        assert_eq!(db.album_count(server.id).unwrap(), 2);
        assert_eq!(db.track_count(server.id).unwrap(), 4);

        let library = db.load_library(server.id).unwrap();
        assert_eq!(library.len(), 2);
        let first = library.iter().find(|a| a.remote_id == "a1").unwrap();
        assert_eq!(first.tracks.len(), 2);
        assert_eq!(first.tracks[0].title, "One");
        assert_eq!(first.display_name(), "First (2020)");

        let mut ids: Vec<_> = library
            .iter()
            .map(|a| SavedQueueItem {
                album_id: a.id,
                tracks: None,
            })
            .collect();
        ids[1].tracks = Some(vec![library[1].tracks[1].remote_id.clone()]);
        db.save_queue(server.id, &ids).unwrap();
        assert_eq!(db.load_queue(server.id).unwrap(), ids);

        db.save_cover_art(server.id, "cover-a1", b"png-bytes")
            .unwrap();
        assert_eq!(
            db.load_cover_art(server.id, "cover-a1").unwrap().unwrap(),
            b"png-bytes"
        );

        let missing = db.missing_cover_tracks(server.id, "embedded/").unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].0, "cover-a2");
        db.save_cached_audio(server.id, &missing[0].1, b"audio")
            .unwrap();
        let candidates = db.missing_cover_tracks(server.id, "embedded/").unwrap();
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0], missing[0]);
        assert!(db.load_cached_audio(server.id, "test").unwrap().is_none());
        for data in [vec![42; 513 * 1024], vec![7; 513]] {
            db.save_cached_audio(server.id, "test", &data).unwrap();
            assert!(db
                .load_cached_audio_until(server.id, "test", || true)
                .unwrap()
                .is_none());
            assert_eq!(
                db.load_cached_audio(server.id, "test").unwrap().unwrap(),
                data
            );
        }

        db.add_missing_albums(server.id, &[sample_album("a3", "Third")])
            .unwrap();
        assert_eq!(db.album_count(server.id).unwrap(), 3);
        assert_eq!(db.load_queue(server.id).unwrap(), ids);

        let first_id = first.id;
        db.sync_library(server.id, &[sample_album("a1", "First renamed")])
            .unwrap();
        let library = db.load_library(server.id).unwrap();
        assert_eq!(library.len(), 1);
        assert_eq!(library[0].id, first_id);
        assert_eq!(library[0].name, "First renamed");
        assert_eq!(
            db.load_queue(server.id).unwrap(),
            vec![SavedQueueItem {
                album_id: first_id,
                tracks: None
            }]
        );

        let writer = crate::persistence::Persistence::new(db.clone());
        writer.settings([("position_ms", Some("123".into()))]);
        writer.settings([("position_ms", Some("456".into())), ("current_album", None)]);
        writer.flush().blocking_recv().unwrap();
        assert_eq!(db.get_i64("position_ms"), Some(456));
        assert_eq!(db.get_i64("current_album"), None);

        db.set_bool("shuffled", true).unwrap();
        assert_eq!(db.get_bool("shuffled"), Some(true));
    }
}

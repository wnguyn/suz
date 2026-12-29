use anyhow::{Context as _, Result, anyhow, bail};
use futures::StreamExt;
use reqwest::Client;
use serde::Deserialize;
use serde::de::{self, Deserializer};
use tokio::sync::mpsc::UnboundedSender;
use url::Url;

use crate::model::{AlbumData, TrackData};

const API_VERSION: &str = "1.16.1";
const CLIENT_NAME: &str = "suz";
const ALBUM_PAGE_SIZE: usize = 500;
const DETAIL_CONCURRENCY: usize = 8;

#[derive(Clone)]
pub struct SubsonicClient {
    base: String,
    username: String,
    password: String,
    http: Client,
    pub transcode: bool,
    offsets: std::sync::Arc<tokio::sync::OnceCell<bool>>,
}

// A seek response is transient. Only the original stream may populate the
// track cache or be used to compute the moodbar.
pub struct OffsetSource {
    client: SubsonicClient,
    track: String,
    full_length: Option<u64>,
}

impl OffsetSource {
    pub async fn fetch(&self, seconds: u64, feed: crate::decoder::Feed) -> Result<()> {
        #[derive(Deserialize)]
        struct Extensions {
            #[serde(rename = "openSubsonicExtensions")]
            entries: Vec<Extension>,
        }
        #[derive(Deserialize)]
        struct Extension {
            name: String,
            versions: Vec<u32>,
        }
        let supported = self
            .client
            .offsets
            .get_or_try_init(|| async {
                let list: Extensions = self.client.get_json("getOpenSubsonicExtensions", &[]).await?;
                Ok::<_, anyhow::Error>(list.entries.iter().any(|e| {
                    e.name == "transcodeOffset" && e.versions.contains(&1)
                }))
            })
            .await?;
        if !supported {
            bail!("server does not support offset streaming");
        }

        let offset = seconds.to_string();
        let mut params = self.client.stream_params(&self.track);
        params.push(("timeOffset", &offset));
        let url = self.client.signed_url("stream", &params)?;
        let mut response = self
            .client
            .http
            .get(url)
            .timeout(std::time::Duration::from_secs(300))
            .send()
            .await?
            .error_for_status()?;
        // Navidrome ignores timeOffset for original files. Reject an
        // unchanged full response instead of playing it at the wrong time.
        if let Some(len) = response.content_length()
            && self.full_length.is_some_and(|full| len >= full)
        {
            bail!("server returned the entire track");
        }
        while let Some(chunk) = response.chunk().await? {
            feed.push(&chunk);
        }
        feed.finish();
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct SyncProgress {
    pub done: usize,
    pub total: usize,
    pub phase: &'static str,
}

#[derive(Debug, Deserialize)]
struct Envelope<T> {
    #[serde(rename = "subsonic-response")]
    response: Response<T>,
}

#[derive(Debug, Deserialize)]
struct Response<T> {
    status: String,
    #[serde(default)]
    error: Option<ApiError>,
    #[serde(flatten)]
    payload: T,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Default, Deserialize)]
struct EmptyPayload {}

#[derive(Debug, Default, Deserialize)]
struct AlbumListPayload {
    #[serde(rename = "albumList2", default)]
    album_list2: Option<AlbumList>,
}

#[derive(Debug, Default, Deserialize)]
struct AlbumList {
    #[serde(default)]
    album: Vec<RawAlbumSummary>,
}

#[derive(Debug, Default, Deserialize)]
struct AlbumPayload {
    #[serde(default)]
    album: Option<RawAlbum>,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawAlbumSummary {
    #[serde(default, deserialize_with = "de_string")]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default, rename = "coverArt", deserialize_with = "de_opt_string")]
    cover_art: Option<String>,
    #[serde(default)]
    year: Option<i64>,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawAlbum {
    #[serde(default, deserialize_with = "de_string")]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default, rename = "coverArt", deserialize_with = "de_opt_string")]
    cover_art: Option<String>,
    #[serde(default)]
    year: Option<i64>,
    #[serde(default)]
    duration: Option<i64>,
    #[serde(default)]
    song: Vec<RawSong>,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawSong {
    #[serde(default, deserialize_with = "de_string")]
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    album: Option<String>,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    track: Option<i64>,
    #[serde(default, rename = "discNumber")]
    disc_number: Option<i64>,
    #[serde(default)]
    duration: Option<i64>,
    #[serde(default, rename = "coverArt", deserialize_with = "de_opt_string")]
    cover_art: Option<String>,
}
// id
fn de_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        serde_json::Value::Null => Ok(String::new()),
        other => Err(de::Error::custom(format!(
            "expected string or number for id, got {other}"
        ))),
    }
}

fn de_opt_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s)),
        Some(serde_json::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(other) => Err(de::Error::custom(format!(
            "expected string or number, got {other}"
        ))),
    }
}

/// Accept `host:port`, `http://host`, URLs with a trailing slash or `/rest`.
pub fn normalize_base_url(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("server URL is empty");
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let mut url = Url::parse(&with_scheme).context("invalid server URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("server URL must use http or https");
    }
    if url.host_str().is_none() {
        bail!("server URL has no host");
    }
    let mut path = url.path().trim_end_matches('/').to_string();
    if path.ends_with("/rest") {
        path.truncate(path.len() - 5);
    }
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.as_str().trim_end_matches('/').to_string())
}

impl SubsonicClient {
    pub fn new(base_url: &str, username: &str, password: &str) -> Result<Self> {
        let base = normalize_base_url(base_url)?;
        let http = Client::builder()
            .user_agent(format!("suz/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(8))
            .read_timeout(std::time::Duration::from_secs(30))
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .context("building HTTP client")?;
        Ok(Self {
            base,
            username: username.to_string(),
            password: password.to_string(),
            http,
            transcode: false,
            offsets: Default::default(),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn salt() -> String {
        let a = rand::random::<u32>();
        let b = rand::random::<u32>();
        format!("{a:08x}{b:08x}")
    }

    fn auth_pairs(&self) -> Vec<(String, String)> {
        let salt = Self::salt();
        let digest = md5::compute(format!("{}{salt}", self.password));
        vec![
            ("u".into(), self.username.clone()),
            ("t".into(), format!("{digest:x}")),
            ("s".into(), salt),
            ("v".into(), API_VERSION.into()),
            ("c".into(), CLIENT_NAME.into()),
            ("f".into(), "json".into()),
        ]
    }

    pub fn signed_url(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<String> {
        let mut url = Url::parse(&format!("{}/rest/{}.view", self.base, endpoint))
            .with_context(|| format!("building URL for {endpoint}"))?;
        {
            let mut query = url.query_pairs_mut();
            for (key, value) in self.auth_pairs() {
                query.append_pair(&key, &value);
            }
            for (key, value) in params {
                query.append_pair(key, value);
            }
        }
        Ok(url.into())
    }

    fn api_failure<T>(response: Response<T>) -> anyhow::Error {
        match response.error {
            Some(error) if !error.message.is_empty() => {
                anyhow!("server error {}: {}", error.code, error.message)
            }
            Some(error) => anyhow!("server error {}", error.code),
            None => anyhow!("server rejected the request"),
        }
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(
        &self,
        endpoint: &str,
        params: &[(&str, &str)],
    ) -> Result<T> {
        let url = self.signed_url(endpoint, params)?;
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| anyhow!("network error: {}", error.without_url()))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| anyhow!("network error: {}", error.without_url()))?;
        if !status.is_success() {
            bail!("server returned HTTP {}", status.as_u16());
        }
        let envelope: Envelope<T> = serde_json::from_slice(&bytes)
            .map_err(|error| anyhow!("unexpected server response: {error}"))?;
        let response = envelope.response;
        if response.status != "ok" {
            return Err(Self::api_failure(response));
        }
        Ok(response.payload)
    }

    async fn get_bytes(
        &self,
        endpoint: &str,
        params: &[(&str, &str)],
        mut ready: Option<(&str, tokio::sync::oneshot::Sender<crate::decoder::Stream>)>,
    ) -> Result<bytes::Bytes> {
        // Retry transient stream failures once, before a decoder has
        // received any bytes. Never replay a partially played response.
        let mut retry = endpoint == "stream";
        let mut response = loop {
            let url = self.signed_url(endpoint, params)?;
            let mut request = self.http.get(url);
            if endpoint == "stream" {
                request = request.timeout(std::time::Duration::from_secs(300));
            }
            match request.send().await {
                Ok(response) if retry && matches!(response.status().as_u16(), 502..=504) => {}
                Err(error) if retry && (error.is_connect() || error.is_timeout()) => {}
                Ok(response) => break response,
                Err(error) => bail!("network error: {}", error.without_url()),
            }
            retry = false;
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        };
        let status = response.status();
        if !status.is_success() {
            bail!("server returned HTTP {}", status.as_u16());
        }
        let is_json = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("json"));
        let hint = response.content_length().unwrap_or(0).min(64 << 20) as usize;
        let mut data = Vec::new();
        let mut stream: Option<crate::decoder::Feed> = None;
        loop {
            let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| anyhow!("network error: {}", error.without_url()))?
            else {
                break;
            };
            if let Some(feed) = &stream {
                feed.push(&chunk);
                continue;
            }
            if data.is_empty() {
                data.reserve_exact(hint);
            }
            data.extend_from_slice(&chunk);
            if data.len() >= 4096
                && let Some((id, tx)) = ready.take()
                && crate::decoder::is_opus(&data)
                && !is_json
            {
                let source = self.transcode.then(|| OffsetSource {
                    client: self.clone(),
                    track: id.to_owned(),
                    full_length: response.content_length(),
                });
                stream = Some(crate::decoder::Stream::start(
                    tx,
                    std::mem::take(&mut data),
                    source,
                ));
            }
        }
        let bytes = stream.map_or_else(|| bytes::Bytes::from(data), crate::decoder::Feed::finish);
        if bytes.is_empty() {
            bail!("server returned an empty response");
        }
        if is_json || bytes.first() == Some(&b'{') {
            if let Ok(envelope) = serde_json::from_slice::<Envelope<EmptyPayload>>(&bytes) {
                if envelope.response.status != "ok" {
                    return Err(Self::api_failure(envelope.response));
                }
            } else if is_json {
                bail!("unexpected server response");
            }
        }
        Ok(bytes)
    }

    pub async fn ping(&self) -> Result<()> {
        let _: EmptyPayload = self.get_json("ping", &[]).await?;
        Ok(())
    }

    async fn album_list(&self, offset: usize, size: usize) -> Result<Vec<RawAlbumSummary>> {
        let offset = offset.to_string();
        let size = size.to_string();
        let payload: AlbumListPayload = self
            .get_json(
                "getAlbumList2",
                &[
                    ("type", "alphabeticalByName"),
                    ("size", &size),
                    ("offset", &offset),
                ],
            )
            .await?;
        Ok(payload
            .album_list2
            .map(|list| list.album)
            .unwrap_or_default())
    }

    pub async fn get_album(&self, album_id: &str) -> Result<AlbumData> {
        let payload: AlbumPayload = self.get_json("getAlbum", &[("id", album_id)]).await?;
        let raw = payload
            .album
            .ok_or_else(|| anyhow!("album {album_id} was not present in the response"))?;
        Ok(album_data_from_raw(raw))
    }

    pub async fn cover_art(&self, cover_id: &str, size: u32) -> Result<bytes::Bytes> {
        let size = size.to_string();
        let bytes = self
            .get_bytes("getCoverArt", &[("id", cover_id), ("size", &size)], None)
            .await?;
        anyhow::ensure!(
            !crate::db::is_vinyl_placeholder(&bytes),
            "server returned placeholder artwork"
        );
        Ok(bytes)
    }

    fn stream_params<'a>(&self, track_id: &'a str) -> Vec<(&'static str, &'a str)> {
        let mut params = vec![("id", track_id)];
        if self.transcode {
            params.extend([("format", "opus"), ("maxBitRate", "128")]);
        }
        params
    }

    pub fn audio_key(&self, track_id: &str) -> String {
        if self.transcode {
            format!("@opus128/{track_id}")
        } else {
            track_id.to_owned()
        }
    }

    pub fn stream_url(&self, track_id: &str) -> Result<String> {
        self.signed_url("stream", &self.stream_params(track_id))
    }

    pub async fn fetch_stream(&self, track_id: &str) -> Result<bytes::Bytes> {
        self.fetch_audio(track_id, None).await
    }

    pub async fn fetch_audio(
        &self,
        track_id: &str,
        ready: Option<tokio::sync::oneshot::Sender<crate::decoder::Stream>>,
    ) -> Result<bytes::Bytes> {
        self.get_bytes(
            "stream",
            &self.stream_params(track_id),
            ready.map(|tx| (track_id, tx)),
        )
        .await
    }

    pub async fn scrobble(&self, track_id: &str, submission: bool) -> Result<()> {
        let submission = if submission { "true" } else { "false" };
        let _: EmptyPayload = self
            .get_json("scrobble", &[("id", track_id), ("submission", submission)])
            .await?;
        Ok(())
    }

    pub async fn fetch_library(
        &self,
        progress: Option<UnboundedSender<SyncProgress>>,
    ) -> Result<Vec<AlbumData>> {
        self.fetch_excluding(progress, &std::collections::HashSet::new())
            .await
    }

    pub async fn fetch_excluding(
        &self,
        progress: Option<UnboundedSender<SyncProgress>>,
        known: &std::collections::HashSet<String>,
    ) -> Result<Vec<AlbumData>> {
        let mut summaries = Vec::new();
        let mut offset = 0;
        loop {
            let page = self.album_list(offset, ALBUM_PAGE_SIZE).await?;
            let count = page.len();
            summaries.extend(page.into_iter().filter(|album| !known.contains(&album.id)));
            if count < ALBUM_PAGE_SIZE {
                break;
            }
            offset += ALBUM_PAGE_SIZE;
            if offset > 1_000_000 {
                bail!("album list is unreasonably large");
            }
        }

        let total = summaries.len();
        if let Some(tx) = &progress {
            let _ = tx.send(SyncProgress {
                done: 0,
                total,
                phase: "Reading albums",
            });
        }
        if total == 0 {
            return Ok(Vec::new());
        }

        let this = self.clone();
        let stream = futures::stream::iter(summaries.into_iter().map(move |summary| {
            let client = this.clone();
            async move {
                let id = summary.id.clone();
                let name = summary.name.clone();
                client
                    .get_album(&id)
                    .await
                    .with_context(|| format!("fetching album {name:?}"))
            }
        }))
        .buffer_unordered(DETAIL_CONCURRENCY);

        futures::pin_mut!(stream);
        let mut albums = Vec::with_capacity(total);
        while let Some(result) = stream.next().await {
            let album = result?;
            albums.push(album);
            if let Some(tx) = &progress {
                let _ = tx.send(SyncProgress {
                    done: albums.len(),
                    total,
                    phase: "Reading albums",
                });
            }
        }
        Ok(albums)
    }
}

fn album_data_from_raw(raw: RawAlbum) -> AlbumData {
    let album_name = if raw.name.trim().is_empty() {
        "Untitled album".to_string()
    } else {
        raw.name.clone()
    };
    let album_artist = raw
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown Artist")
        .to_string();
    let cover_id = raw.cover_art.clone().filter(|id| !id.is_empty());
    let tracks = raw
        .song
        .iter()
        .map(|song| {
            let title = song
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Untitled")
                .to_string();
            let artist = song
                .artist
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| album_artist.clone());
            let album = song
                .album
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| album_name.clone());
            TrackData {
                remote_id: song.id.clone(),
                title,
                artist,
                album,
                track_number: song.track,
                disc_number: song.disc_number,
                duration: song.duration.unwrap_or(0).max(0) as u32,
                cover_id: song.cover_art.clone().or_else(|| cover_id.clone()),
            }
        })
        .filter(|track| !track.remote_id.is_empty())
        .collect::<Vec<_>>();

    let computed_duration: u32 = tracks.iter().map(|t| t.duration).sum();
    let duration = raw
        .duration
        .filter(|d| *d > 0)
        .map(|d| d as u32)
        .unwrap_or(computed_duration);

    AlbumData {
        remote_id: raw.id,
        name: album_name,
        artist: album_artist,
        year: raw.year,
        cover_id,
        duration,
        tracks,
    }
}

#[cfg(test)]
#[tokio::test]
async fn stream_retries_a_temporary_gateway_failure() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let client = SubsonicClient::new(&url, "test", "test").unwrap();
    let server = std::thread::spawn(move || {
        for status in ["503 Service Unavailable", "200 OK"] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&socket).read_line(&mut request).unwrap();
            assert!(request.contains("stream.view"));
            write!(socket, "HTTP/1.1 {status}\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntone").unwrap();
        }
    });
    assert_eq!(client.fetch_audio("tone", None).await.unwrap(), &b"tone"[..]);
    server.join().unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn scrobble_submits_the_remote_track_id() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let client = SubsonicClient::new(&url, "test", "test").unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&socket).read_line(&mut request).unwrap();
        assert!(request.starts_with("GET /rest/scrobble.view?"));
        assert!(request.contains("&id=track-123&submission=true "));
        let json = r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#;
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{json}", json.len()).unwrap();
    });
    client.scrobble("track-123", true).await.unwrap();
    server.join().unwrap();
}

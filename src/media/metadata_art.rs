//! Cover art embedded in the audio files themselves. Used only when the server
//! has no artwork for an album, or its artwork request fails.
use std::io::Cursor;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{Limit, MetadataOptions, MetadataRevision, StandardVisualKey};
use symphonia::core::probe::Hint;

const MAX_METADATA: usize = 1024 * 1024;
const MAX_PICTURE: usize = 8 * 1024 * 1024;

/// Return the best front-cover picture from ID3 (MP3), FLAC/Vorbis/Opus
/// comments, or MP4 `covr`. No audio samples are decoded.
pub fn extract(bytes: bytes::Bytes) -> Option<Vec<u8>> {
    let mut hint = Hint::new();
    // The server's stream endpoint usually omits an extension. Let the probe
    // inspect the magic bytes; these hints only help ID3-prefixed streams.
    if bytes.starts_with(b"ID3") {
        hint.with_extension("mp3");
    } else if bytes.starts_with(b"fLaC") {
        hint.with_extension("flac");
    } else if bytes.starts_with(b"OggS") {
        hint.with_extension("ogg");
    } else if bytes.get(4..8) == Some(b"ftyp") {
        hint.with_extension("m4a");
    }
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes.clone())), Default::default());
    let options = MetadataOptions {
        limit_metadata_bytes: Limit::Maximum(MAX_METADATA),
        limit_visual_bytes: Limit::Maximum(MAX_PICTURE),
    };
    let mut probed = symphonia::default::get_probe()
        .format(&hint, source, &Default::default(), &options)
        .ok()?;

    let mut best: Option<(u8, Vec<u8>)> = None;
    let mut consider = |revision: &MetadataRevision| {
        for visual in revision.visuals() {
            let score = match visual.usage {
                Some(StandardVisualKey::FrontCover) => 0,
                None => 1,
                Some(_) => 2,
            };
            if best.as_ref().is_some_and(|(old, _)| *old <= score) {
                continue;
            }
            let mime = visual.media_type.to_ascii_lowercase();
            if !mime.is_empty() && !mime.starts_with("image/") {
                continue;
            }
            if visual.data.is_empty() || visual.data.len() > MAX_PICTURE {
                continue;
            }
            // Validate the image header so non-image metadata never becomes a
            // permanent database fallback.
            if image::guess_format(&visual.data).is_err() {
                continue;
            }
            best = Some((score, visual.data.to_vec()));
        }
    };
    if let Some(metadata) = probed.metadata.get() {
        if let Some(revision) = metadata.current() {
            consider(revision);
        }
    }
    if let Some(revision) = probed.format.metadata().current() {
        consider(revision);
    }
    best.map(|(_, data)| data)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Minimal ID3v2.3 APIC frame followed by one silent MPEG-1 Layer III frame.
    fn tagged_mp3(picture: &[u8], kind: u8) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.extend_from_slice(b"APIC");
        let mut body = vec![0];
        body.extend_from_slice(b"image/png\0");
        body.push(kind);
        body.push(0); // empty description
        body.extend_from_slice(picture);
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(&body);
        let mut tag = b"ID3\x03\x00\x00".to_vec();
        let len = frame.len();
        tag.extend_from_slice(&[
            ((len >> 21) & 0x7f) as u8,
            ((len >> 14) & 0x7f) as u8,
            ((len >> 7) & 0x7f) as u8,
            (len & 0x7f) as u8,
        ]);
        tag.extend_from_slice(&frame);
        let mut frame = vec![0xff, 0xfb, 0x90, 0x00];
        frame.resize(417, 0);
        tag.extend_from_slice(&frame);
        tag
    }

    #[test]
    fn extracts_front_cover_and_prefers_it_over_other_pictures() {
        let mut png = Vec::new();
        let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            1,
            1,
            image::Rgba([200, 10, 30, 255]),
        ));
        image
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let other = tagged_mp3(&png, 0);
        assert!(extract(other.into()).is_some());
        let file = tagged_mp3(&png, 3);
        assert_eq!(extract(file.into()).as_deref(), Some(png.as_slice()));
    }

    #[test]
    fn rejects_junk_and_untagged_audio() {
        assert!(extract(bytes::Bytes::from_static(b"not audio")).is_none());
        assert!(
            extract(bytes::Bytes::from_static(
                b"ID3\x03\x00\x00\x00\x00\x00\x00"
            ))
            .is_none()
        );
    }
}

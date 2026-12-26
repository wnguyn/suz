use crate::moodbar::MoodbarCell;
use gpui::{Bounds, ContentMask, Pixels, RenderImage, Window, fill, hsla, px};
use std::sync::{Arc, Weak};

#[derive(Default)]
pub struct Waveform {
    source: Option<Weak<[MoodbarCell]>>,
    image: Option<Arc<RenderImage>>,
}

impl Waveform {
    pub fn update(&mut self, cells: &Arc<[MoodbarCell]>, window: &mut Window) {
        if self
            .source
            .as_ref()
            .is_some_and(|source| std::ptr::eq(source.as_ptr(), Arc::as_ptr(cells)))
        {
            return;
        }
        if let Some(old) = self.image.take() {
            let _ = window.drop_image(old);
        }
        self.source = Some(Arc::downgrade(cells));
        if !cells.is_empty() {
            self.image = Some(rasterize(cells));
        }
    }

    pub fn image(&self) -> Option<Arc<RenderImage>> {
        self.image.clone()
    }
}

fn rasterize(cells: &[MoodbarCell]) -> Arc<RenderImage> {
    const W: u32 = 1024;
    const H: u32 = 64;
    let mut bright = image::RgbaImage::new(W, H);
    let mut dim = image::RgbaImage::new(W, H);
    for x in 0..W {
        let cell = cells[x as usize * cells.len() / W as usize];
        let z = x.wrapping_mul(0x9e3779b9);
        let noise = ((z ^ (z >> 16)) & 0xffff) as f32 / 65535.;
        let amp = (0.18 + 0.82 * cell.amplitude()) * (0.86 + 0.22 * noise);
        let half = (amp.clamp(0.12, 1.) * (H / 2) as f32).round() as u32;
        for y in H / 2 - half..H / 2 + half {
            // GPUI's color atlas uses BGRA.
            bright.put_pixel(x, y, image::Rgba([cell.b, cell.g, cell.r, 245]));
            dim.put_pixel(x, y, image::Rgba([cell.b, cell.g, cell.r, 72]));
        }
    }
    Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(bright),
        image::Frame::new(dim),
    ]))
}

pub fn paint(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    image: Arc<RenderImage>,
    progress: f32,
    active: bool,
) {
    let split = bounds.size.width * if active { progress.clamp(0., 1.) } else { 1. };
    let mut played = bounds;
    played.size.width = split;
    let mut remaining = bounds;
    remaining.origin.x += split;
    remaining.size.width -= split;
    for (frame, clip) in [remaining, played].into_iter().enumerate() {
        if clip.size.width > px(0.) {
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                let _ = window.paint_image(bounds, Default::default(), image.clone(), frame, false);
            });
        }
    }
    if active {
        let mut head = bounds;
        head.origin.x += split - px(1.);
        head.size.width = px(2.);
        window.paint_quad(fill(head, hsla(0., 0., 1., 0.95)));
    }
}

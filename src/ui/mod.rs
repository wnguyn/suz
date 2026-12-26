//! Desktop integration, visual components, and motion.
pub(crate) mod assets;
#[cfg(target_os = "linux")]
pub(crate) mod desktop_icon;
mod library_canvas;
pub(crate) mod library_scroll;
pub(crate) mod motion;
pub(crate) mod theme;
pub(crate) mod track_rows;
mod views;
pub(crate) mod waveform;

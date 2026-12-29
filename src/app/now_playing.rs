//! MediaPlayer callbacks can arrive on arbitrary threads. Only the GPUI
//! thread touches the queue or publishes metadata.
use super::*;
use block2::RcBlock;
use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use std::sync::mpsc::{self, Receiver};

#[link(name = "MediaPlayer", kind = "framework")]
unsafe extern "C" {
    static MPMediaItemPropertyTitle: &'static NSString;
    static MPMediaItemPropertyArtist: &'static NSString;
    static MPMediaItemPropertyAlbumTitle: &'static NSString;
    static MPMediaItemPropertyPlaybackDuration: &'static NSString;
    static MPNowPlayingInfoPropertyElapsedPlaybackTime: &'static NSString;
    static MPNowPlayingInfoPropertyPlaybackRate: &'static NSString;
}

#[derive(Clone, Copy)]
enum Command {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
}

pub(super) struct Controls {
    rx: Receiver<Command>,
    targets: Vec<(*mut AnyObject, Retained<AnyObject>)>,
    published: Option<(u64, PlaybackState, u64, Instant)>,
}

impl Controls {
    pub(super) fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let mut targets = Vec::new();
        // SAFETY: The shared center owns its commands and their registered
        // handlers until removeTarget:. The handler returns NSInteger.
        unsafe {
            let center: *mut AnyObject = msg_send![class!(MPRemoteCommandCenter), sharedCommandCenter];
            let commands: [(*mut AnyObject, Command); 5] = [
                (msg_send![center, playCommand], Command::Play),
                (msg_send![center, pauseCommand], Command::Pause),
                (msg_send![center, togglePlayPauseCommand], Command::Toggle),
                (msg_send![center, nextTrackCommand], Command::Next),
                (msg_send![center, previousTrackCommand], Command::Previous),
            ];
            for (command, action) in commands {
                let tx = tx.clone();
                let handler = RcBlock::new(move |_: *mut AnyObject| -> isize {
                    if tx.send(action).is_ok() { 0 } else { 200 }
                });
                let _: () = msg_send![command, setEnabled: true];
                let target: Retained<AnyObject> = msg_send![command, addTargetWithHandler: &*handler];
                targets.push((command, target));
            }
        }
        Self { rx, targets, published: None }
    }

    fn clear(&mut self) {
        if self.published.take().is_some() {
            // SAFETY: nil clears the default center's optional dictionary.
            unsafe {
                let center: *mut AnyObject = msg_send![class!(MPNowPlayingInfoCenter), defaultCenter];
                let _: () = msg_send![center, setPlaybackState: 3usize];
                let _: () = msg_send![center, setNowPlayingInfo: std::ptr::null::<AnyObject>()];
            }
        }
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.clear();
        for (command, target) in self.targets.drain(..) {
            // SAFETY: Each token belongs to this command and is removed once.
            unsafe {
                let _: () = msg_send![command, removeTarget: &*target];
            }
        }
    }
}

impl SuzApp {
    pub(super) fn update_controls(&mut self, cx: &mut Context<Self>) {
        while let Ok(command) = self.controls.rx.try_recv() {
            match command {
                Command::Play => self.resume_playback(cx),
                Command::Pause => self.pause_playback(cx),
                Command::Toggle => self.toggle_playback(cx),
                Command::Next => self.next_track(cx),
                Command::Previous => self.prev_track(cx),
            }
        }
        let playing = self.status == PlaybackState::Playing;
        if !playing && self.status != PlaybackState::Paused {
            self.controls.clear();
            return;
        }
        // macOS interpolates elapsed time. Refresh on track/state changes,
        // seeks or stalls, without allocating a dictionary on every tick.
        if let Some((token, state, position, at)) = self.controls.published {
            let elapsed = if playing { at.elapsed().as_millis() as u64 } else { 0 };
            if token == self.play_token && state == self.status
                && (position + elapsed).abs_diff(self.position_ms) < 500
            {
                return;
            }
        }
        let Some((album, track, _, _)) = self.current_track_ref() else {
            self.controls.clear();
            return;
        };
        let title = NSString::from_str(&track.title);
        let artist = NSString::from_str(&track.artist);
        let album = NSString::from_str(&album.name);
        let duration = NSNumber::new_f64(self.duration_ms as f64 / 1000.);
        let position = NSNumber::new_f64(self.position_ms as f64 / 1000.);
        let rate = NSNumber::new_f64(if playing { 1. } else { 0. });
        // SAFETY: MediaPlayer exports NSString keys. The center copies the
        // dictionary and playbackState is an NSUInteger on macOS.
        unsafe {
            let info = NSDictionary::<NSString, AnyObject>::from_slices(
                &[
                    MPMediaItemPropertyTitle,
                    MPMediaItemPropertyArtist,
                    MPMediaItemPropertyAlbumTitle,
                    MPMediaItemPropertyPlaybackDuration,
                    MPNowPlayingInfoPropertyElapsedPlaybackTime,
                    MPNowPlayingInfoPropertyPlaybackRate,
                ],
                &[&title, &artist, &album, &duration, &position, &rate],
            );
            let center: *mut AnyObject = msg_send![class!(MPNowPlayingInfoCenter), defaultCenter];
            let _: () = msg_send![center, setNowPlayingInfo: &*info];
            let state = if playing { 1usize } else { 2usize };
            let _: () = msg_send![center, setPlaybackState: state];
        }
        self.controls.published = Some((self.play_token, self.status, self.position_ms, Instant::now()));
    }
}

#[cfg(test)]
#[test]
fn remote_commands_register_and_release() {
    objc2::rc::autoreleasepool(|_| {
        let controls = Controls::new();
        assert_eq!(controls.targets.len(), 5);
        for (command, _) in &controls.targets {
            // SAFETY: All registered targets belong to MPRemoteCommand.
            let enabled: bool = unsafe { msg_send![*command, isEnabled] };
            assert!(enabled);
        }
    });
}

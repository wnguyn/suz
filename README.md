# suz
very basic navidrome player (obviously vibed sorry I wasn't gonna learn GPUI)\
<img width="1675" height="1000" alt="image" src="https://github.com/user-attachments/assets/74c3d033-e003-401b-ae1e-6526c257c31b" />


## Playback

Use `:trant` to request Data Saver (Opus at 128 kbps) or `:tranf` for original audio.
An uncached Opus track can start playing while it downloads. Click, drag, or scroll
on the seek bar even before the moodbar appears. For jumps beyond the buffer,
suz requests audio at the selected time on servers that support transcodeOffset.
The full download continues for caching and the moodbar, so jumping ahead can
use extra data. Other servers resume playback when the download catches up.

Suz prepares one track ahead for gapless playback. In Data Saver this uses
the local cache on every connection and downloads ahead on detected Wi-Fi
or for a Tailscale server. Detection uses the default network interface,
`.ts.net` names and Tailscale address ranges. Tailscale can use mobile data,
and skipping a track may leave an unused download.

When the next track is ready, the player joins the decoded samples directly.
A late download, audio device interruption or silence in the recording can
still produce an audible pause.

## peformance
- it's around 150mb of usage while listening
- <= 2% cpu usage
- its not the greatest obviously but good enough tbh
- sqlite backend which is enough for my 400gbs of music
### features
- you can scroll really fast in the albums bar and it works well
- you can do :bg to change background of player w/ a fuzzy picker\
- it has the cool mood bar which works
- similar to sioyek with a : command menu for most applications, however it isn't that keyboard oriented

I didn't like all of the available subsonic players and preferred a somewhat modal ui like sioyek but not too terminal-brained.
You can install using the nix flake lol this is only here because I wanted to use this as a nix flake.


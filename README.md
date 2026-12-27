# airsplice-player

A video and music player for macOS, Linux and the Raspberry Pi 5, written in
Rust. The interface uses [GPUI](https://crates.io/crates/gpui), a
GPU-rendered Rust toolkit, with a dark look.
Decoding is done by Rust libraries and the operating system's hardware
decoders, with no FFmpeg, GStreamer or libVLC underneath.

Status: early (0.1). Tested on macOS, Linux and the Pi 5. The Windows build
has not been tested.

## Features

- **Playlist.** Drop files or folders anywhere in the window. Folders show
  as a collapsible tree and stay in sync with the disk: new files join,
  deleted ones leave. Entries show tag titles and durations.
- **Tabs.** Open files in background tabs, each paused on its first frame,
  and cut between them instantly. Up to 8.
- **External outputs.** Show the picture full screen on any number of
  displays, including the one the controls are on. Outputs come back by
  themselves when their display is reconnected.
- **Hardware decoding** on macOS and the Pi, and optional
  [GPU upscaling](#upscaling) for video smaller than the screen.
- **Audio output** to the system default or a chosen device (on Linux, any
  PipeWire or PulseAudio output, Bluetooth included). Surround AAC and Opus.
  With no output connected, video plays silently.
- **Images.** Stills show for a set time, then the playlist moves on.
  Animated GIF and WebP play and scrub like video.
- **Keyboard first**, with a command palette and a fuzzy file finder. Media
  keys and the system Now Playing view work (macOS Control Center, the
  Windows media overlay, Linux MPRIS).
- **Session restore.** The playlist, tabs, positions, volume, repeat mode
  and layout come back, paused, on the next launch.
- **Playlist files.** `.airsplice` files (YAML) save a playlist and can give
  each entry its own dissolve length.
- **Remote control** from show software over OSC, and from lighting desks
  over DMX (Art-Net or sACN), patched like a media server, or MIDI Show
  Control.
- **Sharing** the picture with other apps over [Syphon](#sharing) (macOS)
  or Spout (Windows), and the picture and sound over the network with
  OMT. All three are written in Rust against their protocols.

Seeks land on the exact time asked for. The next entry is cued in the
background, so moving on is instant. Files are opened off the window's
thread, and what goes to the outputs is timed by a thread of its own, so a
busy window does not hold up the picture on the network. Moving between entries can dissolve
instead of cutting (off by default): both keep playing while the new one
fades in and the sound crossfades, and autoplay starts it one dissolve
before the current entry ends. If playback drops frames, freezes, or
the audio drops out, a warning appears in the status bar; hover it for the
numbers.

Trouble is said in the status bar, not only in the log. An entry whose file
cannot be read to its end (a drive unplugged, a copy cut short) stops there
with the reason on screen, as an entry that cannot be opened does; the
playlist does not move on as if it had ended. While the sound output is
gone (an interface unplugged) playback carries on in time and the status
bar says the output is lost, until it is open again. A session that cannot
be saved is said too, and saving is tried again every two seconds.

## Formats

| | |
|---|---|
| Containers | MP4/MOV, Matroska/WebM, Ogg, WAV, AIFF, CAF, MP3, FLAC |
| Audio | AAC-LC (up to 5.1), MP3, FLAC, Opus (up to 7.1), Vorbis, ALAC, PCM, ADPCM. Not HE-AAC. |
| Images | PNG, JPEG, WebP; animated GIF and WebP |

| Video | macOS | Raspberry Pi 5 | Other Linux, Windows |
|---|---|---|---|
| H.264 | hardware | software | software |
| HEVC 8/10-bit | hardware | hardware | not supported |
| AV1 8/10-bit | hardware on M3 and later, otherwise software | software | software |
| VP9 | hardware (4:2:0 only) | not supported | not supported |
| VP8 | software | software | software |

When the video codec is not supported, the audio still plays and the player
says why. The info panel (Cmd/Ctrl+R) shows the decoder in use.

Stills show for 10 seconds by default (set in the settings; 0 waits until
skipped) and are decoded at the size they are shown, not their file size.
An animation plays once, or loops with repeat one; each frame shows for its
own delay, with 10 ms or less treated as 100 ms, as browsers do. Animations
keep every frame in memory for scrubbing, so ones over 1 GB decoded are
refused.

## Performance

Apple M5 Max, decode and colour conversion, multiples of real time:

| Stream | Hardware | Software |
|---|---|---|
| 4K30 H.264 | 5.9x | 1.1x |
| 4K30 HEVC 10-bit | 7.1x | |
| 1080p60 H.264 | 7.7x | 2.3x |
| 1080p30 AV1 | | 15.6x |
| 1080p30 VP8 | | 13.7x |

Raspberry Pi 5, frames per second shown on screen, in a window on a 1080p
display:

| Codec | 1080p30 | 1080p60 | 4K30 |
|---|---|---|---|
| HEVC 8/10-bit (hardware) | 30 | 60 | 30 |
| VP8 | 30 | 60 | about 20 |
| AV1 | 30 | about 57 | about 13 |
| H.264 | 30 | about 60 | about 13 |

On Linux the GPU converts 4:2:0 video to RGB as it draws it, and reads the
Pi's HEVC pictures from the decoder's own buffers. Elsewhere
software-decoded video is converted on the CPU, at half or quarter size
when every window showing it is that much smaller, so 4K in a 1080p window
costs a quarter of the conversion work.

Software H.264 decodes two sections of the stream at once (a section runs
from one IDR picture to the next) where there are cores to spare, holding
the frames decoded early in memory. When
the CPU cannot keep up, the player skips frames nothing else depends on,
then jumps to the next keyframe; audio never waits for video.

## Upscaling

When a video is smaller than the screen (a 1080p file on a 4K display or
projector), the player can scale it up on the GPU instead of leaving it to
the display's bilinear stretch. It is off by default; switch it on in the
settings, which name the upscaler in use.

| GPU | Upscaler |
|---|---|
| Macs that support MetalFX, including all Apple silicon | MetalFX spatial upscaling |
| Any other (Vulkan, Direct3D 12 or Metal), including the Pi | AMD FSR 1 (EASU, then RCAS sharpening), as wgpu compute shaders |
| None, or a software renderer | none |

Both rebuild each frame from its own pixels and sharpen edges without
inventing detail. On an image halved and scaled back up, both score about
30 dB PSNR against the original, against 25.5 dB for bilinear.

Frames grow at most 2x per side, only when that gains at least 10%, up to
the largest window showing the video. If upscaling takes over half a frame's
time for 10 frames in a row, it turns off for that file and the info panel
says so.

Time per frame on an M5 Max, including copies to and from the GPU
(`cargo run --release --example bench_upscale`); not yet measured elsewhere:

| Size | MetalFX | FSR 1 (on Metal) |
|---|---|---|
| 720p to 1440p | 1.5 ms | 1.5 ms |
| 1080p to 2160p | 2.7 ms | 3.2 ms |

## Building

The Rust version is pinned in `rust-toolchain.toml` (with rustup, run
`rustup toolchain install` once in the checkout).

```sh
cargo run --release -- [files or folders...]
```

- **macOS:** Xcode command line tools (not the Metal Toolchain; shaders
  compile at launch).
- **Linux:** a C++ compiler, libclang, and development packages for ALSA,
  fontconfig, freetype, Wayland, X11/xcb, xkbcommon and Vulkan. On Debian
  and Ubuntu:

  ```sh
  sudo apt install build-essential libclang-dev libasound2-dev \
    libfontconfig-dev libfreetype-dev libwayland-dev libx11-xcb-dev \
    libxkbcommon-x11-dev libxcb1-dev libvulkan-dev
  ```

- **Windows:** Visual Studio Build Tools with the C++ workload.

### Raspberry Pi

The player runs on 64-bit Raspberry Pi OS with the desktop. Building on the
Pi takes close to an hour, so `cargo xtask pi` builds it in Docker on
another machine (natively on an ARM Mac). It does not connect to the Pi;
copy the result over yourself:

```sh
cargo xtask pi   # the app, in target/pi/airsplice-player
scp target/pi/airsplice-player pi@raspberrypi:
```

To have it in the desktop's menu with its icon, copy the package instead,
which installs into `~/.local`:

```sh
scp -r target/pi/package/* pi@raspberrypi:.local/
```

`cargo xtask pi-tests` packs the test suite and its fixtures into
`target/pi/airsplice-player-tests.tar.gz`, and prints how to unpack and run
it on the Pi. The tests find their fixtures by absolute path, so it must be
unpacked at `/home/pi/airsplice-player`, or the path given with `--dir`.

Hardware HEVC uses the Pi's V4L2 stateless decoder (`rpi-hevc-dec`). Only
the Pi 5 has been tested; the Pi 4 has the same decoder and may work.

## Using it

| Action | macOS | Linux, Windows |
|---|---|---|
| Play / pause | Space or K | Space or K |
| Seek 5 s back / forward | Left / Right, or J / L | Left / Right, or J / L |
| Volume | Up / Down | Up / Down |
| Mute | M | M |
| Previous / next | P / N, or Cmd+Left / Right | P / N, or Ctrl+Left / Right |
| Repeat off / all / one | R | R |
| Full screen | F, or double-click the video | F, or double-click the video |
| External outputs on / off | Cmd+Shift+F | Ctrl+Shift+F |
| Open files | Cmd+O | Ctrl+O |
| Save playlist | Cmd+S | Ctrl+S |
| Find in playlist | Cmd+P | Ctrl+P |
| Command palette | Cmd+Shift+P | Ctrl+Shift+P |
| Playlist / info panel | Cmd+B / Cmd+R | Ctrl+B / Ctrl+R |
| Settings | Cmd+, | Ctrl+, |
| Stop (closes the tab) | Cmd+. | Ctrl+. |
| Open in a new tab | Cmd+click, or Cmd+Enter in the finder | Ctrl+click, or Ctrl+Enter |
| Next / previous tab | Ctrl+Tab / Ctrl+Shift+Tab, or Cmd+Shift+] / [ | Ctrl+Tab / Ctrl+Shift+Tab, or Ctrl+Shift+] / [ |
| Close tab | Cmd+W | Ctrl+W |
| Tab 1 to 8 / last tab | Cmd+1 to 8 / Cmd+9 | Ctrl+1 to 8 / Ctrl+9 |

The settings have three tabs, picked on the left (Tab and Shift+Tab step
through them): Playback for upscaling, how long stills show, and the
dissolve and its length; Outputs for the external displays and the audio
output; and Remote for [remote control](#remote-control). Autoplay, in the playlist pane, moves on to the next
entry when one ends; repeat all loops the playlist and repeat one the entry.
Drag the playlist's right edge to resize it (double-click to reset).

Playing an entry uses the current tab. Opening it in a new tab (or with its
+ button) loads it in the background, paused. Switching tabs while playing
keeps playing in the new tab and pauses the old one where it was.

Files given on the command line replace the saved playlist. The session is
kept in `airsplice-player/session.json` in the platform's config directory
(`~/Library/Application Support`, `~/.config` or `%APPDATA%`). Playlist
entries whose files are not there at launch (a drive not plugged in yet)
stay in the playlist and in the session; the status bar says how many were
not found, and one says so when it is played.

The session file names its version (`"version": 1`); one written before it
did still opens. A session file that cannot be read, or that a newer version
of the player wrote, is not opened and not written over: it is renamed
beside itself (`session.rejected.json`, then `session.rejected-2.json`), the
player starts with nothing open, and the status bar says so and names the
file until the player is closed.

- `AIRSPLICE_PLAYER_SOFTWARE_VIDEO=1` turns off hardware video decoding.
- `RUST_LOG=airsplice_player=debug` logs why hardware decoding was skipped,
  decode errors, and the frame rate shown.

### Playlist files

Save Playlist writes the playlist to an `.airsplice` file. Opening one
(Cmd/Ctrl+O, or dropping it on the window) adds its entries; on the
command line they replace the saved playlist. An entry can have its own dissolve length, which applies whether
or not the dissolve setting is on; entries without one follow the setting.
Set it for the clip on screen with the button beside repeat (Cut,
Dissolve with its length, or Use setting), or in the file.

Saving happens in the background, so the window and the output keep running
while it does. Tools that save the same show at the same moment take turns;
if another tool still has the file after 5 seconds, the status bar says so
and nothing is written.

```yaml
version: 1
player:
  version: 1
  playlist:
    dissolve: 1        # seconds, for entries without their own
    entries:
    - intro.mp4
    - path: slides/title.png
      dissolve: 2.5    # into this entry
    - path: talk.mp4
      dissolve: 0      # cuts
```

Relative paths are from the file's folder. Entries whose files are missing
are skipped (the status bar says how many), and saving leaves them out.
Saving rewrites the file without its comments but keeps what other
Airsplice tools wrote in it.

**One file for the whole show.** Every Airsplice tool reads and writes
`.airsplice` files: this playlist under `player`, the graphics project
under `graphics`, the lighting show under `lighting` and the monitors
under `display`. Each tool opens its own section and keeps the others
(and any key it does not know) when it saves, so one file carries the
whole show and can be opened in every tool. The file and each section
have a `version`; a section from a newer version is refused rather than
misread, and a file without a playlist in it is not opened. The format is
described in [airsplice-common's `crates/file`](https://github.com/airsplice/common/blob/main/crates/file/README.md).

### Remote control

OSC, DMX and MIDI Show Control are off until switched on in the settings
(the Remote tab), since each opens a network port or the MIDI inputs. A clip played from a remote starts from its beginning and
comes in with its own transition, as if picked in the playlist. Clips are
numbered by their place in the playlist, from 1. The settings say when
something is being received, or why a port could not be opened.

Switching a remote on turns Autoplay off, so each entry stops at its end
and waits for the remote. Autoplay can be turned back on, but the next
command from a remote turns it off again.

**OSC** listens on UDP port 8000 unless set otherwise:

| Address | Arguments | Does |
|---|---|---|
| `/airsplice/clip/<n>` | none | plays clip n |
| `/airsplice/clip` | n | plays clip n |
| `/airsplice/play`, `/airsplice/pause`, `/airsplice/stop` | none | play (resume), pause, stop (black) |
| `/airsplice/next`, `/airsplice/previous` | none | the next or previous clip |
| `/airsplice/intensity`, `/airsplice/volume` | 0 to 1 | picture level (0 is black), volume |
| `/airsplice/mode` | `playlist`, `hold`, `loop` or `black` | how clips end, as on the DMX control channel |

Control surfaces send 1 when a button is pressed and 0 when it is released;
the 0 is ignored, so a button can send to any address that takes no
arguments.

**DMX** comes over Art-Net (universes from 0) or sACN (universes from 1,
multicast or unicast). Patch the player like a media server, at a start
address in one universe. Its channels, in this order, each only when
switched on in the settings. Each shows its channel number and the level
the desk is sending, and its ? describes its values:

| Channel | Levels |
|---|---|
| Clip | 0 no clip; 1 to 255 that clip. With two channels (coarse, fine), 1 to 65535 |
| Control | play mode, pause and stop (below) |
| Intensity | 0 black to 255 full |
| Volume | 0 silent to 255 full |

| Control | Does |
|---|---|
| 0 to 9 | clips end as the playlist's autoplay and repeat say |
| 10 to 49 | play once, hold the last frame |
| 50 to 89 | loop the clip |
| 90 to 129 | play once, then black |
| 130 to 169 | pause, holding the frame |
| 170 to 209 | stop: black |
| 210 to 255 | reserved (no change) |

Set the clip channel to snap in the desk's profile: a new level plays its
clip at once, so a fade through levels would play each clip it passes.
Sending the same clip again does nothing; to restart it, go through Stop or
clip 0. When the player starts listening it takes up the levels the desk is
holding, and when the desk goes quiet it keeps the last ones. With sACN,
the highest priority source is followed and a backup at a lower priority
takes over when it goes quiet. Play mode and intensity set from a remote
show in the status bar.

**MIDI Show Control** is heard on every MIDI input, network MIDI sessions
included, and inputs plugged in later are picked up within a second. The
player answers its device ID (0 to 111, 1 unless set otherwise) and the
all-call (127), in any command format or only video ones. A cue number is a
clip's place in the playlist, so only whole numbers fire (`3` or `3.0`);
cue lists and paths are not used. The settings show the inputs heard and
the last message.

| Command | Does |
|---|---|
| GO n | plays clip n |
| GO, no cue number | the next clip |
| TIMED GO | as GO (the time is not used) |
| STOP | pause |
| RESUME | play (resume) |
| LOAD n | cues clip n, paused on its first frame |
| ALL OFF, RESET, GO OFF | stop: black |

### Sharing

Settings > Outputs > Sharing sends what is on screen to other apps:

| Output | Reaches | Carries |
|---|---|---|
| Syphon (macOS) | apps on this Mac | picture |
| Spout (Windows) | apps on this PC | picture |
| OMT | receivers on the network ([Open Media Transport](https://openmediatransport.org)), listed as `HOSTNAME (Airsplice Player)` | picture and sound |

The picture is composed at the size chosen there (1280×720, 1920×1080 or
3840×2160): the playlist entry fitted inside it, black around a picture of
another shape, dissolves and a remote's intensity included, as the
audience sees it. While a sharing output is on, video is decoded at that
size at least. OMT's sound is what the speakers play, after volume and
mute, kept in step with the picture.

A picture with transparency (PNG, WebP, GIF) is sent with it, around it
too: the bars are clear rather than black, and a remote's intensity fades
it out. Syphon and Spout carry it as BGRA, OMT as VMX's alpha plane.
Video is always opaque.

Each output is listed under the playlist's name, typed in the Sharing
section and saved in the playlist file, or "Airsplice Player" when it has
none. When several players on one computer share under the same name, the
later ones are numbered ("Stage Left 2") so receivers can tell them apart;
the Sharing section says which name this one uses.

Syphon writes the picture's bottom row first, the convention Syphon
clients follow. OMT listens on the first free TCP port from 6400 and
announces itself over DNS-SD; receivers can also connect to
`omt://host:port`. Its video is encoded with VMX, OMT's codec, at the
bitrate libvmx aims for: about 100 Mbit/s for 1080p at 30 frames a second
and 200 at 60, so it wants a wired network. A receiver on a slower link
gets fewer pictures a second, not a smaller stream.

## Why not FFmpeg

FFmpeg plays nearly everything and is the usual base for a player. This one
uses Rust libraries instead. Demuxers and decoders parse untrusted input,
the code where C media libraries have had most of their memory-safety bugs;
here containers, audio, AV1 and HEVC headers are parsed in Rust. Every
dependency is a Cargo crate, so there is no system FFmpeg to match, and a
Pi build is one `cargo build` in a container. And the player drives the
hardware decoders itself (VideoToolbox, the V4L2 request API), so frame
timing, reordering and colour conversion are under its control.

| Role | Crate |
|---|---|
| UI | [gpui](https://crates.io/crates/gpui) |
| Containers, most audio codecs | [symphonia](https://github.com/pdeljanov/Symphonia) |
| Opus | [ropus](https://github.com/0x4D44/ropus), a Rust port of libopus |
| AV1 | [rav1d](https://github.com/memorysafety/rav1d), a Rust port of dav1d |
| Audio output, resampling | [cpal](https://github.com/RustAudio/cpal), [rubato](https://github.com/HEnquist/rubato) |
| macOS hardware video | VideoToolbox through [objc2](https://github.com/madsmtm/objc2) |
| Pi hardware video | own V4L2 request-API backend, with [v4l2r](https://github.com/Gnurou/v4l2r) and the [cros-codecs](https://github.com/chromeos/cros-codecs) HEVC parser |
| Images | [image](https://github.com/image-rs/image), [gif](https://github.com/image-rs/image-gif) |
| Media keys, Now Playing | [souvlaki](https://github.com/Sinono3/souvlaki) |
| Upscaling | MetalFX through objc2; [wgpu](https://github.com/gfx-rs/wgpu) running a WGSL port of FSR 1 |
| Syphon | own server on CoreFoundation and IOSurface, following the [Syphon framework](https://github.com/Syphon/Syphon-Framework) (BSD) |
| Spout | own sender on Direct3D 11 through [windows](https://github.com/microsoft/windows-rs) (`crates/spout` in [airsplice-common](https://github.com/airsplice/common)), following the [Spout SDK](https://github.com/leadedge/Spout2) by Lynn Jarvis (BSD 2-Clause) |
| OMT | own sender and VMX encoder, ported from [libomtnet and libvmx](https://github.com/openmediatransport) (MIT, Copyright (c) 2025 Open Media Transport Contributors); DNS-SD through [mdns-sd](https://github.com/keepsimple1/mdns-sd) |

Two parts are not Rust: software H.264 uses Cisco's
[OpenH264](https://github.com/cisco/openh264) (C++, built from bundled
source), as there is no production-ready Rust H.264 decoder, and hardware
decoding runs in the operating system's drivers.

The cost is coverage: FFmpeg decodes far more formats, and some of these
crates are young. The workarounds are listed under
[Upstream issues](docs/development.md#upstream-issues-and-vendor-patches).

## Known limitations

- No hardware video decoding on Windows (Media Foundation), on Linux PCs
  (VA-API), or for H.264 on the Pi 4. HEVC and VP9 files play audio only
  there.
- 4K HEVC full screen on a 4K display ran at about 18 fps on the Pi 5 when
  last measured.
- 1080p60 H.264 on the Pi 5 uses about 800 MB of memory, most of it frames
  decoded ahead, and still skips a few frames in its heaviest passages and
  in the first seconds of a file.
- On macOS and Windows, upscaled frames make a round trip through the GPU,
  because GPUI draws video from main memory there: upload, upscale, read
  back, upload again. That is cheap with unified memory (Apple silicon) and
  costs bus bandwidth on discrete GPUs. On Linux 4:2:0 video is upscaled
  where it is drawn.
- Through PulseAudio's ALSA plugin, used only when the app cannot reach the
  sound server directly, sound can start about 2 s late (video waits, so
  sync is kept).
- DMX from two sources at once is not merged: two Art-Net desks, or two
  sACN sources at the same priority, take turns, the latest packet winning.
- MIDI Show Control on Windows (WinMM) has not been built or run: CI is off
  and the Windows build cannot be cross-checked from a Mac.
- Spout has been type-checked for Windows but not run: sharing a texture
  between processes needs Windows and a GPU.
- Syphon has been checked against the protocol and a framework-free
  client, not yet by eye in other apps.
- OMT sends 8-bit video, and does not act on a receiver's tally or
  quality requests.
- On the Pi 5, 1080p60 H.264 with an OMT receiver connected needs more
  than its four cores give: the screen showed about 52 frames a second
  when measured. At 30 frames a second nothing is lost.

## Development

[docs/development.md](docs/development.md) has the commands, the gates
before a push, what the tests cover, the release process, conventions and
the upstream issues worked around in `vendor/`.
[docs/architecture.md](docs/architecture.md) describes the layers, the
threads, how frames, sound and remote commands flow, and the module map.

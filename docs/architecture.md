# Architecture

airsplice-player is one Rust crate (the app and its library) and two
standalone crates, built as one Cargo workspace. The UI is GPUI, a
GPU-rendered UI framework; decoding is pure Rust where a production-quality decoder exists,
and the OS or a bundled C library where it does not.

## Layers

| Layer | Path | What it is |
|---|---|---|
| media | `src/media/` | The playback engine: demuxing, decoding, audio output and the clock, A/V sync, stills, upscaling. Knows nothing of windows. |
| remote | `src/remote/` | Remote control: OSC, Art-Net and sACN (DMX), and MIDI Show Control listeners that turn packets into commands. |
| remote messages | airsplice-common | OSC read and written, and MIDI Show Control read (`crates/remote`); MIDI inputs through CoreMIDI, the ALSA sequencer and WinMM (`crates/midi`). |
| output | `src/output/` | Sharing: the mixer that composes what is on screen at a fixed size, and the Syphon, Spout and OMT outputs it feeds. |
| omt | airsplice-common | OMT: sending, receiving, DNS-SD discovery, and the VMX encoder and decoder. |
| syphon | airsplice-common | Syphon (macOS): a server, a client and the directory of servers, on CoreFoundation and IOSurface alone. |
| spout | airsplice-common | Spout (Windows): a sender and a receiver, on Direct3D 11 and Win32 alone. |
| ui | `src/ui/` | The window: views, models, key bindings, the session file, OS media controls, output windows. |
| file | airsplice-common | `.airsplice` files, the YAML documents Airsplice tools share. |
| vp8 | `crates/vp8/` | A pure-Rust VP8 decoder, bit-exact with libvpx. |
| vendor | `vendor/` | Patched copies of upstream crates, wired in with `[patch.crates-io]`; each has a `PATCHED.md` saying what changed and why. The patched GPUI, blade-graphics and xattr are in airsplice-common, shared with the other tools. |
| xtask | `xtask/` | `cargo xtask`: the Docker builds and tests for Linux and the Raspberry Pi, and a tool that sends remote control to a running player. Icons and packages are drawn and built by airsplice-common's `airsplice-package`. |

`src/main.rs` opens the window; everything else is in the library
(`src/lib.rs`), so tests, examples and the Pi test bundle use the same code.

### Dependency rules

- `media` and `remote` never depend on `ui`. Nothing under them names
  `crate::ui`. The UI holds each open file as a `media::Engine` (see
  "The engine seam" below) and receives remote commands as values
  (`remote::Event`, `remote::Command`).
- `media` and `remote` do not depend on each other.
- `media` names one GPUI type, on Linux only: `gpui::YuvImage`, the
  picture GPUI draws from a hardware decoder's buffer in place
  (`media::Picture::Lent`). The Pi's V4L2 HEVC decoder makes it, so its
  buffer type (`hevc::v4l2::Tiled`) is private to that module; the UI
  hands the image to GPUI as it is, and reads it back on the CPU for the
  outputs through `media::video::lent_bgra` and `lent_nv12`. Nothing in
  `ui` names a V4L2 type.
- `output` depends on `media` for the sound bus (`media::bus`) only, and
  never on `ui`. The UI hands it pictures as `output::Pixels`.
- The file format, OMT, Syphon and Spout are crates of
  [airsplice-common](https://github.com/airsplice/common), taken by tag, as the other Airsplice tools
  take them. `crates/vp8` stands alone: it depends on nothing in this
  repository.
- `xtask` is not a default workspace member; plain `cargo test` does not
  build it. Its tests that read remote packets back use the player's own
  parsers from `airsplice_player::remote`.

## Threads

| Thread | Started by | Does |
|---|---|---|
| UI (main) | GPUI | Runs every view and model. A ticker task on it wakes every few milliseconds (5 ms while video plays, 33 ms for sound only, 16 ms paused, 100 ms with nothing open, 8 ms during a dissolve) and calls `MediaPlayer::tick`, which hands the presenter what is on air and takes in what it has done. While video plays in a window the display is refreshing, the window picks its frame at each refresh (`MediaPlayer::refreshed`). Nothing sent to the outputs waits for this thread. |
| presenter | `ui::presenter::Presenter` | While a file is on screen: takes each of its decoded frames as the file's clock says its time is coming (up to 24 ms ahead), starts the clock once the first frame is decoded, hands the mixer the scene stamped with the moment it is due, and steps a dissolve (the picture's opacity, and the equal-power crossfade of the two files' sound). Sleeps until the next frame's time is near: at most 4 ms while video plays, 5 ms paused. A dissolve's picture moves on with each frame, or every 16 ms between two stills; its sound is stepped every time the thread wakes. Frames more than a frame overdue (a clock that ran on, a decoder catching up) are taken no faster than the film runs, the newest that is due each time. |
| background executor | GPUI | Opens the entry a play command asked for, the entry preloaded and every tab's file (`ui::app::opening`); probes new playlist entries; reads what is added to the playlist (playlist files, folders); writes playlist files and the session; lists the sound devices for the settings. |
| demux | `Player::open_sized` | Reads packets from the file, decodes audio and queues it for the device, and forwards video packets to the video thread. Seeks happen here. |
| audio callback | cpal (CoreAudio, WASAPI, PulseAudio or ALSA) | Drains the audio queue into the device and advances the playback clock from the samples actually played. Never sleeps on a lock (see Sound, below). |
| `audio-supervisor` | `media::audio::AudioOutput::open` | One per open output, for as long as it is open. Watches for the device or sound server going away; from then on plays the queue to nothing in real time, so the clock, the meters and the sound bus carry on, and tries the output again once a second until a stream has taken over. |
| `audio-reopen` | the audio supervisor | Lives for one try at opening the lost output again: finding a device can take a while, and the supervisor must keep playing the queue meanwhile. |
| `audio-close` | `media::audio` | Lives for the closing of one stream whose device went away: closing it can wait for ever on a sound server that no longer answers. |
| video (`video-decode`) | `Player::open_sized` | Decodes video packets (software decoders, VideoToolbox, or V4L2 on the Pi), converts to BGRA (on Linux 4:2:0 video stays as it is, for the GPU to convert), upscales when switched on, and keeps a small PTS-ordered frame queue. Skips to a keyframe when it falls too far behind the clock. |
| `video-section-{n}` | `media::video::sections` | Software H.264 on a machine with cores to spare: several decoders (one core is left for the rest of playback), each on a thread of its own, work on a section of the stream each (from one IDR picture to the next), ahead of the video thread, which takes their frames in order. |
| `v4l2-hevc` | `media::video::hevc::v4l2` | On the Raspberry Pi: owns the V4L2 stateless HEVC decoder's devices and buffers. The video thread sends it packets and takes frames back over channels. |
| decoder pools | rav1d | AV1 is decoded on rav1d's own worker threads, up to 8, for as long as the decoder lives. |
| picture | `Player::open_picture` | For stills and animated GIFs, in place of the demux and video threads: decodes the picture at the size it is shown and feeds its frames into the same queue, timed by the wall clock. |
| remote listeners | `Remote::start` | One per listener switched on (`remote-osc`, `remote-dmx`, and a MIDI thread for MSC). Each parses packets and puts `Event`s in the bounded queue to the app (`remote::Events`). |
| folder scan | `ui::folders` | Rescans a followed folder on a worker thread once it has been quiet; the UI collects the result on its next tick. |
| `folder-watch` | `ui::folders` | Lives for one change of the folders followed: lets the old watcher go and sets the new one up (on Linux one inotify watch per folder under each root, so a large tree takes a while). `Folders::poll` takes the watcher in when it is ready and rescans once, for what changed meanwhile. |
| folder watcher | `notify` (FSEvents, inotify, ReadDirectoryChangesW) | While folders are followed: the OS's change notifications arrive on the watcher's own thread, which only notes the time of the last one for `Folders::poll`. |
| upscale probe | `media::upscale::warm_up` | Finds the GPU upscaler at launch, so the settings can name it. |
| output mixer | `output::Mixer` | While a sharing output is on: composes each new scene at the canvas size, holds each picture until 80 ms after it is due to go with the sound, takes the sound from the bus, and passes both on. |
| output setup | `output::Mixer` | Opens every output that is started (Syphon waits for its server, OMT binds a port and announces itself) and closes those that were stopped (OMT says goodbye on the network and waits over a second to be heard), in the order asked, so one started while another is closing gets the name and port the old one let go of. Whoever started, stopped or renamed an output does not wait. |
| remote setup | `ui::app::remote` | Lives for one restart of the remote listeners: stops the old ones (joining their threads, which frees their ports), then starts the new ones, which for MIDI can wait up to 5 s for the system. The window's tick takes the new listeners in when they are ready. |
| one per output | `output::Mixer::start` | Each output (Syphon, Spout, OMT) works on its own thread behind a short queue. One that is behind misses pictures, but never the last: that one waits with the mixer for room, since it may be all there is for a long while (a film that cuts to a still). |
| syphon | `output::syphon` | The server's message port. Announce requests arrive on the main thread's run loop (GPUI's). One more thread per client sends it messages. |
| omt | `output::omt` | Accepts receivers; each connection has a reader (commands) and a writer (frames, from a short queue). |
| mdns-sd | airsplice-common's `crates/omt` | While the OMT output is on: the DNS-SD daemon that announces the sender on the network. |
| rayon pool | rayon | The global pool, one thread per core, started on first use: colour conversion and scaling of decoded frames (`media::video::yuv`, `hevc::col128`) and composing the outputs' canvas (`output::compose`, `output::video`) split their rows across it. Callers wait for their rows, so the work is the caller's; the pool lives until the process ends. |

### How threads end

There are three styles, and which one a thread has decides what waits for
it.

- **Detached, told to stop.** The engine's threads (demux, video,
  picture) and `v4l2-hevc` are never joined. Dropping the `Player` sets a
  stop flag and wakes them, or closes the channel they read from, and each
  ends at its next turn. Closing a file therefore never holds up the
  window, and a thread may outlive its `Player` by a moment.
  `audio-reopen`, `audio-close`, `folder-scan`, `folder-watch`, `remote-setup` and
  `upscale-probe` are detached too: each does one job and ends.
- **Joined on drop.** The presenter, the mixer, each output's thread, the
  output setup thread, OMT's and Syphon's threads, the remote listeners
  (`remote-osc`, `remote-dmx`), the `video-section-{n}` workers and the
  audio supervisor are joined by the drop of what owns them. Where that
  can take time it is not done on the window's thread: outputs are closed
  on the output setup thread, listeners on `remote-setup`. The audio
  supervisor wakes at once to be joined, and the sections end with their
  decoder on the video thread. At quit the mixer waits for every output
  to close, so each says goodbye on the network.
- **Never ending.** `remote-msc`, once MIDI Show Control has been switched
  on, lives until the process ends: CoreMIDI tells a process about new
  inputs on the run loop of the thread that first opened MIDI, so the
  thread cannot be replaced. With no listener it lets its inputs go and
  idles. The rayon pool and the notify watcher's back end also last as
  long as the process (the watcher itself is dropped with the last
  followed folder).

### When a thread dies

The demux, video and picture threads each hold a guard
(`Shared::watch`). If one panics, the guard's drop records an error on the
player and marks it dead: `Player::error` says which thread failed,
`Player::failed` is true and `Player::is_finished` is true from then on.
The window treats that as it treats a file that could not be read to its
end: the entry is held, paused, with the error on screen, and the playlist
does not move on. The locks the window, the presenter and the audio
callback take afterwards are taken with `media::held`, which does not
panic on a lock poisoned by the dead thread.

The presenter's thread, the mixer's and each output's hold a guard of the
same kind, and their locks are taken with `media::held` too:

- If the presenter's thread dies, `Presenter::failed` is true. Nothing
  takes frames from then on, so the window's tick pauses the file on
  screen and the status bar says that playback stopped and the player
  must be opened again. The thread is not started again.
- If an output's thread dies (a panic in Syphon, Spout or OMT code),
  `Mixer::died` names it. The output is taken out and closed, the others
  carry on, the status bar says which output stopped, and the settings
  show it against that output. Switching it off and on starts it afresh.
- If the mixer's thread dies, `Mixer::died` names every output that was
  running; all are closed and said the same way. The next output switched
  on starts a new mixer thread.

`Sharing::poll` asks `Mixer::died` at every tick. A thread that stalls
without dying is not noticed, and the setup threads, the remote listeners
and the audio supervisor are not watched.

Seeking is driven by a generation counter: the UI bumps it and resets the
clock at once; every sample and frame carries the generation it was
decoded for and is dropped if stale. No thread has to acknowledge a seek,
so a seek cannot deadlock against a full queue while paused. A seek (on
the UI thread) and a take of a frame (on the presenter's) each run whole,
under one lock, so a take never sees half a seek.

### What waits for the window, and what does not

The window's thread can stall: a slow draw, a dialog, a tab being opened.
What is sent to the outputs is kept in time without it:

- Sound for the outputs comes from the audio callback by way of the bus.
- The picture comes from the presenter's thread. The window publishes what
  is on air (`Show::publish`: the file on screen, the one it is
  dissolving from, intensity, volume) whenever that changes and at every
  tick; from then on the presenter needs nothing from it.
- A dissolve, once begun, runs to its end on the presenter's thread: the
  opacity the outputs get and both files' sound levels.

These still wait for the window's thread, so a stall delays them by its
length: carrying out a key or a remote's command; noticing that an entry
has ended and acting on it (moving on, a remote's Loop or Black, starting
the dissolve one length before the end); closing the outgoing file after
a dissolve (it is silent and off the outputs by then); and anything the
window itself draws.

## How things reach the screen and speakers

**Sound.** The demux thread decodes audio packets, converts them to the
device's channel layout and rate, and queues them. The cpal callback plays
from that queue and moves the clock on. Volume, mute and the dissolve's
crossfade are applied on the way out. The info panel's level meters read
the peaks the callback records.

The callback never sleeps on a lock. The queue's lock (`AudioState`) is
shared with the window, the presenter and the demux and video threads, all
of which hold it for a few assignments or one copy of a packet's samples
into room reserved when the output opened. The callback tries it for at
most a millisecond (`media::held_briefly`); if it is still held then (its
holder was taken off its processor), that block is silence, the queue and
the clock are left as they were, and it is counted with the dropouts. The
sound bus is taken the same way, and a block that cannot be added is left
out of what the outputs get. The mixer makes room for what it takes from
the bus before it takes the lock.

Converting sound to the device's rate and layout (`media::audio::Converter`,
on the demux thread, or on the device's thread when a lost output came
back on a device of another rate) asks for no memory once under way: the
resampler writes each chunk into a buffer made with the converter, and
the other buffers keep the size they grew to.

**Pictures.** The video thread (or the picture thread) puts decoded
frames in a queue ordered by presentation time. For the file on screen the
presenter's thread takes them (`media::Source::take`): the newest whose
time has come by the file's clock, older ones dropped, or else the next
one once it is due within 24 ms. Each becomes a `ui::frame::Frame` (a GPUI
`RenderImage`, or on Linux 4:2:0 planes the GPU converts as it draws) and
is kept with the few before it. The window shows what was taken there:
while video plays, a callback GPUI runs at each display refresh
(`MediaPlayer::refreshed`, which calls `Show::refreshed`) asks the presenter for the newest of those
frames due by the window's cut-off (`Presenter::pull`), and
`ui::app::pacing` moves that cut-off so a frame due right at a refresh is
not sometimes early and sometimes late. Paused, or in a window the display
is not refreshing, the show's part of the tick (`Show::advance`) asks instead. The frame is stored
in the on-screen `Loaded`, and the show notifies the view, which observes it; the draw in the same
refresh puts it on the stage. Output windows on other displays read the
same images through `Show::layers` (they observe the show too), so every screen shows the same
frame. During a dissolve there are two layers, the outgoing picture under
the incoming one. A window that stops asking holds nothing up: the frames
are taken all the same.

Files that are not on screen (background tabs, the entry preloaded) are
paused; the tick picks up the frame each is cued on.

Video is decoded no larger than the biggest window showing it: the tick
passes that size to the player, so decoders that convert on the CPU skip
pixels nobody would see, and upscaling stops there.

**Opening.** An entry asked for (a key, a click, a remote's Play) is
opened on GPUI's background executor from an `OpenSpec`
(`ui::app::opening`): reading the container, setting up decoders, opening
the sound device and reading an MP4's index all happen there, and the file
comes back paused. What is on screen plays on until then, and is replaced
(cut or dissolve) when the new file arrives. Each open has a number; if
another entry is asked for meanwhile, the earlier file is dropped when it
arrives, so two Plays in quick succession end on the later one. A pause or
play that arrives while a file is on its way applies to that file. The
upcoming entry is preloaded the same way 1.5 s into each entry, kept
paused on its first frame, and taken over without opening again when the
playlist moves on to it. Tabs are opened the same way
(`Show::open_tab`): a tab opened in the background, the tabs of a
restored session, and every tab with sound when the sound device changes.
The tab is there at once and its file arrives when it is ready; one
switched to meanwhile shows the file when it arrives, one closed or played
into meanwhile drops it. On a device change the file plays on, on the old
device, until the one opened on the new device takes over where it is.

**Other work kept off the window's thread.** Adding to the playlist reads
playlist files and walks folders on the background executor
(`playlist::gather`), one lot at a time, and the entries join when that is
done. The session is written there too (`Autosave::begin`), every two
seconds at most; quitting writes it on the window's thread, after any
write under way, and an older write that runs later does nothing. The
sound devices are listed there while the settings are open.

**Sharing.** The presenter hands the mixer the layers on air (and the
intensity) when they change (`output::Shower::show`), each scene stamped
with the time its newest frame is due rather than the time it was handed
over. The mixer
composes them on its thread, at the canvas size (a single picture that
already fits is passed on uncopied), and holds the result until
`output::DELAY` (80 ms) after it is due. HD video that was decoded to planes (on Linux) stays in
them: `output::video` fits, dissolves and dims it as YUV, and OMT encodes
the planes as they are, so nothing is converted to BGRA and back. Stills,
smaller video and outputs that take BGRA go through `output::compose`. Every audio device stream adds what it plays to the sound
bus while an output wants sound, at the time it is heard; the mixer takes the mix the same delay
behind real time, once every stream has added its part, so picture and
sound leave together, timestamped on the same clock: a frame's time on
that clock is when the sound that goes with it is heard.

**Remote commands.** A listener thread parses a packet into an `Event` and
puts it in the queue to the app (`remote::Events`). The queue holds at
most 256 events and never turns the newest away: a `Play` takes the place
of any `Play` still waiting, so a fader swept across the clip channel or a
burst of OSC opens only the clip it ends on, and when the queue is full
the oldest event makes room. A task on the UI thread takes all that is
waiting and calls `Show::remote_event` for each: events about the remotes (levels,
which inputs are live) are noted in `RemoteState`; a `Command` is carried
out at once, through the same methods the keyboard uses.

**Keys and clicks.** GPUI dispatches key bindings (see
`src/ui/app/actions.rs`) to action handlers on `MediaPlayer`, which call
the show's command of the same name. Single-key
shortcuts are bound in the `Player` key context, which wraps the workspace
only, so typing in the command palette or a settings field never triggers
them.

## The UI: models and views

The UI follows the model/view split GPUI apps use, in two entities.

**`Show`** (`src/ui/app/show.rs`) is the model: the playlist, the tabs,
the file on screen and what is on air, the settings that decide how they
play, the remotes, the outputs to other apps, and the session all of it
is kept in. It has no window and names no view type. Every command ends
in a method on it (`play_index`, `play_pause`, `seek_to`, `open_tab`,
`remote_command` and the rest), whoever asked: a key, a click, a remote
or the system's media keys. It owns the plain models in the table below
and does what needs several of them at once: opening a file into a tab,
moving on at the end of an entry (repeat, autoplay, remote play mode,
dissolve), keeping tabs on their entries when the playlist changes,
reopening files when the audio device changes, and its part of the tick
(`Show::advance`).

**`MediaPlayer`** (`src/ui/app.rs`) is the main window's view. It holds
the `Entity<Show>`, observes it and draws it, and turns input into calls
on it. It keeps only what belongs to a window: the focus handles, the
settings screen, the picker, the pointer, the output windows on other
displays (`Outputs`), the system's media keys, and the ticker.

Between the two:

- The view's tick (`MediaPlayer::tick`) brings the output windows and the
  media keys up to date, then calls `Show::advance` with a `Stage`: the
  largest size the picture is shown at, and whether the settings are open
  (the show lists sound devices only then). Nothing else about the window
  reaches the show.
- The show notifies; the view observes, sets the window's title from
  `Show::title` and redraws. A change of tab is an event
  (`ShowEvent::TabChanged`) on which the view lets go of a drag.
- A picture no longer shown may hold GPU memory that only a window can
  free. The show puts it in its `Bin` (`app/loaded.rs`) and the view
  empties the bin (`MediaPlayer::sync_window`). A show with no window
  keeps no bin and the pictures are simply dropped.
- The displays chosen as outputs are the view's to change, since it owns
  the windows; it tells the show (`MediaPlayer::note_outputs`), which
  keeps them for the session.

A `Show` can be made and driven with no window at all, which is how the
tests of what plays run (see "Tests" below).

### The engine seam

The show does not name `media::Player`. Each open file is a
`Box<dyn media::Engine>` (`src/media/engine.rs`): the trait is all the
show asks of a playing file (its info, position, pause, seek, volume,
the size it is shown at, its errors, whether it has ended, and the
`Source` the presenter takes its frames from). Files are opened through
an `Opener`, a function from a path and `OpenOptions` to an engine, that
the show is given when it is made: `media::engine::player()` in the app,
which opens a real `Player`. Tests can give it the opener of a
`media::engine::fake::Studio` instead, whose engines need no file, no
decoder and no sound device, and for which time passes only when the
test moves it on.

### Models

| Model | File | Holds |
|---|---|---|
| `Playlist` | `app/playlist.rs` | Entries and each one's own dissolve length, the playlist file it came from, tags read for each entry, followed folders, files removed from them, collapsed folders. Adding paths and applying folder rescans. Reading and writing `.airsplice` files is in `app/playlist_file.rs`. |
| `Tabs` | `app/tabs.rs` | Open tabs, each a file cued in the background, which is active, and the active tab's playlist entry. |
| `Loaded` | `app/loaded.rs` | One file's playback state: its engine, current frame, cover art, error, whether it ended. The file on screen is `Show::shown`; parked tabs and the preloaded next entry hold one each. |
| `Outputs`, `AudioOutputs` | `app/outputs.rs` | Output windows and the displays chosen for them (the view's); the audio device chosen and those connected (the show's). |
| `Transitions` | `app/dissolve.rs` | The dissolve setting and the dissolve under way (stepped by the presenter). |
| `Opening`, `OpenSpec` | `app/opening.rs` | The entry being opened in the background to play, and all that opening a file takes, so it can be done on any thread. |
| `Picker` | `app/picker.rs` | The command palette and file finder: query, matches, selection. |
| `Pointer` | `app/pointer.rs` | What the mouse is dragging and where the sliders are. |
| `FrameStats` | `app/frame_stats.rs` | Frames shown and renders made, for the debug log and the status bar's performance warning. |
| `SettingsScreen` | `app/settings.rs` | The settings screen's tab, selected row, and what is being typed. |
| `RemoteState`, `RemoteSettings` | `app/remote.rs` | Remote control's settings, the listeners running, and what remotes have set. |
| `Sharing` | `app/sharing.rs` | Which sharing outputs are on, the canvas size, why one could not start, and the mixer. |
| `Autosave` | `app/autosave.rs` | Saving the session as it changes. |
| `FileSaves` | `app/playlist_file.rs` | Playlist files waiting to be written, and the one being written on a background task (a copy of the playlist, taken when Save is chosen). |
| `Repeat` | `app/repeat.rs` | The repeat mode and which entry comes next by it. |

Each model's own logic is in its module, with unit tests beside it that
need no window. `Picker`, `Pointer`, `SettingsScreen` and `Outputs` are
held by the view; the rest by the show. Several modules have a part for
each: `actions.rs`, `outputs.rs`, `remote.rs` and `playlist_file.rs` each
hold an `impl Show` (what the command does) and an `impl MediaPlayer`
(the handler that needs the window, such as a file dialog or the
settings rows).

Rendering is in `src/ui/app/view/`, one file per region of the window:
`title_bar`, `playlist`, `tab_bar`, `stage`, `transport` (with the
transition button and its menu), `info`, `status_bar`, `picker`,
`settings`, `remote_settings` and `sharing_settings`. `view/mod.rs` composes them and wires the
actions. Views read the show (`self.show.read(cx)`) and call back into
`MediaPlayer` or straight into the show (`self.show.update`).

The palette, the icons, and the icon, icon button and one-line text every
Airsplice app shares come from `airsplice-ui` in the airsplice-common
repository. Player's own small widgets (slider, level meter, caret, tick
box) are in `src/ui/widgets.rs`; formatting of times, rates and file names
is in `src/ui/format.rs`.

### Tests

The app's tests are in `src/ui/app/tests/`, one file per area, with
shared helpers in `tests/mod.rs`, on GPUI's test platform. There are
three kinds:

- Tests of what plays (the playlist, tabs, preloading, remotes, watched
  folders, the session) make a `Show` with no window
  (`Show::headless`) and drive it with `show_until`. They play real
  fixtures.
- `tests/engine.rs` gives the show a fake `Studio` for its opener: what
  the show does when a clip ends, breaks off or loses its sound, and
  that commands reach the engine, with no file and no waiting on a
  decoder.
- Tests of what is drawn, clicked and typed open a window on
  `MediaPlayer` and drive the real view through the real keymap
  (`tick_until`).

A new test of behaviour belongs in the first two kinds unless it is
about the window.

## Module map

| Path | Contents |
|---|---|
| `src/main.rs` | the app: menus, the main window, quitting |
| `src/ui/app/show.rs` | `Show`: the model of what plays, owning the models below and coordinating them |
| `src/ui/app.rs` | `MediaPlayer`: the main window's view of the show |
| `src/media/engine.rs` | `Engine`, `Opener`: what the show asks of a playing file, and the fake for tests |
| `src/ui/app/actions.rs` | actions, their key bindings, and what each does |
| `src/ui/app/*.rs` | the models (see above) |
| `src/ui/app/view/` | rendering, one file per region of the window |
| `src/ui/app/tests/` | the show's and the window's tests on GPUI's test platform |
| `src/ui/widgets.rs`, `src/ui/format.rs` | small widgets; formatting helpers |
| `src/ui/` (other files) | session store, OS media controls, output windows, folder watching, the playlist tree, fuzzy matching, the performance warning, letterboxing |
| `src/remote/` | OSC, Art-Net, sACN and MIDI Show Control listeners, what each OSC address and MSC command does, and the DMX channels |
| airsplice-common's `crates/remote/`, `crates/midi/` | OSC and MSC messages read, and the MIDI inputs |
| `src/output/mod.rs` | the mixer, the `Sink` trait, starting each output, and closing them on the setup thread |
| `src/output/compose.rs` | layers onto the canvas: fitting, dissolve, intensity |
| `src/output/video.rs` | the same for layers that are all video, kept as YUV planes |
| `src/output/syphon.rs`, `omt.rs` | the Syphon and OMT outputs, on the shared crates |
| `src/media/bus.rs` | the sound bus the device streams add to |
| airsplice-common's `crates/omt/`, `crates/syphon/`, `crates/spout/` | the protocols, sending and receiving |
| `src/ui/app/sharing.rs` | the sharing settings and handing the presenter what is on air |
| `src/ui/presenter.rs` | what is on air, on its own thread: taking frames in time, scenes for the mixer, the dissolve |
| `src/ui/app/opening.rs` | opening files off the UI thread |
| `src/ui/app/pacing.rs` | which frame each display refresh takes |
| `src/ui/frame.rs` | a picture as the windows draw it: a BGRA image, or 4:2:0 video for the GPU |
| `src/media/player/mod.rs` | the `Player` API and the state its threads share |
| `src/media/player/demux.rs` | the demux thread |
| `src/media/player/audio_pipeline.rs` | audio decoding and its queue to the device |
| `src/media/player/video_thread.rs` | the video thread: decoding, catching up, the frame queue |
| `src/media/player/stills.rs` | stills and animated GIFs |
| `src/media/player/seek.rs` | seeking to the keyframe before a target |
| `src/media/player/probe.rs` | opening files, tags, durations, cover art |
| `src/media/audio.rs` | audio output, resampling, the playback clock |
| `src/media/video/` | decoder trait, reorder buffer, colour conversion, backends |
| `src/media/video/hevc/` | Raspberry Pi V4L2 HEVC decoder |
| `src/media/video/sections.rs` | software H.264 on two decoders at once, a section each |
| `src/media/timing.rs` | how long each stage takes, for the debug log |
| `src/media/mp4_timing.rs` | MP4 composition offsets and edit lists |
| `src/media/picture.rs` | stills and animations: outlines, frame timing, decoding |
| `src/media/upscale/` | MetalFX, and the FSR 1 compute shaders (`fsr1.wgsl`) |
| airsplice-common's `crates/file/` | `.airsplice` files, shared with other Airsplice tools |
| `crates/vp8/` | the VP8 decoder |
| `vendor/` | patched upstream crates, each with a `PATCHED.md` |
| `xtask/` | `cargo xtask`: the Docker builds for Linux and the Pi, and remote control for testing |

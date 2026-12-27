# Development

See [architecture.md](architecture.md) for how the code is laid out.

## Commands

```sh
cargo test                  # tests on this machine
cargo clippy --all-targets  # lints
cargo xtask linux           # clippy and tests on Linux, in Docker
cargo xtask pi-tests        # test bundle for a Raspberry Pi
cargo xtask remote          # send OSC, DMX or MSC to a running player
cargo xtask bundle          # a release packaged for this OS
cargo xtask icons           # redraw the icons from assets/icon.svg
```

`cargo xtask pi` builds the Raspberry Pi app in Docker. Nothing is sent to
the Pi; copy the result over yourself.

## Icons and packages

The icon is `assets/icon.svg`. `cargo xtask icons` draws the two icons the
build uses from it, committed beside it: `icon.png`, the Dock icon when
run with `cargo run` on macOS, and `icon.ico`, which `build.rs` embeds in
the Windows exe with the title. Rerun it after changing the SVG.

On macOS `cargo run` goes through `xtask/macos-run.sh` (the runner in
`.cargo/config.toml`), which starts the app from a bare bundle beside the
binary so the menu bar and Dock say "Airsplice Player".
`cargo xtask bundle` builds a release and packages it in `target/bundle`:
`Airsplice Player.app` on macOS (signed for this Mac only), and on Linux
a `bin` and `share` tree with the desktop entry and icons, to copy into
`~/.local` or `/usr/local`. `cargo xtask pi` makes the same tree for the
Pi in `target/pi/package`.

## Gates before a push

All of these pass on the tree being pushed, run after the last edit:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo xtask linux           # in Docker; takes several minutes
```

Spout is Windows-only and cannot run here; type-check it with:

```sh
rustup target add x86_64-pc-windows-msvc   # once
cargo check -p airsplice-spout --target x86_64-pc-windows-msvc
```

## What the tests cover

The tests decode fixtures with known content through every backend the
machine has, check timestamps and display order, run the playback engine
against real audio devices (A/V sync, pause, seeking in every container),
and drive the UI through its key bindings on GPUI's test platform. Tests
that need an audio device or hardware decoder skip, with a message, when
there is none. Fixtures are in `tests/fixtures`; `generate.sh` there
recreates them.

Model tests sit beside each model in `src/ui/app/` and need no window.
Tests of what plays drive a `Show` with no window either, some with a
fake engine in place of the player (`media::engine::fake`); only tests
of what is drawn, clicked or typed open one. See "Tests" in
`architecture.md`.

Outputs to other apps:

- **Syphon** (`crates/syphon/tests/protocol.rs` in airsplice-common) is a Syphon client
  written against the protocol. It has its own `main` (`harness = false`) because distributed
  notifications arrive only on the main thread's run loop, which libtest
  does not run tests on. It checks the announce and re-announce, joining,
  the surface (global, BGRA, bottom row first), resizing and retiring.
- **OMT** has a socket test of subscriptions, previews and sound, and a
  plain VMX decoder written from the same rules for round trips. The
  encoder was checked once against the reference decoder, libvmx, built
  from source: every pattern decoded, with sizes and PSNR within a
  percent of libvmx's own encoder at the same quality. Do that again after
  changing airsplice-common's `crates/omt/src/vmx.rs`: build libvmx, decode the encoder's
  frames with `VMX_LoadFrom` and `VMX_DecodeUYVY`, and compare. The
  decoder was checked the other way, on frames libvmx encoded, with the
  same PSNR libvmx's own decoder gets. The
  official receiver (`Examples/C++/omtrecvtest` in the OMT repos, against
  the release's libomt) shows the whole stream decoding, sound included.
- **The mixer and audio bus** have unit tests beside them, and
  `tests/sharing.rs` in the window's tests switches an output on in the
  settings and checks the picture it gets. The
app's tests are in `src/ui/app/tests/`, one file per area. The engine's
tests sit beside each part of `src/media/player/`.

## Examples

Tools in `examples/`:

| Example | Does |
|---|---|
| `bench_decode`, `bench_playback` | decode throughput and real-time delivery for any file |
| `bench_seek` | how quickly playback resumes after a click or drag on the seek bar |
| `bench_upscale` | time per frame for each upscaler the machine has |
| `bench_output` | what an OMT output costs per frame of video, as planes and by way of BGRA |
| `bench_vmx` (in airsplice-common's `crates/omt`) | the VMX encoder alone: time, frame size and quality on raw frames |
| `cmp_decoders` | software against hardware output, frame by frame |
| `dump_frames` | raw decoded frames to a file, for comparing across machines |

## Releases

A release is three steps on `main`:

1. The feature commit (or commits).
2. A commit titled `Version X.Y.Z` that bumps the version in `Cargo.toml`
   and `Cargo.lock`, and nothing else.
3. An annotated tag named `X.Y.Z` (no `v`) on that commit, with the message
   `airsplice-player X.Y.Z`:

   ```sh
   git tag -a 0.5.0 -m "airsplice-player 0.5.0"
   ```

## Conventions

- Never run `cargo fmt` or rustfmt: formatting is not enforced and `main`
  is not fmt-clean. Match the surrounding style by hand.
- UI copy is terse and plain, for example "Upscales using MetalFX".
- No em dashes in anything a user reads: UI, docs, commit messages. Use
  commas, parentheses or a new sentence.
- No ellipses in the UI: text that does not fit is cut off at its edge
  (see `widgets::one_line`).
- Never commit hosts, keys or passwords.
- Tests use their own ports, never 6454 (Art-Net), 5568 (sACN) or 8000
  (OSC), where a running app may be listening. Tests never open the app's
  listeners at all: only the app calls `MediaPlayer::enable_remote`.
- Tests never touch OS state: only the app calls
  `MediaPlayer::enable_os_media`.

## GPUI test quirks

- A test window's first frame takes no clicks: redraw once after opening
  (`cx.run_until_parked()`) before simulating one.
- A click needs a mouse move first, onto the place clicked.
- `debug_bounds` reads a map GPUI never clears between frames, so it can
  prove something is drawn but not that it is gone. To check that
  something went away, read the view's state instead.
- Key contexts gate single-key shortcuts while typing: the player's keys
  are bound in the `Player` context, which wraps the workspace only, so the
  palette and settings fields can take letters and digits.

## Upstream issues and vendor patches

Each of these is worth fixing upstream, after which the workaround can go.
Patched crates are in `vendor/`, or in airsplice-common's `vendor/` where
the other Airsplice tools need them too, each with a `PATCHED.md`, and wired
in with `[patch.crates-io]` in `Cargo.toml`.

- Symphonia 0.6.1's MP4 reader ignores composition offsets and edit lists,
  so its timestamps are decode times. `src/media/mp4_timing.rs` corrects
  them, which also trims AAC encoder delay.
- Symphonia's MP4 reader rejects `avcC`/`hvcC` records over 1 KiB, which
  excludes most x265 output. Patched in `vendor/symphonia-format-isomp4`.
- Symphonia's MP4 reader ignores keyframes when seeking, its Matroska
  reader can land past the target, and neither can seek after the end. The
  engine reads forward from the last keyframe before the target and
  reopens the file after end of stream.
- Symphonia's AAC decoder rejects more than two channels. Patched in
  `vendor/symphonia-codec-aac`, which also maps AAC's channel order (centre
  first, LFE last) to the output's.
- cros-codecs 0.0.6 panics on HEVC slices with more than 32 entry points
  (common in 4K). Patched in `vendor/cros-codecs`.
- The published rav1d 1.1.0 crate lacks a header its ARM assembly needs.
  Patched in `vendor/rav1d`.
- xattr 0.2.3 (via GPUI) does not build against current libc on Linux.
  Patched in airsplice-common's `vendor/xattr`.
- OpenH264's threaded mode deadlocks on streams with B-frames, so each
  decoder runs on one thread. `src/media/video/sections.rs` runs two of
  them, one per section between IDR pictures, where there are cores to
  spare.
- GPUI draws video only on macOS; elsewhere it takes BGRA images, and each
  present says the whole window changed. Patched for Linux in airsplice-common's
  `vendor/gpui` (4:2:0 video converted and upscaled on the GPU, the areas a
  frame changed) and `vendor/blade-graphics` (the Pi HEVC decoder's buffers
  imported without a copy, the changed areas passed to the present). All
  the Airsplice tools are built on those copies.

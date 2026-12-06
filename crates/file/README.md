# airsplice-file

Reads and writes `.airsplice` files: the YAML documents the Airsplice
tools share. One file holds a whole show, each tool's part under its own
key: the player's playlist under `player`, the graphics project under
`graphics`, the lighting show under `lighting` and the monitors under
`display`. The same file can be opened in every tool: each opens its own
section, and keeps the others when it saves.

```yaml
version: 1
player:
  version: 1
  playlist:
    name: Stage Left
    dissolve: 1
    entries:
    - intro.mp4
    - path: slides/title.png
      dissolve: 2.5
    - path: /media/talk.mp4
      dissolve: 0
graphics:
  version: 1
  width: 1920
  height: 1080
lighting:
  version: 1
  output:
    protocol: artnet
  cues:
  - number: 1
    label: Preset
    fade: 3
display:
  version: 1
  outputs_on: true
  monitors:
  - display: Display 2
    id: 37D8832A-2D66-02CA-B9F7-8F30A301B230
    source: syphon:Airsplice Graphics
```

`name` is what a player with the playlist open shares its outputs as
(Syphon, Spout, OMT, NDI). It is optional.

## Versions

`version` is the format version, a whole number from 1, and every file
has it. It changes only when an existing key changes meaning or shape;
adding an optional key does not change it. A reader refuses a file with a
newer version than it knows, and reports that before looking at anything
else in the file. A writer writes the newest version it knows.

Each section has its own `version` too, under its key, with the same
rules for what is inside it: it changes only when one of the section's
keys changes meaning or shape, a reader refuses a section newer than it
knows before reading anything else in it, and a writer writes the newest
it knows, first in the section. A section without one, written before
sections had versions, is version 1. `take_section_version` and
`with_section_version` read and write it for any tool's section.

## Sections

Each tool keeps its data under one top-level key named after the tool. A
file can hold any of them. A tool opening a file without its own section
says so and does not open it. A tool that rewrites a file keeps every key
it does not know, at the top level and inside sections and entries, so
tools can add their own data without breaking each other. To add data to
another tool's section or entries, use a key named after your tool.

| Section | Tool | Version | Described in |
|---|---|---|---|
| `player` | airsplice-player | 1 | below |
| `graphics` | airsplice-graphics | 1 | its `docs/file-format.md` |
| `lighting` | airsplice-lighting | 1 | its `docs/file-format.md` |
| `display` | airsplice-display | 1 | its `docs/file-format.md` |

## `player`

| Key | Meaning |
|---|---|
| `version` | the section's version, 1 |
| `playlist` | the playlist |

### `player.playlist`

| Key | Meaning |
|---|---|
| `entries` | the entries, in play order |
| `dissolve` | seconds each entry dissolves in over, unless it gives its own |

An entry is a path, or a mapping:

| Key | Meaning |
|---|---|
| `path` | the file; required |
| `dissolve` | seconds this entry dissolves in over; 0 cuts to it |

Without a `dissolve` on the entry or the playlist, the player's own
setting applies. Seconds are numbers, 0 or more.

Paths are relative to the file's folder, or absolute. Relative paths use
`/` on every system.

## Use

```rust
let doc = airsplice_file::Document::read(path)?;
if let Some(playlist) = doc.player.as_ref().and_then(|p| p.playlist.as_ref()) {
    let folder = path.parent().unwrap();
    for entry in &playlist.entries {
        println!("{} {:?}", entry.resolve(folder).display(), playlist.dissolve_into(entry));
    }
}
doc.write(path)?; // what the reader did not know is kept
```

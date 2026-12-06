//! The app's icons and packages, from `assets/icon.svg`.
//!
//! `cargo xtask icons` draws the two icons the build itself uses, committed
//! in `assets/`: `icon.png` (the Dock icon when run with `cargo run` on
//! macOS) and `icon.ico` (embedded in the Windows exe by `build.rs`).
//! `cargo xtask bundle` builds a release and packages it for this OS: a
//! macOS app bundle, or a Linux `bin`/`share` tree with a desktop entry.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{Options, Tree};

use super::Result;

/// What the packages name and how they open.
pub struct App {
    /// The binary, also the Linux app id and icon name.
    pub binary: &'static str,
    /// What people see: the menu bar, the Dock, the launcher.
    pub title: &'static str,
    /// The macOS bundle identifier.
    pub id: &'static str,
    /// Why it uses the local network, shown when macOS asks.
    pub network: &'static str,
    /// The Bonjour services it browses or advertises.
    pub bonjour: &'static [&'static str],
    /// Linux desktop entry categories.
    pub categories: &'static str,
    /// Whether it opens the files it is given, so launchers can hand it some.
    pub opens_files: bool,
}

/// macOS icons sit on Apple's grid: the tile is 824 of 1024, centred.
const MAC_TILE: f32 = 824. / 1024.;

/// The icons' sizes in the Windows exe.
const ICO_SIZES: [u32; 6] = [16, 24, 32, 48, 64, 256];

/// The Linux icon theme sizes.
const LINUX_SIZES: [u32; 7] = [16, 32, 48, 64, 128, 256, 512];

fn assets(root: &Path) -> PathBuf {
    root.join("assets")
}

fn svg(root: &Path) -> Result<Tree> {
    let path = assets(root).join("icon.svg");
    let data = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Tree::from_data(&data, &Options::default()).map_err(|e| format!("{}: {e}", path.display()))
}

/// The icon drawn `size` pixels square, its tile `tile` of the square.
fn png(tree: &Tree, size: u32, tile: f32) -> Result<Vec<u8>> {
    let mut pixmap = Pixmap::new(size, size).ok_or("icon size")?;
    let side = size as f32 * tile;
    let scale = side / tree.size().width().max(tree.size().height());
    let offset = (size as f32 - side) / 2.;
    resvg::render(tree, Transform::from_translate(offset, offset).pre_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.encode_png().map_err(|e| e.to_string())
}

/// An `.ico` of PNG images, as Windows has read since Vista.
fn ico(tree: &Tree) -> Result<Vec<u8>> {
    let images = ICO_SIZES.iter().map(|&s| png(tree, s, 1.)).collect::<Result<Vec<_>>>()?;
    let mut out = vec![0, 0, 1, 0];
    out.extend((images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, image) in ICO_SIZES.iter().zip(&images) {
        // 256 is written as 0.
        let side = if *size >= 256 { 0 } else { *size as u8 };
        out.extend([side, side, 0, 0]);
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend((image.len() as u32).to_le_bytes());
        out.extend(offset.to_le_bytes());
        offset += image.len() as u32;
    }
    for image in images {
        out.extend(image);
    }
    Ok(out)
}

/// An `.icns` of PNG images, each size at 1x and 2x.
fn icns(tree: &Tree) -> Result<Vec<u8>> {
    let kinds: [(&[u8; 4], u32); 10] = [
        (b"icp4", 16),
        (b"icp5", 32),
        (b"ic11", 32),
        (b"ic12", 64),
        (b"ic07", 128),
        (b"ic13", 256),
        (b"ic08", 256),
        (b"ic14", 512),
        (b"ic09", 512),
        (b"ic10", 1024),
    ];
    let mut body = vec![];
    for (kind, size) in kinds {
        let image = png(tree, size, MAC_TILE)?;
        body.extend(kind);
        body.extend((image.len() as u32 + 8).to_be_bytes());
        body.extend(image);
    }
    let mut out = b"icns".to_vec();
    out.extend((body.len() as u32 + 8).to_be_bytes());
    out.extend(body);
    Ok(out)
}

fn write(path: &Path, data: &[u8]) -> Result {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(path, data).map_err(|e| format!("{}: {e}", path.display()))
}

/// Draw the committed icons from `assets/icon.svg`.
pub fn icons(root: &Path) -> Result {
    let tree = svg(root)?;
    write(&assets(root).join("icon.png"), &png(&tree, 512, MAC_TILE)?)?;
    write(&assets(root).join("icon.ico"), &ico(&tree)?)?;
    println!("drew assets/icon.png and assets/icon.ico");
    Ok(())
}

/// Build a release and package it for this OS, in `target/bundle`.
pub fn bundle(root: &Path, app: &App) -> Result {
    let status = Command::new(env!("CARGO"))
        .args(["build", "--locked", "--release", "--bin", app.binary])
        .current_dir(root)
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("cargo build failed".into());
    }
    // Where cargo built it: CARGO_TARGET_DIR if set (as in the Linux
    // image), else the repository's target folder.
    let target = std::env::var_os("CARGO_TARGET_DIR").map(|d| root.join(d)).unwrap_or_else(|| root.join("target"));
    let exe = target.join("release").join(app.binary);
    let out = target.join("bundle");
    if cfg!(target_os = "macos") {
        mac(root, app, &exe, &out)
    } else if cfg!(target_os = "linux") {
        let dir = out.join(app.binary);
        linux(root, app, &exe, &dir)?;
        println!("packaged {}; install it with: cp -r {}/* ~/.local/", dir.display(), dir.display());
        Ok(())
    } else {
        println!("built {}: the exe carries its icon and title", exe.display());
        Ok(())
    }
}

fn version(root: &Path) -> Result<String> {
    let toml = fs::read_to_string(root.join("Cargo.toml")).map_err(|e| e.to_string())?;
    toml.lines()
        .find_map(|l| l.strip_prefix("version = \"").and_then(|v| v.strip_suffix('"')))
        .map(String::from)
        .ok_or_else(|| "no version in Cargo.toml".into())
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The bundle's Info.plist.
pub fn info_plist(app: &App, version: &str) -> String {
    let mut keys = vec![
        ("CFBundleDevelopmentRegion", "<string>en</string>".to_string()),
        ("CFBundleDisplayName", format!("<string>{}</string>", xml(app.title))),
        ("CFBundleExecutable", format!("<string>{}</string>", app.binary)),
        ("CFBundleIconFile", "<string>icon</string>".into()),
        ("CFBundleIdentifier", format!("<string>{}</string>", app.id)),
        ("CFBundleInfoDictionaryVersion", "<string>6.0</string>".into()),
        ("CFBundleName", format!("<string>{}</string>", xml(app.title))),
        ("CFBundlePackageType", "<string>APPL</string>".into()),
        ("CFBundleShortVersionString", format!("<string>{version}</string>")),
        ("CFBundleVersion", format!("<string>{version}</string>")),
        ("NSHighResolutionCapable", "<true/>".into()),
        ("NSLocalNetworkUsageDescription", format!("<string>{}</string>", xml(app.network))),
    ];
    if !app.bonjour.is_empty() {
        let services: String = app.bonjour.iter().map(|s| format!("\n\t\t<string>{s}</string>")).collect();
        keys.push(("NSBonjourServices", format!("<array>{services}\n\t</array>")));
    }
    let body: String = keys.iter().map(|(k, v)| format!("\t<key>{k}</key>\n\t{v}\n")).collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n{body}</dict>\n</plist>\n"
    )
}

fn mac(root: &Path, app: &App, exe: &Path, out: &Path) -> Result {
    let bundle = out.join(format!("{}.app", app.title));
    if bundle.exists() {
        fs::remove_dir_all(&bundle).map_err(|e| e.to_string())?;
    }
    let contents = bundle.join("Contents");
    write(&contents.join("Info.plist"), info_plist(app, &version(root)?).as_bytes())?;
    write(&contents.join("Resources/icon.icns"), &icns(&svg(root)?)?)?;
    let binary = contents.join("MacOS").join(app.binary);
    write(&binary, &fs::read(exe).map_err(|e| e.to_string())?)?;
    let status = Command::new("chmod").arg("755").arg(&binary).status().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("chmod failed".into());
    }
    // Signed for this Mac only, so the bundle and its binary agree.
    let status = Command::new("codesign").args(["--force", "--sign", "-"]).arg(&bundle).status().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("codesign failed".into());
    }
    println!("packaged {}", bundle.display());
    Ok(())
}

/// The desktop entry.
pub fn desktop_entry(app: &App) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec={}{}\nIcon={}\nTerminal=false\nCategories={}\nStartupWMClass={}\n",
        app.title,
        app.binary,
        if app.opens_files { " %F" } else { "" },
        app.binary,
        app.categories,
        app.binary
    )
}

/// The app under `dir` as `bin/`, `share/applications/` and
/// `share/icons/hicolor/`, to copy into `~/.local` or `/usr/local`.
pub fn linux(root: &Path, app: &App, exe: &Path, dir: &Path) -> Result {
    if dir.exists() {
        fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tree = svg(root)?;
    let binary = dir.join("bin").join(app.binary);
    write(&binary, &fs::read(exe).map_err(|e| format!("{}: {e}", exe.display()))?)?;
    let status = Command::new("chmod").arg("755").arg(&binary).status().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("chmod failed".into());
    }
    write(&dir.join("share/applications").join(format!("{}.desktop", app.binary)), desktop_entry(app).as_bytes())?;
    for size in LINUX_SIZES {
        write(&dir.join(format!("share/icons/hicolor/{size}x{size}/apps/{}.png", app.binary)), &png(&tree, size, 1.)?)?;
    }
    write(&dir.join(format!("share/icons/hicolor/scalable/apps/{}.svg", app.binary)), &fs::read(assets(root).join("icon.svg")).map_err(|e| e.to_string())?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: App = App {
        binary: "airsplice-test",
        title: "Airsplice Test",
        id: "com.airsplice.test",
        network: "Finds & shares <video>.",
        bonjour: &["_omt._tcp"],
        categories: "AudioVideo;",
        opens_files: false,
    };

    fn tree() -> Tree {
        let svg = r#"<svg viewBox="0 0 230 230" xmlns="http://www.w3.org/2000/svg"><rect width="230" height="230" fill="red"/></svg>"#;
        Tree::from_data(svg.as_bytes(), &Options::default()).unwrap()
    }

    fn be(b: &[u8]) -> u32 {
        u32::from_be_bytes(b[..4].try_into().unwrap())
    }

    #[test]
    fn the_icns_lists_every_size_with_lengths_that_add_up() {
        let data = icns(&tree()).unwrap();
        assert_eq!((&data[..4], be(&data[4..]) as usize), (&b"icns"[..], data.len()));
        let mut at = 8;
        let mut kinds = vec![];
        while at < data.len() {
            kinds.push(String::from_utf8(data[at..at + 4].to_vec()).unwrap());
            assert_eq!(&data[at + 8..at + 16], b"\x89PNG\r\n\x1a\n");
            at += be(&data[at + 4..]) as usize;
        }
        assert_eq!(at, data.len());
        assert_eq!(kinds, ["icp4", "icp5", "ic11", "ic12", "ic07", "ic13", "ic08", "ic14", "ic09", "ic10"]);
    }

    #[test]
    fn the_ico_points_at_each_png() {
        let data = ico(&tree()).unwrap();
        assert_eq!(&data[..6], &[0, 0, 1, 0, 6, 0]);
        for (i, size) in ICO_SIZES.iter().enumerate() {
            let entry = &data[6 + 16 * i..];
            assert_eq!(entry[0], if *size == 256 { 0 } else { *size as u8 });
            let len = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let at = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            assert_eq!(&data[at..at + 8], b"\x89PNG\r\n\x1a\n");
            assert!(at + len <= data.len());
        }
    }

    #[test]
    fn mac_icons_leave_apples_margin_and_others_fill_the_square() {
        let corner = |png: Vec<u8>, at: u32| {
            let p = Pixmap::decode_png(&png).unwrap();
            p.pixel(at, at).unwrap().alpha()
        };
        assert_eq!(corner(png(&tree(), 1024, MAC_TILE).unwrap(), 50), 0);
        assert_eq!(corner(png(&tree(), 1024, MAC_TILE).unwrap(), 110), 255);
        assert_eq!(corner(png(&tree(), 64, 1.).unwrap(), 0), 255);
    }

    #[test]
    fn the_plist_and_desktop_entry_name_the_app() {
        let plist = info_plist(&APP, "1.2.3");
        assert!(plist.contains("<key>CFBundleName</key>\n\t<string>Airsplice Test</string>"));
        assert!(plist.contains("<key>CFBundleExecutable</key>\n\t<string>airsplice-test</string>"));
        assert!(plist.contains("<string>1.2.3</string>"));
        assert!(plist.contains("Finds &amp; shares &lt;video&gt;."));
        assert!(plist.contains("<array>\n\t\t<string>_omt._tcp</string>\n\t</array>"));
        let entry = desktop_entry(&APP);
        assert!(entry.contains("Name=Airsplice Test\n") && entry.contains("Icon=airsplice-test\n") && entry.contains("StartupWMClass=airsplice-test\n"));
        assert!(entry.contains("Exec=airsplice-test\n"));
        assert!(desktop_entry(&App { opens_files: true, ..APP }).contains("Exec=airsplice-test %F\n"));
    }
}

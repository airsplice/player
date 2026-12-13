//! Which areas of the window a frame changed, by comparing its primitives
//! with the last frame's, so the present can tell the compositor (and
//! screen sharing, which otherwise re-encodes the whole window every frame)
//! to take only those. Conservative: anything it cannot be sure of counts
//! as changed.

use crate::{
    Bounds, MonochromeSprite, Path, PolychromeSprite, Quad, Scene, ScaledPixels, Shadow, Underline,
};

/// More separate areas than this are sent as the one area around them all.
/// Kept small on measurement: on a Raspberry Pi 5 (labwc, V3D) a present
/// naming five or six small areas, which one changed glyph produces, cost
/// the window its next refresh every time, where one or two areas, or the
/// one area around them all, never did.
const MOST_RECTS: usize = 2;

#[derive(Default)]
pub(crate) struct DamageTracker {
    size: (i32, i32),
    shadows: Vec<Shadow>,
    quads: Vec<Quad>,
    paths: Vec<Path<ScaledPixels>>,
    underlines: Vec<Underline>,
    monochrome_sprites: Vec<MonochromeSprite>,
    polychrome_sprites: Vec<PolychromeSprite>,
    surfaces: Vec<(u64, Bounds<ScaledPixels>, Bounds<ScaledPixels>, [[f32; 4]; 4])>,
}

impl DamageTracker {
    /// The areas `scene` changes from the last frame, as (x, y, width,
    /// height) in pixels; empty means the whole window. `everything` (the
    /// atlas changed, so equal-looking sprites may show new pixels) forces
    /// the whole window.
    pub(crate) fn update(&mut self, scene: &Scene, size: (i32, i32), everything: bool) -> Vec<[i32; 4]> {
        let mut rects = Vec::new();
        let whole = everything || size != self.size;
        if !whole {
            diff(&self.shadows, &scene.shadows, same_shadow, |s| {
                // Blur reaches past the bounds.
                let r = s.blur_radius.0 * 3.0;
                grow(clip(&s.bounds, &s.content_mask.bounds), r)
            }, &mut rects);
            diff(&self.quads, &scene.quads, same_quad, |q| clip(&q.bounds, &q.content_mask.bounds), &mut rects);
            diff(&self.paths, &scene.paths, same_path, |p| clip(&p.bounds, &p.content_mask.bounds), &mut rects);
            diff(&self.underlines, &scene.underlines, same_underline, |u| clip(&u.bounds, &u.content_mask.bounds), &mut rects);
            diff(&self.monochrome_sprites, &scene.monochrome_sprites, same_mono, |s| clip(&s.bounds, &s.content_mask.bounds), &mut rects);
            diff(&self.polychrome_sprites, &scene.polychrome_sprites, same_poly, |s| clip(&s.bounds, &s.content_mask.bounds), &mut rects);
            let surfaces: Vec<_> = surface_keys(scene);
            diff(&self.surfaces, &surfaces, |a, b| a == b, |s| clip(&s.1, &s.2), &mut rects);
        }
        self.size = size;
        self.shadows.clone_from(&scene.shadows);
        self.quads.clone_from(&scene.quads);
        self.paths.clone_from(&scene.paths);
        self.underlines.clone_from(&scene.underlines);
        self.monochrome_sprites.clone_from(&scene.monochrome_sprites);
        self.polychrome_sprites.clone_from(&scene.polychrome_sprites);
        self.surfaces = surface_keys(scene);
        if whole {
            return Vec::new();
        }
        finish(rects, size)
    }
}

fn surface_keys(scene: &Scene) -> Vec<(u64, Bounds<ScaledPixels>, Bounds<ScaledPixels>, [[f32; 4]; 4])> {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    return scene.surfaces.iter().map(|s| (s.yuv.id, s.bounds.clone(), s.content_mask.bounds.clone(), s.matrix)).collect();
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    return scene.surfaces.iter().map(|s| (0, s.bounds.clone(), s.content_mask.bounds.clone(), [[0.0; 4]; 4])).collect();
}

/// Pairs the two frames' primitives in order. Where they differ both are
/// damaged; extra ones on either side are damaged.
fn diff<T>(
    old: &[T],
    new: &[T],
    same: impl Fn(&T, &T) -> bool,
    area: impl Fn(&T) -> Option<[f32; 4]>,
    rects: &mut Vec<[f32; 4]>,
) {
    for i in 0..old.len().max(new.len()) {
        match (old.get(i), new.get(i)) {
            (Some(a), Some(b)) if same(a, b) => {}
            (a, b) => rects.extend(a.and_then(&area).into_iter().chain(b.and_then(&area))),
        }
    }
}

/// Bounds within their clip, as (x0, y0, x1, y1); None when clipped away.
fn clip(bounds: &Bounds<ScaledPixels>, mask: &Bounds<ScaledPixels>) -> Option<[f32; 4]> {
    let x0 = bounds.origin.x.0.max(mask.origin.x.0);
    let y0 = bounds.origin.y.0.max(mask.origin.y.0);
    let x1 = (bounds.origin.x.0 + bounds.size.width.0).min(mask.origin.x.0 + mask.size.width.0);
    let y1 = (bounds.origin.y.0 + bounds.size.height.0).min(mask.origin.y.0 + mask.size.height.0);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

fn grow(r: Option<[f32; 4]>, by: f32) -> Option<[f32; 4]> {
    r.map(|[x0, y0, x1, y1]| [x0 - by, y0 - by, x1 + by, y1 + by])
}

/// Whole pixels (one more on each side for antialiased edges), inside the
/// window, at most `MOST_RECTS` of them.
fn finish(rects: Vec<[f32; 4]>, (w, h): (i32, i32)) -> Vec<[i32; 4]> {
    let mut out: Vec<[i32; 4]> = rects
        .into_iter()
        .filter_map(|[x0, y0, x1, y1]| {
            let x0 = (x0.floor() as i32 - 1).clamp(0, w);
            let y0 = (y0.floor() as i32 - 1).clamp(0, h);
            let x1 = (x1.ceil() as i32 + 1).clamp(0, w);
            let y1 = (y1.ceil() as i32 + 1).clamp(0, h);
            (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
        })
        .collect();
    if out.is_empty() {
        // Nothing changed, but a present must still say something: one
        // pixel, so the compositor takes almost nothing.
        return vec![[0, 0, 1, 1]];
    }
    // Drop areas inside others.
    let mut kept: Vec<[i32; 4]> = Vec::new();
    out.sort_by_key(|r| -((r[2] - r[0]) as i64 * (r[3] - r[1]) as i64));
    for r in out.drain(..) {
        if !kept.iter().any(|k| k[0] <= r[0] && k[1] <= r[1] && k[2] >= r[2] && k[3] >= r[3]) {
            kept.push(r);
        }
    }
    if kept.len() > MOST_RECTS {
        let all = kept.iter().fold([w, h, 0, 0], |a, r| [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])]);
        kept = vec![all];
    }
    kept.into_iter().map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0, y1 - y0]).collect()
}

fn same_shadow(a: &Shadow, b: &Shadow) -> bool {
    a.blur_radius == b.blur_radius
        && a.bounds == b.bounds
        && a.corner_radii == b.corner_radii
        && a.content_mask == b.content_mask
        && a.color == b.color
}

fn same_quad(a: &Quad, b: &Quad) -> bool {
    a.border_style == b.border_style
        && a.bounds == b.bounds
        && a.content_mask == b.content_mask
        && a.background == b.background
        && a.border_color == b.border_color
        && a.corner_radii == b.corner_radii
        && a.border_widths == b.border_widths
}

fn same_path(a: &Path<ScaledPixels>, b: &Path<ScaledPixels>) -> bool {
    a.bounds == b.bounds
        && a.content_mask == b.content_mask
        && a.color == b.color
        && a.vertices.len() == b.vertices.len()
        && a.vertices.iter().zip(&b.vertices).all(|(v, w)| {
            v.xy_position == w.xy_position && v.st_position == w.st_position && v.content_mask == w.content_mask
        })
}

fn same_underline(a: &Underline, b: &Underline) -> bool {
    a.bounds == b.bounds
        && a.content_mask == b.content_mask
        && a.color == b.color
        && a.thickness == b.thickness
        && a.wavy == b.wavy
}

fn same_mono(a: &MonochromeSprite, b: &MonochromeSprite) -> bool {
    a.bounds == b.bounds
        && a.content_mask == b.content_mask
        && a.color == b.color
        && a.tile == b.tile
        && a.transformation == b.transformation
}

fn same_poly(a: &PolychromeSprite, b: &PolychromeSprite) -> bool {
    a.grayscale == b.grayscale
        && a.opacity == b.opacity
        && a.bounds == b.bounds
        && a.content_mask == b.content_mask
        && a.corner_radii == b.corner_radii
        && a.tile == b.tile
}

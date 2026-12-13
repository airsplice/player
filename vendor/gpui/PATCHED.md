# Patched copy of gpui 0.2.2

Upstream source (Apache-2.0) with additions. The main one: on Linux and FreeBSD, the
Blade renderer draws 8-bit 4:2:0 video pictures (`YuvImage`, through the
`surface()` element or `Window::paint_yuv`) and converts them to RGB on the
GPU. Upstream draws surfaces only on macOS (CoreVideo buffers) and skips
them elsewhere, so video had to be converted to BGRA on the CPU and
uploaded as an image: four bytes per pixel and a new atlas texture each
frame. A `YuvImage` uploads a luma and an interleaved chroma plane (1.5
bytes per pixel) into textures kept and reused while the video plays.

On top of that, also on Linux and FreeBSD only:

- Pictures a hardware decoder left in its own buffers (`YuvImage::col128`)
  are imported and drawn without a copy.
- A picture drawn larger than it is can be upscaled on the GPU
  (`YuvImage::with_upscale`), within a time budget its owner sets.
- Each present names the areas of the window that changed, so the
  compositor and screen sharing take only those.

Changed files:

- `src/elements/surface.rs`: `YuvImage`, `SurfaceSource::Yuv`, the
  `Upscale` trait. A picture's planes are any bytes the caller owns
  (`PlaneBytes`), so the caller can reuse its buffers.
- `src/window.rs`: `Window::paint_yuv`, which folds the element's opacity
  into the colour matrix so dissolves work.
- `src/scene.rs`: `PaintSurface` carries the picture and its matrix.
- `src/platform/blade/blade_renderer.rs`: per-picture textures, uploaded
  before the render pass and freed when no longer drawn; imported
  buffers; upscaling; the matrix is passed to the shader (macOS passes
  its former constant).
- `src/platform/blade/shaders.wgsl`: `fs_surface` takes the matrix from
  its parameters and blends with the opacity like other primitives.
- `src/platform/blade/video.wgsl` (new): the shaders for imported
  buffers and upscaling.
- `src/platform/blade/damage.rs` (new): which areas a frame changed. At
  most two are named; more become the one area around them all, because
  a present naming five or six small areas cost the window its next
  refresh on a Raspberry Pi 5.
- `src/platform/blade/blade_atlas.rs`: says whether a frame uploads new
  glyphs, which makes the whole window count as changed.
- `src/platform/blade/blade_context.rs`: GPU pass timings switched on,
  for the upscaling budget.
- `src/platform/blade.rs`: the new module.

- `src/taffy.rs`: two float literals given their `f32` type, which a
  current compiler asks for. As a path dependency this crate is checked
  with the workspace's warnings-as-errors, which a registry crate never is.

Left out: `examples/image/black-cat-typing.gif` (4 MB), which only two of
upstream's examples load.

Remove this directory and its `[patch.crates-io]` entry if upstream gains
an equivalent.

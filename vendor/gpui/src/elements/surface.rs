use crate::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    ObjectFit, Pixels, Style, StyleRefinement, Styled, Window,
};
#[cfg(target_os = "macos")]
use core_video::pixel_buffer::CVPixelBuffer;
use refineable::Refineable;

/// A source of a surface's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceSource {
    /// A macOS image buffer from CoreVideo
    #[cfg(target_os = "macos")]
    Surface(CVPixelBuffer),
    /// An 8-bit 4:2:0 picture the GPU converts to RGB while drawing.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    Yuv(std::sync::Arc<YuvImage>),
}

/// A 4:2:0 picture (video) the GPU converts to RGB as it draws, so it
/// costs no CPU conversion: either 8-bit planes uploaded at 12 bits per
/// pixel, not 32, or the Raspberry Pi HEVC decoder's own buffers, which
/// the GPU reads in place.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub struct YuvImage {
    pub(crate) id: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) planes: YuvPlanes,
    pub(crate) matrix: [[f32; 4]; 4],
    pub(crate) upscale: Option<std::sync::Arc<dyn Upscale>>,
}

/// Asked, as a picture is drawn larger than it is, whether to upscale it
/// on the GPU (AMD FSR 1: edge-adaptive upsampling, then sharpening) and
/// told what happened.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub trait Upscale: Send + Sync {
    /// The GPU time one picture's upscaling may take, or `None` not to
    /// upscale.
    fn budget(&self) -> Option<std::time::Duration>;
    /// What drawing the picture did.
    fn report(&self, report: UpscaleReport);
}

/// What drawing a picture did about upscaling.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[derive(Clone, Debug, PartialEq)]
pub enum UpscaleReport {
    /// Drawn at (close to) its own size or smaller.
    NotNeeded,
    /// Upscaled from one size to another.
    Active {
        /// The picture's size.
        from: (u32, u32),
        /// The size it was upscaled to.
        to: (u32, u32),
    },
    /// Took longer than its budget too many times in a row.
    TooSlow,
}

/// Upscaling beyond this per axis is left to bilinear scaling: spatial
/// upscalers reconstruct edges well up to about 2x and only add cost
/// beyond it.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub const UPSCALE_MAX_FACTOR: f64 = 2.0;
/// Below this gain the result is indistinguishable from bilinear scaling.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub const UPSCALE_MIN_GAIN: f64 = 1.1;

/// The size to upscale a `src` picture to so it fills (but does not exceed)
/// `limit`, keeping its shape; `None` when that would gain too little.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn upscale_target(src: (u32, u32), limit: (u32, u32)) -> Option<(u32, u32)> {
    if src.0 == 0 || src.1 == 0 || limit.0 == 0 || limit.1 == 0 {
        return None;
    }
    let fit = (limit.0 as f64 / src.0 as f64).min(limit.1 as f64 / src.1 as f64);
    let factor = fit.min(UPSCALE_MAX_FACTOR);
    if factor < UPSCALE_MIN_GAIN {
        return None;
    }
    Some(((src.0 as f64 * factor).round() as u32, (src.1 as f64 * factor).round() as u32))
}

/// The bytes of one plane, kept by whatever owns them.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub type PlaneBytes = Box<dyn AsRef<[u8]> + Send + Sync>;

/// Where a `YuvImage`'s samples are.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub enum YuvPlanes {
    /// 8-bit, rows packed: luma, then a Cb, Cr pair for each 2x2 block.
    Nv12 {
        /// Luma, a byte per pixel.
        y: PlaneBytes,
        /// Cb, Cr pairs, one per 2x2 block.
        cb_cr: PlaneBytes,
    },
    /// The Raspberry Pi HEVC decoder's layouts in dma-bufs: each plane cut
    /// into 128-byte-wide columns of `column_height` rows (half that for
    /// chroma, whose Cb, Cr samples alternate). 8-bit: a byte per sample.
    /// 10-bit: three samples per little-endian 32-bit word.
    Col128 {
        /// The luma plane.
        luma: DmaPlane,
        /// The chroma plane.
        chroma: DmaPlane,
        /// Rows per luma column.
        column_height: u32,
        /// Three 10-bit samples per word rather than a byte per sample.
        ten_bit: bool,
        /// Dropped once nothing draws the picture any more: tells the
        /// decoder it may reuse its buffers.
        hold: Box<dyn std::any::Any + Send + Sync>,
    },
}

/// One plane in a dma-buf.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[derive(Clone)]
pub struct DmaPlane {
    /// The dma-buf.
    pub fd: std::sync::Arc<std::os::fd::OwnedFd>,
    /// The dma-buf's size in bytes.
    pub size: u64,
    /// Identifies this buffer for as long as it exists, and never another,
    /// so the GPU imports it once and reuses the import.
    pub key: u64,
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl YuvImage {
    /// `y` holds `width * height` luma bytes and `cb_cr` the Cb, Cr pairs
    /// for each 2x2 block (rows of `width.div_ceil(2)` pairs,
    /// `height.div_ceil(2)` rows), both without row padding. `matrix` holds
    /// four columns mapping (Y, Cb, Cr, 1), each read as 0 to 1, to
    /// (R, G, B, 1): it carries the colour standard and range. The element's
    /// opacity replaces the alpha term when it is drawn.
    ///
    /// The planes are whatever owns the bytes (a `Vec<u8>`, or a buffer
    /// that goes back to its pool when the picture is dropped).
    pub fn new(
        width: u32,
        height: u32,
        y: impl AsRef<[u8]> + Send + Sync + 'static,
        cb_cr: impl AsRef<[u8]> + Send + Sync + 'static,
        matrix: [[f32; 4]; 4],
    ) -> Self {
        let (w, h) = (width as usize, height as usize);
        assert!(w > 0 && h > 0, "empty picture");
        assert_eq!(y.as_ref().len(), w * h, "luma plane size");
        assert_eq!(cb_cr.as_ref().len(), w.div_ceil(2) * h.div_ceil(2) * 2, "chroma plane size");
        Self::with_planes(width, height, YuvPlanes::Nv12 { y: Box::new(y), cb_cr: Box::new(cb_cr) }, matrix)
    }

    /// A picture in the Raspberry Pi HEVC decoder's buffers (see
    /// `YuvPlanes::Col128`), read in place; `matrix` as for `new`.
    pub fn col128(
        width: u32,
        height: u32,
        luma: DmaPlane,
        chroma: DmaPlane,
        column_height: u32,
        ten_bit: bool,
        hold: Box<dyn std::any::Any + Send + Sync>,
        matrix: [[f32; 4]; 4],
    ) -> Self {
        assert!(width > 0 && height > 0, "empty picture");
        assert!(column_height >= height && column_height % 2 == 0, "column height");
        let col_px = if ten_bit { 96 } else { 128 };
        let columns = width.div_ceil(col_px) as u64;
        assert!(luma.size >= columns * column_height as u64 * 128, "luma plane size");
        assert!(chroma.size >= columns * column_height as u64 / 2 * 128, "chroma plane size");
        Self::with_planes(width, height, YuvPlanes::Col128 { luma, chroma, column_height, ten_bit, hold }, matrix)
    }

    fn with_planes(width: u32, height: u32, planes: YuvPlanes, matrix: [[f32; 4]; 4]) -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            width,
            height,
            planes,
            matrix,
            upscale: None,
        }
    }

    /// Upscale it on the GPU when drawn larger than it is, as `upscale`
    /// says.
    pub fn with_upscale(mut self, upscale: std::sync::Arc<dyn Upscale>) -> Self {
        self.upscale = Some(upscale);
        self
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Where its samples are.
    pub fn planes(&self) -> &YuvPlanes {
        &self.planes
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl PartialEq for YuvImage {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl Eq for YuvImage {}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl std::fmt::Debug for YuvImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "YuvImage({}, {}x{})", self.id, self.width, self.height)
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl From<std::sync::Arc<YuvImage>> for SurfaceSource {
    fn from(value: std::sync::Arc<YuvImage>) -> Self {
        SurfaceSource::Yuv(value)
    }
}

#[cfg(target_os = "macos")]
impl From<CVPixelBuffer> for SurfaceSource {
    fn from(value: CVPixelBuffer) -> Self {
        SurfaceSource::Surface(value)
    }
}

/// A surface element.
pub struct Surface {
    source: SurfaceSource,
    object_fit: ObjectFit,
    style: StyleRefinement,
}

/// Create a new surface element.
pub fn surface(source: impl Into<SurfaceSource>) -> Surface {
    Surface {
        source: source.into(),
        object_fit: ObjectFit::Contain,
        style: Default::default(),
    }
}

impl Surface {
    /// Set the object fit for the image.
    pub fn object_fit(mut self, object_fit: ObjectFit) -> Self {
        self.object_fit = object_fit;
        self
    }
}

impl Element for Surface {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        let layout_id = window.request_layout(style, [], cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        #[allow(unused_variables)] bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        #[allow(unused_variables)] window: &mut Window,
        _: &mut App,
    ) {
        match &self.source {
            #[cfg(target_os = "macos")]
            SurfaceSource::Surface(surface) => {
                let size = crate::size(surface.get_width().into(), surface.get_height().into());
                let new_bounds = self.object_fit.get_bounds(bounds, size);
                // TODO: Add support for corner_radii
                window.paint_surface(new_bounds, surface.clone());
            }
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            SurfaceSource::Yuv(image) => {
                let size = crate::size(image.width.into(), image.height.into());
                let new_bounds = self.object_fit.get_bounds(bounds, size);
                window.paint_yuv(new_bounds, image.clone());
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }
}

impl IntoElement for Surface {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Styled for Surface {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

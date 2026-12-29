//! A picture the windows draw: an image GPUI uploads as BGRA, or, on Linux and Windows,
//! video the GPU converts from YUV as it draws (see vendor/gpui/PATCHED.md in
//! airsplice-common), which spares the CPU the conversion and uploads 12
//! bits a pixel, not 32.

use std::sync::Arc;

use gpui::{AnyElement, DevicePixels, IntoElement, ObjectFit, RenderImage, Size, Styled, StyledImage, Window, img};

use crate::media::Picture;
use crate::output::Pixels;

/// A picture to draw, cheap to clone.
#[derive(Clone)]
pub enum Frame {
    Image(Arc<RenderImage>),
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
    Yuv(Arc<Yuv>),
}

/// 4:2:0 video for the GPU, and its BGRA once something on the CPU needs
/// it (sharing with other apps).
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
pub struct Yuv {
    image: Arc<gpui::YuvImage>,
    bgra: std::sync::OnceLock<Vec<u8>>,
    /// A hardware decoder's picture copied out as NV12, once something
    /// sends it as planes; `None` inside if it could not be read.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    nv12: std::sync::OnceLock<Option<(crate::media::video::yuv::Plane, crate::media::video::yuv::Plane)>>,
}

#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
impl Yuv {
    fn new(image: gpui::YuvImage) -> Arc<Yuv> {
        Arc::new(Yuv {
            image: Arc::new(image),
            bgra: Default::default(),
            nv12: Default::default(),
        })
    }
}

/// The player's upscaling, as GPUI's renderer asks for it.
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
struct UpscaleLink(Arc<crate::media::upscale::DrawUpscale>);

#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
impl gpui::Upscale for UpscaleLink {
    fn budget(&self) -> Option<std::time::Duration> {
        self.0.budget()
    }

    fn report(&self, report: gpui::UpscaleReport) {
        use crate::media::upscale::Status;
        self.0.report(match report {
            gpui::UpscaleReport::NotNeeded => Status::NotNeeded,
            gpui::UpscaleReport::Active { from, to } => Status::Active { from, to },
            gpui::UpscaleReport::TooSlow => Status::TooSlow,
        });
    }
}

impl Frame {
    /// A decoded picture, `width` x `height`; `upscale`, the player's, for
    /// pictures upscaled where they are drawn.
    #[cfg_attr(not(any(target_os = "linux", target_os = "freebsd", target_os = "windows")), allow(unused_variables))]
    pub fn new(width: u32, height: u32, picture: Picture, upscale: Option<Arc<crate::media::upscale::DrawUpscale>>) -> Self {
        #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
        let link = |image: gpui::YuvImage| match &upscale {
            Some(u) => image.with_upscale(Arc::new(UpscaleLink(u.clone()))),
            None => image,
        };
        let _t = crate::media::timing::IMAGE.time();
        match picture {
            Picture::Bgra(bgra) => Frame::Image(image(width, height, bgra)),
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
            Picture::Nv12 { y, cb_cr } => {
                let matrix = crate::media::video::yuv::gpu_matrix(height as usize);
                Frame::Yuv(Yuv::new(link(gpui::YuvImage::new(width, height, y, cb_cr, matrix))))
            }
            // Already GPUI's picture, made by the decoder that lent it.
            #[cfg(target_os = "linux")]
            Picture::Lent(image) => Frame::Yuv(Yuv::new(link(image))),
            #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "windows")))]
            nv12 @ Picture::Nv12 { .. } => Frame::Image(image(width, height, nv12.into_bgra(width, height))),
        }
    }

    /// Whether the GPU converts (and upscales) it as it draws.
    pub fn is_drawn_yuv(&self) -> bool {
        match self {
            Frame::Image(_) => false,
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
            Frame::Yuv(_) => true,
        }
    }

    pub fn size(&self) -> Size<DevicePixels> {
        match self {
            Frame::Image(image) => image.size(0),
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
            Frame::Yuv(yuv) => gpui::size(DevicePixels(yuv.image.width() as i32), DevicePixels(yuv.image.height() as i32)),
        }
    }

    /// Whether both are the same picture.
    pub fn ptr_eq(&self, other: &Frame) -> bool {
        self.id() == other.id()
    }

    /// Identifies the picture while it is alive.
    pub fn id(&self) -> usize {
        match self {
            Frame::Image(image) => Arc::as_ptr(image) as usize,
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
            Frame::Yuv(yuv) => Arc::as_ptr(yuv) as usize,
        }
    }

    /// BGRA, converting video on the CPU (once) if need be.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Frame::Image(image) => image.as_bytes(0),
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
            Frame::Yuv(yuv) => Some(yuv.bgra()),
        }
    }

    /// The picture as the outputs to other apps take it.
    pub fn pixels(&self) -> Arc<dyn Pixels> {
        match self {
            Frame::Image(image) => image.clone(),
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
            Frame::Yuv(yuv) => yuv.clone(),
        }
    }

    /// The picture filling its box (`ObjectFit::Contain`), placed absolutely.
    pub fn element(&self) -> AnyElement {
        match self {
            Frame::Image(image) => img(image.clone()).absolute().inset_0().size_full().object_fit(ObjectFit::Contain).into_any_element(),
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
            Frame::Yuv(yuv) => gpui::surface(yuv.image.clone()).absolute().inset_0().size_full().object_fit(ObjectFit::Contain).into_any_element(),
        }
    }

    /// Free what the window holds for it. Video textures free themselves
    /// once no longer drawn.
    pub fn release(self, window: &mut Window) {
        match self {
            Frame::Image(image) => {
                let _ = window.drop_image(image);
            }
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
            Frame::Yuv(_) => {}
        }
    }
}

impl From<Arc<RenderImage>> for Frame {
    fn from(image: Arc<RenderImage>) -> Self {
        Frame::Image(image)
    }
}

/// BGRA pixels as GPUI's image (GPUI treats the buffer as BGRA whatever the
/// image type's name).
pub fn image(width: u32, height: u32, bgra: Vec<u8>) -> Arc<RenderImage> {
    let buffer = image::RgbaImage::from_raw(width, height, bgra).expect("frame buffer matches its dimensions");
    Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
}

#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
impl Yuv {
    fn bgra(&self) -> &[u8] {
        let image = &self.image;
        self.bgra.get_or_init(|| {
            let (w, h) = (image.width() as usize, image.height() as usize);
            match image.planes() {
                gpui::YuvPlanes::Nv12 { y, cb_cr } => crate::media::video::yuv::nv12_to_bgra((**y).as_ref(), (**cb_cr).as_ref(), w, h),
                // The Raspberry Pi HEVC decoder's own buffers.
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                gpui::YuvPlanes::Col128 { .. } => crate::media::video::lent_bgra(image),
            }
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
impl Pixels for Yuv {
    fn size(&self) -> (u32, u32) {
        (self.image.width(), self.image.height())
    }
    fn bgra(&self) -> &[u8] {
        Yuv::bgra(self)
    }

    /// The planes as decoded, for HD video: its colour is what the
    /// outputs' planes carry (BT.709). Smaller video, taken as BT.601,
    /// goes by way of BGRA.
    fn planes(&self) -> Option<crate::output::Planes<'_>> {
        use crate::output::{Chroma, Planes};
        if !crate::media::video::yuv::is_bt709(self.image.height() as usize) {
            return None;
        }
        match self.image.planes() {
            gpui::YuvPlanes::Nv12 { y, cb_cr } => Some(Planes { y: (**y).as_ref(), chroma: Chroma::Pairs((**cb_cr).as_ref()) }),
            // The Raspberry Pi HEVC decoder's own buffers.
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            gpui::YuvPlanes::Col128 { .. } => {
                let copied = self.nv12.get_or_init(|| crate::media::video::lent_nv12(&self.image));
                copied.as_ref().map(|(y, cb_cr)| Planes { y, chroma: Chroma::Pairs(cb_cr) })
            }
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "freebsd", target_os = "windows")))]
mod tests {
    use super::*;
    use crate::media::video::yuv::Plane;
    use crate::output::Chroma;

    fn video(width: u32, height: u32) -> Frame {
        let (w, h) = (width as usize, height as usize);
        let (mut y, mut cb_cr) = (Plane::new(w * h), Plane::new(w.div_ceil(2) * h.div_ceil(2) * 2));
        y.fill(77);
        cb_cr.fill(99);
        Frame::new(width, height, Picture::Nv12 { y, cb_cr }, None)
    }

    #[test]
    fn hd_video_is_shared_as_the_planes_it_was_decoded_to() {
        let pixels = video(1280, 720).pixels();
        let planes = pixels.planes().expect("HD video has planes");
        assert!(planes.y.len() == 1280 * 720 && planes.y.iter().all(|&v| v == 77));
        match planes.chroma {
            Chroma::Pairs(pairs) => assert!(pairs.len() == 640 * 360 * 2 && pairs.iter().all(|&v| v == 99)),
            Chroma::Halves { .. } => panic!("4:2:0 video has pairs"),
        }
        // Smaller video is taken as BT.601, which the planes sent are not:
        // it goes as BGRA.
        let small = video(640, 360).pixels();
        assert!(small.planes().is_none());
        assert_eq!(small.bgra().len(), 640 * 360 * 4);
    }
}

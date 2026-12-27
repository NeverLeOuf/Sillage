//! Image de l'aperçu restée sur la carte, à importer avec EGL (« dma_buf »).

use gst_video::prelude::*;
use gstreamer as gst;
use gstreamer_allocators as gst_alloc;
use gstreamer_video as gst_video;
use std::os::fd::RawFd;

pub struct Shared {
    /// Reste ouvert tant que cette valeur existe. Ne pas le fermer.
    pub fd: RawFd,
    /// Format DRM, par exemple « XR24 ».
    pub fourcc: u32,
    pub modifier: u64,
    pub stride: u32,
    pub offset: u32,
    /// Empêche GStreamer de réutiliser l'image.
    pub(super) _keep: gst::Buffer,
}

impl Shared {
    /// `None` si l'image n'est pas une seule surface RVB partagée.
    pub(super) fn new(s: &gst::Sample) -> Option<(u32, u32, Shared)> {
        let info = gst_video::VideoInfoDmaDrm::from_caps(s.caps()?).ok()?;
        let b = s.buffer_owned()?;
        let meta = b.meta::<gst_video::VideoMeta>()?;
        let (stride, offset) = (*meta.stride().first()?, *meta.offset().first()?);
        if meta.n_planes() != 1 || b.n_memory() != 1 {
            return None;
        }
        let m = b.peek_memory(0);
        let fd = m.downcast_memory_ref::<gst_alloc::DmaBufMemory>()?.fd();
        let offset = offset + m.offset();
        let shared = Shared { fd, fourcc: info.fourcc(), modifier: info.modifier(), stride: stride.try_into().ok()?, offset: offset.try_into().ok()?, _keep: b.clone() };
        Some((info.width(), info.height(), shared))
    }
}

/// Garde les formats « XR24:0x… » que la fenêtre sait lire. Une surface compressée (DCC) aurait plusieurs plans.
pub fn readable(formats: impl Iterator<Item = String>) -> Vec<String> {
    let simple = |m: u64| m >> 56 != 2 || m >> 13 & 1 == 0;
    let good = |f: &String| {
        let (name, modifier) = f.split_once(':').unwrap_or((f, "0x0"));
        ["XR24", "AR24", "XB24", "AB24"].contains(&name) && u64::from_str_radix(modifier.trim_start_matches("0x"), 16).is_ok_and(simple)
    };
    formats.filter(good).collect()
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "dmabuf {:08x}:{:016x}", self.fourcc, self.modifier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gst_alloc::prelude::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// Une image « dma_buf » se relit telle que GStreamer la donne (ici un simple fichier en mémoire).
    #[test]
    fn a_shared_image_is_described() {
        gst::init().unwrap();
        let caps = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .field("drm-format", "XR24:0x0200000000801b04")
            .field("width", 960i32)
            .field("height", 540i32)
            .build();
        let size = 4096 * 540;
        let file = unsafe { OwnedFd::from_raw_fd(libc::memfd_create(c"image".as_ptr(), 0)) };
        assert_eq!(unsafe { libc::ftruncate(file.as_raw_fd(), size as i64) }, 0);
        let fd = file.as_raw_fd();
        let memory = unsafe { gst_alloc::DmaBufAllocator::new().alloc_dmabuf(file, size) }.unwrap();
        let mut b = gst::Buffer::new();
        let edit = b.get_mut().unwrap();
        edit.append_memory(memory);
        gst_video::VideoMeta::add_full(edit, gst_video::VideoFrameFlags::empty(), gst_video::VideoFormat::Bgrx, 960, 540, &[0], &[4096]).unwrap();
        let (w, h, s) = Shared::new(&gst::Sample::builder().buffer(&b).caps(&caps).build()).unwrap();
        assert_eq!((w, h, s.fd, s.stride, s.offset, s.modifier), (960, 540, fd, 4096, 0, 0x0200_0000_0080_1b04));
        assert_eq!(&s.fourcc.to_le_bytes(), b"XR24");
    }
}

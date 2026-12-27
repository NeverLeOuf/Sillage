//! Image de l'aperçu restée sur la carte, à importer avec EGL (« dma_buf »).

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
    pub(super) _keep: gstreamer::Buffer,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "dmabuf {:08x}:{:016x}", self.fourcc, self.modifier)
    }
}

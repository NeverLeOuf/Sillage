//! Aperçu qui ne quitte pas la carte graphique : l'image du moteur est ouverte dans OpenGL, copiée dans une
//! texture à nous, puis rendue aussitôt au moteur, qui n'en a que trois.
//!
//! Tout échec est définitif pour cette fenêtre : le moteur envoie alors l'image par la mémoire, comme avant.

use crate::engine::api::PreviewFrame;
use crate::engine::platform::share::Shared;
use eframe::egui::TextureId;
use eframe::glow::{self, HasContext};
use std::ffi::{c_void, CStr};

pub type Loader<'a> = &'a dyn Fn(&CStr) -> *const c_void;

/// Notre copie de la dernière image.
struct Last {
    texture: glow::Texture,
    target: glow::Framebuffer,
    size: (u32, u32),
    id: TextureId,
}

pub struct Importer {
    system: system::Importer,
    copy: Option<Last>,
}

impl Importer {
    /// `None` si cette fenêtre ne sait pas ouvrir une image de la carte.
    pub fn new(load: Loader) -> Option<Importer> {
        match system::Importer::new(load) {
            Ok(system) => Some(Importer { system, copy: None }),
            Err(e) => {
                crate::log!("aperçu par la mémoire : {e}");
                None
            }
        }
    }

    pub fn show(&mut self, window: &mut eframe::Frame, frame: &PreviewFrame, image: &Shared) -> Result<TextureId, String> {
        let gl = window.gl().ok_or("pas d'OpenGL")?.clone();
        let size = (frame.width, frame.height);
        unsafe {
            if self.copy.as_ref().is_none_or(|c| c.size != size) {
                let texture = empty_texture(&gl)?;
                gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, size.0 as i32, size.1 as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
                let target = gl.create_framebuffer()?;
                if let Some(old) = self.copy.take() {
                    // La texture appartient désormais à egui, qui la supprime avec la fenêtre.
                    gl.delete_framebuffer(old.target);
                }
                self.copy = Some(Last { texture, target, size, id: window.register_native_glow_texture(texture) });
            }
            let copy = self.copy.as_ref().ok_or("aperçu")?;
            while gl.get_error() != glow::NO_ERROR {}
            let opened = self.system.open(&gl, frame, image)?;
            let copied = blit(&gl, opened, copy);
            self.system.close(&gl);
            copied.map(|()| copy.id)
        }
    }
}

unsafe fn empty_texture(gl: &glow::Context) -> Result<glow::Texture, String> {
    let t = gl.create_texture()?;
    gl.bind_texture(glow::TEXTURE_2D, Some(t));
    for (what, value) in [(glow::TEXTURE_MIN_FILTER, glow::LINEAR), (glow::TEXTURE_MAG_FILTER, glow::LINEAR), (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE), (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE)] {
        gl.tex_parameter_i32(glow::TEXTURE_2D, what, value as i32);
    }
    Ok(t)
}

unsafe fn blit(gl: &glow::Context, from: glow::Texture, to: &Last) -> Result<(), String> {
    let source = gl.create_framebuffer()?;
    let attach = |target, buffer, texture| {
        gl.bind_framebuffer(target, Some(buffer));
        gl.framebuffer_texture_2d(target, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
        gl.check_framebuffer_status(target) == glow::FRAMEBUFFER_COMPLETE
    };
    let ready = attach(glow::READ_FRAMEBUFFER, source, from) & attach(glow::DRAW_FRAMEBUFFER, to.target, to.texture);
    if ready {
        let (w, h) = (to.size.0 as i32, to.size.1 as i32);
        // Un cadre resté d'un dessin précédent couperait la copie.
        gl.disable(glow::SCISSOR_TEST);
        gl.blit_framebuffer(0, 0, w, h, 0, 0, w, h, glow::COLOR_BUFFER_BIT, glow::NEAREST);
    }
    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
    gl.delete_framebuffer(source);
    match gl.get_error() {
        glow::NO_ERROR if ready => Ok(()),
        e => Err(format!("copie refusée par OpenGL ({e:#x})")),
    }
}

/// Fonction OpenGL ou système, trouvée par son nom.
unsafe fn find<F: Copy>(load: Loader, name: &CStr) -> Result<F, String> {
    let p = load(name);
    if p.is_null() {
        return Err(format!("{} manque", name.to_string_lossy()));
    }
    Ok(std::mem::transmute_copy(&p))
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;

    type GetProc = unsafe extern "C" fn(*const std::ffi::c_char) -> *const c_void;
    type Current = unsafe extern "C" fn() -> *mut c_void;
    type QueryString = unsafe extern "C" fn(*mut c_void, i32) -> *const std::ffi::c_char;
    type CreateImage = unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void;
    type DestroyImage = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
    type TargetTexture = unsafe extern "C" fn(u32, *mut c_void);

    const EXTENSIONS: i32 = 0x3055;
    const LINUX_DMA_BUF: u32 = 0x3270;
    const NO_MODIFIER: u64 = 0x00ff_ffff_ffff_ffff;

    pub struct Importer {
        display: *mut c_void,
        modifiers: bool,
        create: CreateImage,
        destroy: DestroyImage,
        target: TargetTexture,
        opened: Option<(*mut c_void, glow::Texture)>,
    }

    impl Importer {
        pub fn new(_: Loader) -> Result<Importer, String> {
            unsafe {
                // Déjà chargée par la fenêtre si elle s'en sert.
                let lib = libc::dlopen(c"libEGL.so.1".as_ptr(), libc::RTLD_LAZY);
                if lib.is_null() {
                    return Err("EGL absent".into());
                }
                let own = |n: &CStr| libc::dlsym(lib, n.as_ptr()) as *const c_void;
                let proc: GetProc = find(&own, c"eglGetProcAddress")?;
                let context: Current = find(&own, c"eglGetCurrentContext")?;
                let current: Current = find(&own, c"eglGetCurrentDisplay")?;
                let query: QueryString = find(&own, c"eglQueryString")?;
                let display = current();
                if context().is_null() || display.is_null() {
                    return Err("la fenêtre n'utilise pas EGL".into());
                }
                let list = query(display, EXTENSIONS);
                let list = if list.is_null() { "".into() } else { CStr::from_ptr(list).to_string_lossy() };
                let has = |e: &str| list.split(' ').any(|x| x == e);
                if !has("EGL_EXT_image_dma_buf_import") {
                    return Err("EGL n'ouvre pas les images partagées".into());
                }
                let load = |n: &CStr| proc(n.as_ptr());
                Ok(Importer {
                    display,
                    modifiers: has("EGL_EXT_image_dma_buf_import_modifiers"),
                    create: find(&load, c"eglCreateImageKHR")?,
                    destroy: find(&load, c"eglDestroyImageKHR")?,
                    target: find(&load, c"glEGLImageTargetTexture2DOES")?,
                    opened: None,
                })
            }
        }

        pub unsafe fn open(&mut self, gl: &glow::Context, frame: &PreviewFrame, s: &Shared) -> Result<glow::Texture, String> {
            // Largeur, hauteur, format, puis le seul plan : descripteur, décalage et longueur de ligne.
            let mut list = vec![0x3057, frame.width as i32, 0x3056, frame.height as i32, 0x3271, s.fourcc as i32, 0x3272, s.fd, 0x3273, s.offset as i32, 0x3274, s.stride as i32];
            if s.modifier != NO_MODIFIER {
                if self.modifiers {
                    list.extend([0x3443, s.modifier as u32 as i32, 0x3444, (s.modifier >> 32) as i32]);
                } else if s.modifier != 0 {
                    return Err("EGL ne connaît pas l'agencement de l'image".into());
                }
            }
            list.push(0x3038);
            let image = (self.create)(self.display, std::ptr::null_mut(), LINUX_DMA_BUF, std::ptr::null_mut(), list.as_ptr());
            if image.is_null() {
                return Err("EGL refuse l'image".into());
            }
            let texture = empty_texture(gl).inspect_err(|_| {
                (self.destroy)(self.display, image);
            })?;
            (self.target)(glow::TEXTURE_2D, image);
            self.opened = Some((image, texture));
            Ok(texture)
        }

        pub unsafe fn close(&mut self, gl: &glow::Context) {
            if let Some((image, texture)) = self.opened.take() {
                gl.delete_texture(texture);
                (self.destroy)(self.display, image);
            }
        }
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::collections::HashMap;
    use windows::core::Interface;
    use windows::Win32::Foundation::{HANDLE, HMODULE};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::{D3D11CreateDevice, ID3D11Device, ID3D11Texture2D, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

    type OpenDevice = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
    type CloseDevice = unsafe extern "system" fn(*mut c_void) -> i32;
    type Register = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32) -> *mut c_void;
    type Unregister = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    type Lock = unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> i32;

    const READ_ONLY: u32 = 0;

    struct Device {
        luid: (u32, i32),
        d3d: ID3D11Device,
        shared: *mut c_void,
        /// Textures du moteur déjà ouvertes : il n'en a que trois, qui reviennent sans cesse.
        known: HashMap<isize, (*mut c_void, glow::Texture, ID3D11Texture2D)>,
    }

    pub struct Importer {
        open: OpenDevice,
        close: CloseDevice,
        register: Register,
        unregister: Unregister,
        lock: Lock,
        unlock: Lock,
        device: Option<Device>,
        locked: Option<*mut c_void>,
    }

    impl Importer {
        pub fn new(load: Loader) -> Result<Importer, String> {
            unsafe {
                Ok(Importer {
                    open: find(load, c"wglDXOpenDeviceNV")?,
                    close: find(load, c"wglDXCloseDeviceNV")?,
                    register: find(load, c"wglDXRegisterObjectNV")?,
                    unregister: find(load, c"wglDXUnregisterObjectNV")?,
                    lock: find(load, c"wglDXLockObjectsNV")?,
                    unlock: find(load, c"wglDXUnlockObjectsNV")?,
                    device: None,
                    locked: None,
                })
            }
        }

        unsafe fn forget(&mut self, gl: Option<&glow::Context>) {
            let Some(d) = self.device.take() else { return };
            for (object, texture, _) in d.known.into_values() {
                (self.unregister)(d.shared, object);
                if let Some(gl) = gl {
                    gl.delete_texture(texture);
                }
            }
            (self.close)(d.shared);
        }

        pub unsafe fn open(&mut self, gl: &glow::Context, _: &PreviewFrame, s: &Shared) -> Result<glow::Texture, String> {
            // Une nouvelle capture apporte d'autres textures : on repart de zéro plutôt que d'en garder d'inutiles.
            if self.device.as_ref().is_some_and(|d| d.luid != s.luid || d.known.len() >= 6 && !d.known.contains_key(&s.handle)) {
                self.forget(Some(gl));
            }
            if self.device.is_none() {
                let d3d = device(s.luid)?;
                let shared = (self.open)(d3d.as_raw());
                if shared.is_null() {
                    return Err("la fenêtre et la capture ne sont pas sur la même carte graphique".into());
                }
                self.device = Some(Device { luid: s.luid, d3d, shared, known: HashMap::new() });
            }
            let d = self.device.as_mut().ok_or("aperçu")?;
            if !d.known.contains_key(&s.handle) {
                let mut t: Option<ID3D11Texture2D> = None;
                d.d3d.OpenSharedResource(HANDLE(s.handle as *mut _), &mut t).map_err(|e| format!("texture partagée : {e}"))?;
                let t = t.ok_or("texture partagée absente")?;
                let texture = gl.create_texture()?;
                let object = (self.register)(d.shared, t.as_raw(), texture.0.get(), glow::TEXTURE_2D, READ_ONLY);
                if object.is_null() {
                    gl.delete_texture(texture);
                    return Err("OpenGL refuse la texture partagée".into());
                }
                d.known.insert(s.handle, (object, texture, t));
            }
            let (object, texture, _) = &d.known[&s.handle];
            let mut o = *object;
            if (self.lock)(d.shared, 1, &mut o) == 0 {
                return Err("texture partagée occupée".into());
            }
            self.locked = Some(o);
            Ok(*texture)
        }

        pub unsafe fn close(&mut self, _: &glow::Context) {
            if let (Some(mut o), Some(d)) = (self.locked.take(), &self.device) {
                (self.unlock)(d.shared, 1, &mut o);
            }
        }
    }

    impl Drop for Importer {
        fn drop(&mut self) {
            unsafe { self.forget(None) }
        }
    }

    unsafe fn device(luid: (u32, i32)) -> Result<ID3D11Device, String> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| e.to_string())?;
        let mut n = 0;
        while let Ok(a) = factory.EnumAdapters1(n) {
            n += 1;
            if !a.GetDesc1().is_ok_and(|d| (d.AdapterLuid.LowPart, d.AdapterLuid.HighPart) == luid) {
                continue;
            }
            let mut d = None;
            D3D11CreateDevice(&a, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0), None, D3D11_SDK_VERSION, Some(&mut d), None, None).map_err(|e| e.to_string())?;
            return d.ok_or("Direct3D".into());
        }
        Err("carte graphique introuvable".into())
    }
}

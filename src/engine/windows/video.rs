//! Image sous Windows : Windows Graphics Capture -> conversion NV12 -> encodeurs AMF.
//! L'image ne passe jamais par le processeur, et rien n'est injecté dans le jeu.
//!
//! Une seule capture sert à tout. Chaque sortie ajoute ou retire son encodeur sans toucher aux autres.

use crate::hold::Hold;
use super::amf::{Decoded, Decoder, Encoder};
use super::compose::Canvas;
use super::sound::now;
use super::target::Target;
use super::{Ctx, Res};
use crate::bits::{to_sample, Codec, Sample};
use crate::engine::share_video::Job;
use super::share::Shared;
use crate::engine::api::{Preview, PreviewFrame, PreviewImage, Thumbnail};
use crate::engine::output::Picture;
use crate::engine::video::{copy, output_size, shrink, bench_picture, EncoderSpec, Info, Rate, Shape, BENCH, PREVIEW_FPS};
use crate::log;
use std::collections::{HashMap, VecDeque};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{factory, BOOL, GUID, Interface, PCWSTR};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

/// Images NV12 en rotation. Chaque encodeur peut en garder plusieurs en attente.
const RING: usize = 14;
/// Au-delà, l'encodeur est débordé : on perd l'image au lieu de freiner la capture et le jeu.
const MAX_IN_FLIGHT: usize = 5;
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

/// Carte graphique reliée à l'écran du jeu.
unsafe fn adapter_for(monitor: HMONITOR) -> Res<IDXGIAdapter1> {
    let f: IDXGIFactory1 = CreateDXGIFactory1().ctx("DXGI")?;
    let mut i = 0;
    while let Ok(a) = f.EnumAdapters1(i) {
        let mut o = 0;
        while let Ok(out) = a.EnumOutputs(o) {
            if out.GetDesc().is_ok_and(|d| d.Monitor == monitor) {
                if let Ok(d) = a.GetDesc1() {
                    let end = d.Description.iter().position(|c| *c == 0).unwrap_or(128);
                    log!("Carte : {}", String::from_utf16_lossy(&d.Description[..end]));
                }
                return Ok(a);
            }
            o += 1;
        }
        i += 1;
    }
    Err("aucune carte graphique ne correspond à l'écran du jeu".into())
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Turn {
    /// L'image de l'écran devient de la vidéo NV12.
    ToVideo,
    /// Une image NV12 redevient du RVB, pour l'aperçu.
    ToRgb,
    /// Pareil, dans une texture que la fenêtre peut ouvrir.
    Share,
    /// NV12 vers NV12, en plus petit, pour le stream.
    Shrink,
}

pub(super) struct Converter {
    ctx: ID3D11VideoContext,
    dev: ID3D11VideoDevice,
    proc_: ID3D11VideoProcessor,
    list: ID3D11VideoProcessorEnumerator,
    pub(super) outs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    ins: HashMap<(usize, u32), ID3D11VideoProcessorInputView>,
    size: (u32, u32),
}

impl Converter {
    /// `count` images de sortie.
    pub(super) unsafe fn new(d3d: &ID3D11Device, ctx: &ID3D11DeviceContext, src: SizeInt32, (w, h): (u32, u32), fps: u32, count: usize, turn: Turn) -> Res<Self> {
        let dev: ID3D11VideoDevice = d3d.cast().ctx("ID3D11VideoDevice")?;
        let ctx: ID3D11VideoContext = ctx.cast().ctx("ID3D11VideoContext")?;
        let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: src.Width as u32,
            InputHeight: src.Height as u32,
            OutputFrameRate: rate,
            OutputWidth: w,
            OutputHeight: h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let list = dev.CreateVideoProcessorEnumerator(&desc).ctx("Convertisseur vidéo")?;
        let proc_ = dev.CreateVideoProcessor(&list, 0).ctx("Convertisseur vidéo")?;
        let mut outs = vec![];
        for _ in 0..count {
            let td = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: if matches!(turn, Turn::ToRgb | Turn::Share) { DXGI_FORMAT_B8G8R8A8_UNORM } else { DXGI_FORMAT_NV12 },
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                MiscFlags: if turn == Turn::Share { D3D11_RESOURCE_MISC_SHARED.0 as u32 } else { 0 },
                ..Default::default()
            };
            let mut tex = None;
            d3d.CreateTexture2D(&td, None, Some(&mut tex)).ctx("Texture de sortie")?;
            let tex = tex.ok_or("texture vide")?;
            let vd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            dev.CreateVideoProcessorOutputView(&tex, &list, &vd, Some(&mut view)).ctx("Vue de sortie")?;
            outs.push((tex, view.ok_or("vue vide")?));
        }
        // L'écran est en RVB complet, la vidéo en BT.709 à plage limitée. Aucune « amélioration » du pilote.
        if let Ok(c1) = ctx.cast::<ID3D11VideoContext1>() {
            let (screen, video) = (DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            let (from, to) = match turn {
                Turn::ToVideo => (screen, video),
                Turn::ToRgb | Turn::Share => (video, screen),
                Turn::Shrink => (video, video),
            };
            c1.VideoProcessorSetStreamColorSpace1(&proc_, 0, from);
            c1.VideoProcessorSetOutputColorSpace1(&proc_, to);
        }
        ctx.VideoProcessorSetStreamAutoProcessingMode(&proc_, 0, false);
        ctx.VideoProcessorSetStreamFrameFormat(&proc_, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        let me = Converter { ctx, dev, proc_, list, outs, ins: HashMap::new(), size: (w, h) };
        me.fit(src);
        Ok(me)
    }

    /// Place l'image source dans la vidéo sans la déformer.
    unsafe fn fit(&self, src: SizeInt32) {
        let (w, h) = (self.size.0 as f64, self.size.1 as f64);
        let k = (w / src.Width as f64).min(h / src.Height as f64);
        let (dw, dh) = ((src.Width as f64 * k).round() as i32, (src.Height as f64 * k).round() as i32);
        let (x, y) = ((self.size.0 as i32 - dw) / 2, (self.size.1 as i32 - dh) / 2);
        let from = RECT { left: 0, top: 0, right: src.Width, bottom: src.Height };
        let to = RECT { left: x, top: y, right: x + dw, bottom: y + dh };
        self.ctx.VideoProcessorSetStreamSourceRect(&self.proc_, 0, true, Some(&from));
        self.ctx.VideoProcessorSetStreamDestRect(&self.proc_, 0, true, Some(&to));
    }

    unsafe fn run(&mut self, src: &ID3D11Texture2D, slot: usize) -> Res<()> {
        self.run_slice(src, 0, slot)
    }

    /// `slice` : place de l'image si la texture en contient plusieurs, comme celles d'un décodeur.
    pub(super) unsafe fn run_slice(&mut self, src: &ID3D11Texture2D, slice: u32, slot: usize) -> Res<()> {
        let key = (src.as_raw() as usize, slice);
        if !self.ins.contains_key(&key) {
            if self.ins.len() >= RING + 2 {
                self.ins.clear();
            }
            let vd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: slice } },
                ..Default::default()
            };
            let mut v = None;
            self.dev.CreateVideoProcessorInputView(src, &self.list, &vd, Some(&mut v)).ctx("Vue de l'écran")?;
            self.ins.insert(key, v.ok_or("vue vide")?);
        }
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(self.ins.get(&key).cloned()),
            ..Default::default()
        };
        let r = self.ctx.VideoProcessorBlt(&self.proc_, &self.outs[slot].1, 0, std::slice::from_ref(&stream));
        ManuallyDrop::drop(&mut stream.pInputSurface);
        r.ctx("Conversion de l'image")
    }
}

struct Timer(HANDLE);
impl Timer {
    fn new() -> Res<Self> {
        unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
                .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
                .map(Timer)
                .ctx("Minuteur")
        }
    }
    fn until(&self, t: Instant) {
        let d = t.saturating_duration_since(Instant::now());
        if d.is_zero() {
            return;
        }
        let due = -((d.as_nanos() / 100) as i64).max(1);
        unsafe {
            if SetWaitableTimer(self.0, &due, 0, None, None, false).is_ok() {
                WaitForSingleObject(self.0, INFINITE);
            } else {
                std::thread::sleep(d);
            }
        }
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// La source ouverte : carte graphique, file d'images et session de capture.
struct Grab {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    rt: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    closed: Arc<AtomicBool>,
}

impl Drop for Grab {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

impl Grab {
    /// `video` : la carte devra aussi convertir les images pour un encodeur.
    unsafe fn open(target: Target, video: bool) -> Res<Grab> {
        super::com();
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err("la capture Windows (Graphics Capture) n'est pas disponible sur ce PC".into());
        }
        let adapter = adapter_for(target.monitor())?;
        let (mut dev, mut ctx) = (None, None);
        let mut flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        if video {
            flags |= D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        }
        D3D11CreateDevice(
            &adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), flags, None,
            D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx),
        )
        .ctx("Direct3D 11")?;
        let (dev, ctx): (ID3D11Device, ID3D11DeviceContext) = (dev.ok_or("Direct3D")?, ctx.ok_or("Direct3D")?);
        // Les encodeurs utilisent la même carte depuis d'autres fils.
        let _ = ctx.cast::<ID3D11Multithread>().ctx("Direct3D multifil")?.SetMultithreadProtected(true);
        let dxgi: IDXGIDevice = dev.cast().ctx("IDXGIDevice")?;
        // Notre travail est minuscule : il doit passer même quand le jeu occupe la carte à 100 %.
        if let Err(e) = dxgi.SetGPUThreadPriority(7) {
            log!("priorité GPU normale ({})", e.message());
        }
        let rt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).and_then(|i| i.cast()).ctx("Direct3D WinRT")?;

        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ctx("Capture")?;
        let item: GraphicsCaptureItem = match target {
            Target::Screen(m) => interop.CreateForMonitor(HMONITOR(m as _)),
            Target::Window(h) => interop.CreateForWindow(HWND(h as _)),
        }
        .ctx("Capture de la source")?;
        let size = item.Size().ctx("Taille de la source")?;
        if size.Width < 64 || size.Height < 64 {
            return Err("la fenêtre est réduite ou trop petite".into());
        }
        let closed = Arc::new(AtomicBool::new(false));
        let c = closed.clone();
        let _ = item.Closed(&TypedEventHandler::new(move |_, _| {
            c.store(true, SeqCst);
            Ok(())
        }));
        // Deux tampons, dont un que nous gardons : Windows ne copie qu'une image par image de vidéo,
        // même si le jeu tourne à 500 FPS.
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&rt, FORMAT, 2, size).ctx("Capture")?;
        let session = pool.CreateCaptureSession(&item).ctx("Capture")?;
        // Option absente des anciens Windows : sans gravité.
        let _ = session.SetIsBorderRequired(false);
        Ok(Grab { dev, ctx, rt, pool, session, size, closed })
    }

    fn newest(&self) -> Option<Direct3D11CaptureFrame> {
        std::iter::from_fn(|| self.pool.TryGetNextFrame().ok()).last()
    }
}

unsafe fn texture(f: &Direct3D11CaptureFrame) -> Res<ID3D11Texture2D> {
    let access: IDirect3DDxgiInterfaceAccess = f.Surface().and_then(|s| s.cast()).ctx("Image")?;
    access.GetInterface().ctx("Image")
}

/// Texture que le processeur peut lire, de la même taille que `from`.
pub unsafe fn readable(dev: &ID3D11Device, from: &ID3D11Texture2D) -> Res<ID3D11Texture2D> {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    from.GetDesc(&mut d);
    (d.Usage, d.BindFlags, d.MiscFlags) = (D3D11_USAGE_STAGING, 0, 0);
    d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    let mut copy = None;
    dev.CreateTexture2D(&d, None, Some(&mut copy)).ctx("Copie de l'image")?;
    copy.ok_or_else(|| "copie vide".into())
}

/// Lit une texture BVR et la rend en RVB. `f` reçoit les pixels, la largeur, la hauteur et les octets par ligne.
pub unsafe fn read(ctx: &ID3D11DeviceContext, t: &ID3D11Texture2D, f: impl FnOnce(&[u8], usize, usize, usize) -> Thumbnail) -> Res<Thumbnail> {
    map(ctx, t, 0, f)?.ok_or_else(|| "image pas encore prête".into())
}

/// Comme [`read`], mais rend `None` tout de suite si la carte n'a pas fini.
unsafe fn read_if_ready(ctx: &ID3D11DeviceContext, t: &ID3D11Texture2D, f: impl FnOnce(&[u8], usize, usize, usize) -> Thumbnail) -> Res<Option<Thumbnail>> {
    map(ctx, t, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, f)
}

unsafe fn map(ctx: &ID3D11DeviceContext, t: &ID3D11Texture2D, flags: u32, f: impl FnOnce(&[u8], usize, usize, usize) -> Thumbnail) -> Res<Option<Thumbnail>> {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    t.GetDesc(&mut d);
    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
    match ctx.Map(t, 0, D3D11_MAP_READ, flags, Some(&mut m)) {
        Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(None),
        r => r.ctx("Lecture de l'image")?,
    }
    let (w, h, stride) = (d.Width as usize, d.Height as usize, m.RowPitch as usize);
    let mut t2 = f(std::slice::from_raw_parts(m.pData as *const u8, stride * (h - 1) + w * 4), w, h, stride);
    ctx.Unmap(t, 0);
    for p in t2.rgba.as_chunks_mut::<4>().0.iter_mut() {
        p.swap(0, 2);
        p[3] = 255;
    }
    Ok(Some(t2))
}

/// Qui veut des images réduites, et de quelle taille.
struct View {
    size: (u32, u32),
    fps: AtomicU32,
    gpu: bool,
    frame: Box<dyn Fn(PreviewFrame) + Send + Sync>,
}

/// Images en rotation pour l'aperçu.
const VIEWS: usize = 3;

/// Aperçu. Le fil de capture demande seulement à la carte de réduire l'image : il ne la lit jamais.
struct Small {
    view: Arc<View>,
    /// En panne : on ne réessaie pas à chaque image.
    broken: bool,
    conv: Converter,
    next: Instant,
    way: Way,
}

enum Way {
    /// Un autre fil lit les pixels, quand la carte a fini.
    Read { copies: Arc<Vec<(ID3D11Texture2D, AtomicBool)>>, ready: mpsc::Sender<usize> },
    /// La fenêtre affiche la texture elle-même.
    Share { frames: Vec<(isize, Arc<()>)>, luid: (u32, i32), done: ID3D11Query, pending: Option<usize> },
}

impl Small {
    unsafe fn new(g: &Grab, w: u32, h: u32, view: Arc<View>) -> Res<Small> {
        let size = SizeInt32 { Width: w as i32, Height: h as i32 };
        let make = |turn| Converter::new(&g.dev, &g.ctx, size, view.size, PREVIEW_FPS, VIEWS, turn);
        if view.gpu {
            match make(Turn::Share).and_then(|c| Small::shared(g, &c).map(|way| (c, way))) {
                Ok((conv, way)) => return Ok(Small { view, broken: false, conv, next: Instant::now(), way }),
                Err(e) => log!("aperçu lu par le processeur ({e})"),
            }
        }
        let conv = make(Turn::ToRgb)?;
        let copies = (0..VIEWS).map(|_| Ok((readable(&g.dev, &conv.outs[0].0)?, AtomicBool::new(false)))).collect::<Res<Vec<_>>>()?;
        let copies = Arc::new(copies);
        let (ready, rx) = mpsc::channel::<usize>();
        let (c, v, ctx) = (copies.clone(), view.clone(), g.ctx.clone());
        // S'arrête quand la capture abandonne l'aperçu.
        std::thread::spawn(move || {
            for i in rx {
                let limit = Instant::now() + Duration::from_millis(300);
                // Carte chargée par le jeu : on attend ici, sans tenir Direct3D.
                let t = loop {
                    match unsafe { read_if_ready(&ctx, &c[i].0, copy) } {
                        Ok(None) if Instant::now() < limit => std::thread::sleep(Duration::from_millis(2)),
                        r => break r.ok().flatten(),
                    }
                };
                c[i].1.store(false, SeqCst);
                if let Some(t) = t {
                    (v.frame)(PreviewFrame { width: t.width, height: t.height, image: PreviewImage::Cpu(Arc::new(t)) });
                }
            }
        });
        Ok(Small { view, broken: false, conv, next: Instant::now(), way: Way::Read { copies, ready } })
    }

    unsafe fn shared(g: &Grab, conv: &Converter) -> Res<Way> {
        let mut frames = vec![];
        for (t, _) in &conv.outs {
            let r: IDXGIResource = t.cast().ctx("Texture partagée")?;
            frames.push((r.GetSharedHandle().ctx("Texture partagée")?.0 as isize, Arc::new(())));
        }
        let adapter = g.dev.cast::<IDXGIDevice>().and_then(|d| d.GetAdapter()).ctx("Carte graphique")?;
        let luid = adapter.GetDesc().ctx("Carte graphique")?.AdapterLuid;
        let mut done = None;
        g.dev.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut done)).ctx("Texture partagée")?;
        Ok(Way::Share { frames, luid: (luid.LowPart, luid.HighPart), done: done.ok_or("requête vide")?, pending: None })
    }

    unsafe fn step(&mut self, g: &Grab, from: &ID3D11Texture2D) -> Res<()> {
        if let Way::Share { frames, luid, done, pending } = &mut self.way {
            if let Some(i) = *pending {
                // Publiée seulement une fois dessinée ; sinon on repassera à la prochaine image.
                let mut ended = BOOL(0);
                let flags = D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32;
                let r = g.ctx.GetData(&*done, Some(&mut ended as *mut _ as *mut _), size_of::<BOOL>() as u32, flags);
                r.ctx("Aperçu")?;
                if !ended.as_bool() {
                    return Ok(());
                }
                *pending = None;
                let (handle, keep) = &frames[i];
                let shared = Shared { handle: *handle, luid: *luid, _keep: keep.clone() };
                (self.view.frame)(PreviewFrame { width: self.view.size.0, height: self.view.size.1, image: PreviewImage::Gpu(shared) });
            }
        }
        if Instant::now() < self.next {
            return Ok(());
        }
        let step = 1_000_000 / self.view.fps.load(SeqCst).clamp(1, PREVIEW_FPS) as u64;
        // Toutes les images sont encore prises : celle-ci est sautée.
        match &mut self.way {
            Way::Read { copies, ready } => {
                let Some(i) = copies.iter().position(|c| !c.1.load(SeqCst)) else { return Ok(()) };
                self.conv.run(from, i)?;
                g.ctx.CopyResource(&copies[i].0, &self.conv.outs[i].0);
                g.ctx.Flush();
                copies[i].1.store(true, SeqCst);
                let _ = ready.send(i);
            }
            Way::Share { frames, done, pending, .. } => {
                let Some(i) = frames.iter().position(|f| Arc::strong_count(&f.1) == 1) else { return Ok(()) };
                self.conv.run(from, i)?;
                g.ctx.End(&*done);
                g.ctx.Flush();
                *pending = Some(i);
            }
        }
        self.next = Instant::now() + Duration::from_micros(step - 2_000);
        Ok(())
    }
}

/// Une image fixe de la source, réduite, pour l'interface.
pub fn thumbnail(target: Target) -> Res<Thumbnail> {
    // Sur un autre fil : l'appelant garde son propre mode COM.
    std::thread::spawn(move || unsafe {
        let g = Grab::open(target, false)?;
        g.session.StartCapture().ctx("Capture")?;
        let limit = Instant::now() + Duration::from_secs(2);
        let frame = loop {
            if let Some(f) = g.newest() {
                break f;
            }
            if Instant::now() > limit {
                return Err("aucune image".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let from = texture(&frame)?;
        let copy = readable(&g.dev, &from)?;
        g.ctx.CopyResource(&copy, &from);
        read(&g.ctx, &copy, shrink)
    })
    .join()
    .map_err(|_| "image indisponible")?
}

/// Un encodeur branché sur la capture.
struct Lane {
    enc: Encoder,
    /// En panne : elle ne reçoit plus d'images. Les autres encodeurs et la capture continuent.
    dead: AtomicBool,
    failed: Box<dyn Fn(String) + Send + Sync>,
    fps: u32,
    /// Réduit l'image pour cet encodeur seulement. Utilisé par le seul fil de capture.
    small: Option<Mutex<Converter>>,
    /// Numéro de la dernière image envoyée, à la cadence de cet encodeur.
    beat: AtomicU64,
    /// (emplacement, date) des images envoyées et pas encore rendues, dans l'ordre.
    waiting: Mutex<VecDeque<(usize, i64)>>,
    key: AtomicBool,
    stop: AtomicBool,
}

pub struct Branch {
    /// L'un ou l'autre.
    lane: Option<Arc<Lane>>,
    view: Option<Arc<View>>,
    reader: Option<JoinHandle<()>>,
}

/// Ce qui reçoit les images de la capture.
#[derive(Default)]
struct Outputs {
    lanes: Mutex<Vec<Arc<Lane>>>,
    views: Mutex<Vec<Arc<View>>>,
}

type Failed = Arc<dyn Fn(String) + Send + Sync>;

pub struct Capture {
    pub info: Info,
    dev: ID3D11Device,
    outputs: Arc<Outputs>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Capture {
    /// Lance la capture. `failed` est appelé une seule fois si elle s'arrête sans qu'on l'ait demandé.
    pub fn start(target: Target, shape: Shape, failed: impl Fn(String) + Send + 'static) -> Res<Capture> {
        let once = Mutex::new(Some(failed));
        let failed: Failed = Arc::new(move |e| {
            let f = once.hold().take();
            if let Some(f) = f {
                f(e)
            }
        });
        let (outputs, stop): (Arc<Outputs>, Arc<AtomicBool>) = Default::default();
        let (tx, rx) = mpsc::channel();
        let (o, s, f) = (outputs.clone(), stop.clone(), failed.clone());
        let thread = std::thread::Builder::new().name("capture".into()).spawn(move || {
            let mut ready = Some(tx);
            if let Err(e) = unsafe { run(target, shape, &o, &s, &mut ready) } {
                match ready {
                    Some(tx) => drop(tx.send(Err(e))),
                    None => f(e),
                }
            }
        });
        let thread = thread.map_err(|e| e.to_string())?;
        let (info, dev) = rx.recv().map_err(|_| "la capture ne démarre pas")??;
        Ok(Capture { info, dev, outputs, stop, thread: Mutex::new(Some(thread)) })
    }

    /// Ajoute un encodeur pendant que la capture tourne.
    pub fn add(&self, spec: EncoderSpec, packet: impl Fn(Picture) + Send + Sync + 'static, failed: impl Fn(String) + Send + Sync + 'static) -> Res<Branch> {
        let full = (self.info.width, self.info.height);
        let (w, h) = output_size(full.0, full.1, spec.max_height);
        let small = if (w, h) == full {
            None
        } else {
            let src = SizeInt32 { Width: full.0 as i32, Height: full.1 as i32 };
            let ctx = unsafe { self.dev.GetImmediateContext() }.ctx("Direct3D")?;
            Some(Mutex::new(unsafe { Converter::new(&self.dev, &ctx, src, (w, h), spec.fps, MAX_IN_FLIGHT + 1, Turn::Shrink) }?))
        };
        let enc = unsafe { Encoder::new(self.dev.as_raw(), &spec, w, h) }
            .map_err(|e| format!("votre carte n'encode pas en {} : {e}", spec.codec.name()))?;
        let lane = Arc::new(Lane { failed: Box::new(failed), dead: AtomicBool::new(false), enc, fps: spec.fps, small, beat: AtomicU64::new(u64::MAX), waiting: Default::default(), key: AtomicBool::new(true), stop: AtomicBool::new(false) });
        let l = lane.clone();
        let reader = std::thread::Builder::new().name("encodeur".into()).spawn(move || {
            super::urgent();
            loop {
            match l.enc.output() {
                Ok(Some(d)) if d.is_empty() => {
                    if l.stop.load(SeqCst) {
                        return;
                    }
                }
                Ok(Some(d)) => {
                    // Sans images B, elles sortent dans l'ordre où elles sont entrées.
                    let Some((_, pts)) = l.waiting.hold().pop_front() else { continue };
                    let mut s = to_sample(spec.codec, &d);
                    if s.key && s.headers.is_empty() {
                        s.headers = l.enc.headers.clone();
                    }
                    packet(Picture { pts, sample: Arc::new(s) });
                }
                Ok(None) => return,
                Err(e) => return l.fail(e),
            }
            }
        });
        let reader = reader.map_err(|e| e.to_string())?;
        self.outputs.lanes.hold().push(lane.clone());
        Ok(Branch { lane: Some(lane), view: None, reader: Some(reader) })
    }

    /// Petites images pour la fenêtre.
    pub fn add_preview(&self, size: (u32, u32), want: Preview, frame: impl Fn(PreviewFrame) + Send + Sync + 'static, _failed: impl Fn(String) + Send + Sync + 'static) -> Res<Branch> {
        let v = Arc::new(View { size, fps: AtomicU32::new(want.fps), gpu: want.gpu, frame: Box::new(frame) });
        self.outputs.views.hold().push(v.clone());
        Ok(Branch { lane: None, view: Some(v), reader: None })
    }

    /// Change la cadence d'un aperçu qui tourne.
    pub fn set_preview_fps(&self, b: &Branch, fps: u32) {
        if let Some(v) = &b.view {
            v.fps.store(fps, SeqCst);
        }
    }

    /// Demande une image clé tout de suite, pour qu'un enregistrement démarre sans attendre.
    pub fn force_key(&self, b: &Branch) {
        if let Some(l) = &b.lane {
            l.key.store(true, SeqCst);
        }
    }

    pub fn remove(&self, mut b: Branch) {
        let Some(lane) = b.lane.take() else {
            let view = b.view.take();
            self.outputs.views.hold().retain(|v| !view.as_ref().is_some_and(|b| Arc::ptr_eq(v, b)));
            return;
        };
        self.outputs.lanes.hold().retain(|l| !Arc::ptr_eq(l, &lane));
        lane.enc.drain();
        // Si le pilote n'annonce jamais la fin du flux, on ne l'attend pas éternellement.
        let limit = Instant::now() + Duration::from_secs(2);
        while b.reader.as_ref().is_some_and(|r| !r.is_finished()) && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(5));
        }
        lane.stop.store(true, SeqCst);
        if let Some(r) = b.reader.take() {
            let _ = r.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Les encodeurs lisent des images de la capture : ils s'arrêtent d'abord.
        for l in self.outputs.lanes.hold().drain(..) {
            l.stop.store(true, SeqCst);
        }
        self.stop.store(true, SeqCst);
        let thread = self.thread.hold().take();
        if let Some(t) = thread {
            let _ = t.join();
        }
    }
}

type Ready = Option<mpsc::Sender<Res<(Info, ID3D11Device)>>>;

/// Une image de sortie que ni la dernière image ni un encodeur n'utilise.
fn free_slot(lanes: &Mutex<Vec<Arc<Lane>>>, current: Option<usize>) -> Option<usize> {
    let lanes = lanes.hold();
    let busy: Vec<usize> = lanes.iter().filter(|l| l.small.is_none()).flat_map(|l| l.waiting.hold().iter().map(|w| w.0).collect::<Vec<_>>()).collect();
    (0..RING).find(|i| Some(*i) != current && !busy.contains(i))
}

unsafe fn run(target: Target, shape: Shape, outputs: &Outputs, stop: &AtomicBool, ready: &mut Ready) -> Res<()> {
    let (fps, lanes) = (shape.fps, &outputs.lanes);
    super::urgent();
    let mut g = Grab::open(target, true)?;
    // La taille est fixée ici. Si la fenêtre change ensuite, l'image est mise à l'échelle : un
    // fichier vidéo ne peut pas changer de taille en route.
    let (w, h) = output_size(g.size.Width as u32, g.size.Height as u32, shape.max_height);
    let mut canvas = if shape.stage.is_some() { Some(Canvas::new(&g.dev, (w, h))?) } else { None };
    // Assemblée, l'image a déjà la bonne taille.
    let source = |s: SizeInt32| if shape.stage.is_some() { SizeInt32 { Width: w as i32, Height: h as i32 } } else { s };
    let mut conv = Converter::new(&g.dev, &g.ctx, source(g.size), (w, h), fps, RING, Turn::ToVideo)?;
    let _ = g.session.SetIsCursorCaptureEnabled(true);
    let half = Duration::from_nanos(500_000_000 / fps as u64);
    let _ = g.session.SetMinUpdateInterval(windows_time::TimeSpan::try_from(half).unwrap_or_default());
    let timer = Timer::new()?;
    g.session.StartCapture().ctx("Démarrage de la capture")?;

    let mut previews: Vec<Small> = vec![];
    let mut held = None;
    let mut slot: Option<usize> = None;
    let mut start = (Instant::now(), now());
    let mut tick = 0u64;
    while !stop.load(SeqCst) {
        if g.closed.load(SeqCst) {
            return Err("la fenêtre ou l'écran partagé a été fermé".into());
        }
        if let Some(f) = g.newest() {
            let size = f.ContentSize().ctx("Taille de l'image")?;
            if size != g.size && size.Width > 0 && size.Height > 0 {
                // Changement de résolution en cours de partie.
                g.size = size;
                held = None;
                drop(f);
                conv.ins.clear();
                g.pool.Recreate(&g.rt, FORMAT, 2, size).ctx("Changement de résolution")?;
                conv.fit(source(size));
            } else if canvas.is_some() {
                held = Some(f);
            } else {
                if let Some(i) = free_slot(lanes, slot) {
                    conv.run(&texture(&f)?, i)?;
                    slot = Some(i);
                    // Gardée jusqu'à la prochaine : la carte peut encore être en train de la lire.
                    held = Some(f);
                }
            }
        }
        // Une caméra bouge même si le jeu est figé : la scène est redessinée à chaque image de la vidéo.
        if let (Some(c), Some(stage), Some(f)) = (&mut canvas, &shape.stage, &held) {
            let now = (start.0.elapsed().as_secs_f64() * fps as f64 + 0.1) as u64;
            if let Some(i) = free_slot(lanes, slot).filter(|_| slot.is_none() || now >= tick) {
                c.draw(&texture(f)?, (g.size.Width as u32, g.size.Height as u32), &stage.layers())?;
                conv.run(&c.texture, i)?;
                slot = Some(i);
            }
        }
        let Some(cur) = slot else {
            // La première image peut tarder si l'écran est figé.
            if start.0.elapsed() > Duration::from_secs(5) {
                return Err("aucune image reçue de Windows en 5 secondes".into());
            }
            timer.until(Instant::now() + Duration::from_millis(5));
            continue;
        };
        if let Some(tx) = ready.take() {
            let info = Info { width: w, height: h, source_height: g.size.Height as u32, max_fps: target.refresh(), direct: true };
            let _ = tx.send(Ok((info, g.dev.clone())));
            start = (Instant::now(), now());
        }
        // Rythme constant. En cas de retard, des images manquent au lieu d'arriver en rafale : leur
        // date reste juste. La petite marge absorbe un réveil légèrement en avance.
        let due = (start.0.elapsed().as_secs_f64() * fps as f64 + 0.1) as u64;
        if due >= tick {
            let pts = start.1 + (due as i128 * 1_000_000_000 / fps as i128) as i64;
            for l in lanes.hold().iter().filter(|l| !l.dead.load(SeqCst)) {
                if let Err(e) = l.send(&conv.outs[cur].0, cur, pts, due * l.fps as u64 / fps as u64) {
                    l.fail(e);
                }
            }
            tick = due + 1;
            let views = outputs.views.hold().clone();
            previews.retain(|p| views.iter().any(|v| Arc::ptr_eq(v, &p.view)));
            for v in views {
                if !previews.iter().any(|p| Arc::ptr_eq(&v, &p.view)) {
                    match Small::new(&g, w, h, v.clone()) {
                        Ok(p) => previews.push(p),
                        Err(e) => {
                            log!("pas d'aperçu : {e}");
                            outputs.views.hold().retain(|x| !Arc::ptr_eq(x, &v));
                        }
                    }
                }
            }
            // Un aperçu en panne ne doit pas arrêter l'enregistrement.
            for p in previews.iter_mut().filter(|p| !p.broken) {
                if let Err(e) = p.step(&g, &conv.outs[cur].0) {
                    log!("aperçu arrêté : {e}");
                    p.broken = true;
                }
            }
        }
        timer.until(start.0 + Duration::from_secs_f64(tick as f64 / fps as f64));
    }
    drop(held);
    Ok(())
}

impl Lane {
    fn fail(&self, e: String) {
        if !self.dead.swap(true, SeqCst) {
            (self.failed)(e);
        }
    }

    /// `beat` : numéro de l'image à la cadence de cet encodeur. Une seule passe par numéro.
    unsafe fn send(&self, from: &ID3D11Texture2D, mut slot: usize, pts: i64, beat: u64) -> Res<()> {
        if self.beat.swap(beat, SeqCst) == beat {
            return Ok(());
        }
        let mut texture = from.clone();
        if let Some(c) = &self.small {
            let busy: Vec<usize> = self.waiting.hold().iter().map(|w| w.0).collect();
            let mut c = c.hold();
            let Some(free) = (0..c.outs.len()).find(|i| !busy.contains(i)) else { return Ok(()) };
            c.run(from, free)?;
            (texture, slot) = (c.outs[free].0.clone(), free);
        }
        {
            let mut w = self.waiting.hold();
            if w.len() >= MAX_IN_FLIGHT {
                return Ok(());
            }
            // Inscrite avant l'envoi : l'encodeur peut répondre tout de suite.
            w.push_back((slot, pts));
        }
        let key = self.key.swap(false, SeqCst);
        let sent = self.enc.submit(texture.as_raw(), pts / 100, key);
        if !matches!(sent, Ok(true)) {
            self.waiting.hold().pop_back();
            if key {
                self.key.store(true, SeqCst);
            }
        }
        sent.map(|_| ())
    }
}

/// Nom de la carte reliée à l'écran principal, et formats que son encodeur accepte.
pub fn card() -> Res<(String, Vec<Codec>)> {
    unsafe {
        let adapter = adapter_for(Target::primary().monitor())?;
        let d = adapter.GetDesc1().ctx("Carte graphique")?;
        let end = d.Description.iter().position(|c| *c == 0).unwrap_or(128);
        let name = String::from_utf16_lossy(&d.Description[..end]);
        let mut dev = None;
        D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None)
            .ctx("Direct3D 11")?;
        let dev: ID3D11Device = dev.ok_or("Direct3D")?;
        let spec = |codec| EncoderSpec { codec, rate: Rate::Quality(21), fps: 60, max_height: None, key_seconds: 2 };
        let good = |c: &Codec| Encoder::new(dev.as_raw(), &spec(*c), 1920, 1080).inspect_err(|e| log!("{} : {e}", c.name())).is_ok();
        Ok((name, Codec::ALL.into_iter().filter(good).collect()))
    }
}

/// Place d'une image dans la texture du décodeur, notée par AMF sur la texture.
const ARRAY_INDEX: GUID = GUID::from_u128(0x28115527_e7c3_4b66_99d3_4f2ae6b47faf);

/// À quelle place de sa texture se trouve une image décodée.
pub(super) unsafe fn slice_of(texture: &ID3D11Texture2D) -> u32 {
    let (mut slice, mut n) = (0u32, 4u32);
    let r = texture.GetPrivateData(&ARRAY_INDEX, &mut n, Some(&mut slice as *mut _ as *mut _));
    if r.is_ok() { slice } else { 0 }
}

/// Décode une vidéo et la réencode, sans que les images quittent la carte. `next` donne les images encodées et leur
/// date, `out` reçoit le résultat, à cadence constante. Tout se passe sur le fil appelant.
pub fn transcode(job: &Job, mut next: impl FnMut() -> Option<(i64, Vec<u8>)>, mut out: impl FnMut(Sample)) -> Res<()> {
    unsafe {
        let (dev, ctx) = device()?;
        let size = output_size(job.size.0, job.size.1, job.spec.max_height);
        let decoder = Decoder::new(dev.as_raw(), job.codec, job.size.0, job.size.1)?;
        let encoder = Encoder::new(dev.as_raw(), &job.spec, size.0, size.1)?;
        let source = SizeInt32 { Width: job.size.0 as i32, Height: job.size.1 as i32 };
        let mut conv = Converter::new(&dev, &ctx, source, size, job.spec.fps, RING, Turn::Shrink)?;

        let step = 1_000_000_000 / job.spec.fps as i64;
        let (mut sent, mut got) = (0i64, 0i64);
        // Une image que l'encodeur n'a pas rendue peut encore être lue par lui : elle n'est jamais réécrite.
        let room = RING as i64 - 2;
        let mut waiting = next();
        let mut draining = false;
        let mut quiet = Instant::now();
        let mut collect = |got: &mut i64| -> Res<bool> {
            match encoder.output()? {
                Some(d) if d.is_empty() => Ok(false),
                Some(d) => {
                    *got += 1;
                    out(to_sample(Codec::H264, &d));
                    Ok(true)
                }
                None => Ok(false),
            }
        };
        loop {
            let mut moved = false;
            if let Some((at, d)) = &waiting {
                if decoder.submit(d, at / 100)? {
                    waiting = next();
                    moved = true;
                }
            } else if !draining {
                draining = decoder.drain();
            }
            match decoder.output()? {
                Decoded::End => break,
                Decoded::Nothing => {}
                Decoded::Image(image) => {
                    moved = true;
                    let at = image.pts() * 100;
                    let raw = image.texture();
                    let texture = ID3D11Texture2D::from_raw_borrowed(&raw).ok_or("image décodée vide")?;
                    let slice = slice_of(texture);
                    // Cadence constante : une image de trop est sautée, une image qui manque est répétée.
                    while at + 1_000_000 >= job.from && job.from + sent * step <= at + 1_000_000 {
                        while sent - got >= room {
                            if !collect(&mut got)? && quiet.elapsed() > Duration::from_secs(5) {
                                return Err("l'encodeur ne répond plus".into());
                            }
                        }
                        let slot = sent as usize % RING;
                        conv.run_slice(texture, slice, slot)?;
                        while !encoder.submit(conv.outs[slot].0.as_raw(), sent * step / 100, sent == 0)? {
                            if !collect(&mut got)? && quiet.elapsed() > Duration::from_secs(5) {
                                return Err("l'encodeur ne répond plus".into());
                            }
                        }
                        sent += 1;
                        quiet = Instant::now();
                    }
                }
            }
            if moved {
                quiet = Instant::now();
            } else if quiet.elapsed() > Duration::from_secs(5) {
                return Err("le décodeur ne répond plus".into());
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        encoder.drain();
        while got < sent && quiet.elapsed() < Duration::from_secs(5) {
            if collect(&mut got)? {
                quiet = Instant::now();
            }
        }
        if got < sent {
            return Err("l'encodeur n'a pas rendu toutes les images".into());
        }
        Ok(())
    }
}

/// Images par seconde que la carte convertit et encode au plus, dans la taille donnée.
pub fn bench(codec: Codec, (w, h): (u32, u32)) -> Res<f32> {
    unsafe {
        let (dev, ctx) = device()?;
        let pictures = (0..4).map(|n| {
            let pixels = bench_picture(n, w, h);
            let d = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            let from = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr() as *const _, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
            let mut t = None;
            dev.CreateTexture2D(&d, Some(&from), Some(&mut t)).ctx("Essai de vitesse")?;
            t.ok_or_else(|| "texture vide".to_string())
        });
        let pictures = pictures.collect::<Res<Vec<ID3D11Texture2D>>>()?;
        let spec = EncoderSpec { codec, rate: Rate::Quality(21), fps: 60, max_height: None, key_seconds: 2 };
        let encoder = Encoder::new(dev.as_raw(), &spec, w, h)?;
        let mut conv = Converter::new(&dev, &ctx, SizeInt32 { Width: w as i32, Height: h as i32 }, (w, h), 60, RING, Turn::ToVideo)?;
        let (mut sent, mut got) = (0usize, 0usize);
        let mut start = None;
        let opened = Instant::now();
        loop {
            if opened.elapsed() > BENCH * 4 {
                return Err("la carte n'a pas suivi l'essai de vitesse".into());
            }
            if sent - got < RING - 2 {
                let slot = sent % RING;
                conv.run(&pictures[sent % 4], slot)?;
                while !encoder.submit(conv.outs[slot].0.as_raw(), sent as i64 * 10_000_000 / 60, sent == 0)? {
                    got += encoder.output()?.is_some_and(|d| !d.is_empty()) as usize;
                    if opened.elapsed() > BENCH * 4 {
                        return Err("la carte n'a pas suivi l'essai de vitesse".into());
                    }
                }
                sent += 1;
                // L'encodeur garde quelques images avant d'en rendre une : on lui en donne assez.
                if sent - got < 4 {
                    continue;
                }
            }
            got += encoder.output()?.is_some_and(|d| !d.is_empty()) as usize;
            match start {
                None if got >= 5 => start = Some((Instant::now(), got)),
                Some((t, before)) if t.elapsed() >= BENCH => return Ok((got - before) as f32 / t.elapsed().as_secs_f32()),
                _ => {}
            }
        }
    }
}

/// Carte de l'écran principal, pour les travaux hors capture.
pub(super) unsafe fn device() -> Res<(ID3D11Device, ID3D11DeviceContext)> {
    super::com();
    let adapter = adapter_for(Target::primary().monitor())?;
    let (mut dev, mut ctx) = (None, None);
    D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))
        .ctx("Direct3D 11")?;
    let (dev, ctx): (ID3D11Device, ID3D11DeviceContext) = (dev.ok_or("Direct3D")?, ctx.ok_or("Direct3D")?);
    // AMF travaille aussi depuis ses propres fils.
    let _ = ctx.cast::<ID3D11Multithread>().ctx("Direct3D multifil")?.SetMultithreadProtected(true);
    Ok((dev, ctx))
}

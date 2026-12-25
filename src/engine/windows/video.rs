//! Image sous Windows : Windows Graphics Capture -> conversion NV12 -> encodeurs AMF.
//! L'image ne passe jamais par le processeur, et rien n'est injecté dans le jeu.
//!
//! Une seule capture sert à tout. Chaque sortie ajoute ou retire son encodeur sans toucher aux autres.

use super::amf::Encoder;
use super::sound::now;
use super::target::Target;
use super::{Ctx, Res};
use crate::bits::to_sample;
use crate::engine::api::Thumbnail;
use crate::engine::output::Picture;
use crate::engine::video::{shrink, EncoderSpec, Info};
use crate::log;
use std::collections::{HashMap, VecDeque};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{factory, Interface, PCWSTR};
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

struct Converter {
    ctx: ID3D11VideoContext,
    dev: ID3D11VideoDevice,
    proc_: ID3D11VideoProcessor,
    list: ID3D11VideoProcessorEnumerator,
    outs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    ins: HashMap<usize, ID3D11VideoProcessorInputView>,
    size: (u32, u32),
}

impl Converter {
    unsafe fn new(d3d: &ID3D11Device, ctx: &ID3D11DeviceContext, src: SizeInt32, w: u32, h: u32, fps: u32) -> Res<Self> {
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
        for _ in 0..RING {
            let td = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            let mut tex = None;
            d3d.CreateTexture2D(&td, None, Some(&mut tex)).ctx("Texture NV12")?;
            let tex = tex.ok_or("texture NV12 vide")?;
            let vd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            dev.CreateVideoProcessorOutputView(&tex, &list, &vd, Some(&mut view)).ctx("Vue NV12")?;
            outs.push((tex, view.ok_or("vue NV12 vide")?));
        }
        // Écran RVB complet -> vidéo BT.709, plage limitée. Aucune « amélioration » du pilote.
        if let Ok(c1) = ctx.cast::<ID3D11VideoContext1>() {
            c1.VideoProcessorSetStreamColorSpace1(&proc_, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            c1.VideoProcessorSetOutputColorSpace1(&proc_, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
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
        let key = src.as_raw() as usize;
        if !self.ins.contains_key(&key) {
            if self.ins.len() >= 8 {
                self.ins.clear();
            }
            let vd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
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
        let mut d = D3D11_TEXTURE2D_DESC::default();
        from.GetDesc(&mut d);
        (d.Usage, d.BindFlags, d.MiscFlags) = (D3D11_USAGE_STAGING, 0, 0);
        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut copy = None;
        g.dev.CreateTexture2D(&d, None, Some(&mut copy)).ctx("Copie de l'image")?;
        let copy = copy.ok_or("copie vide")?;
        g.ctx.CopyResource(&copy, &from);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        g.ctx.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut m)).ctx("Lecture de l'image")?;
        let (w, h, stride) = (d.Width as usize, d.Height as usize, m.RowPitch as usize);
        let mut t = shrink(std::slice::from_raw_parts(m.pData as *const u8, stride * (h - 1) + w * 4), w, h, stride);
        g.ctx.Unmap(&copy, 0);
        for p in t.rgba.chunks_exact_mut(4) {
            p.swap(0, 2);
            p[3] = 255;
        }
        Ok(t)
    })
    .join()
    .map_err(|_| "image indisponible")?
}

/// Un encodeur branché sur la capture.
struct Lane {
    enc: Encoder,
    /// (emplacement, date) des images envoyées et pas encore rendues, dans l'ordre.
    waiting: Mutex<VecDeque<(usize, i64)>>,
    key: AtomicBool,
    stop: AtomicBool,
}

pub struct Branch {
    lane: Arc<Lane>,
    reader: Option<JoinHandle<()>>,
}

type Failed = Arc<dyn Fn(String) + Send + Sync>;

pub struct Capture {
    pub info: Info,
    dev: ID3D11Device,
    lanes: Arc<Mutex<Vec<Arc<Lane>>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    failed: Failed,
}

impl Capture {
    /// Lance la capture. `failed` est appelé une seule fois si elle s'arrête sans qu'on l'ait demandé.
    pub fn start(target: Target, fps: u32, failed: impl Fn(String) + Send + 'static) -> Res<Capture> {
        let once = Mutex::new(Some(failed));
        let failed: Failed = Arc::new(move |e| {
            let f = once.lock().unwrap().take();
            if let Some(f) = f {
                f(e)
            }
        });
        let (lanes, stop): (Arc<Mutex<Vec<Arc<Lane>>>>, Arc<AtomicBool>) = Default::default();
        let (tx, rx) = mpsc::channel();
        let (l, s, f) = (lanes.clone(), stop.clone(), failed.clone());
        let thread = std::thread::Builder::new().name("capture".into()).spawn(move || {
            let mut ready = Some(tx);
            if let Err(e) = unsafe { run(target, fps, &l, &s, &mut ready) } {
                match ready {
                    Some(tx) => drop(tx.send(Err(e))),
                    None => f(e),
                }
            }
        });
        let thread = thread.map_err(|e| e.to_string())?;
        let (info, dev) = rx.recv().map_err(|_| "la capture ne démarre pas")??;
        Ok(Capture { info, dev, lanes, stop, thread: Some(thread), failed })
    }

    /// Ajoute un encodeur pendant que la capture tourne.
    pub fn add(&self, spec: EncoderSpec, packet: impl Fn(Picture) + Send + Sync + 'static) -> Res<Branch> {
        let enc = unsafe { Encoder::new(self.dev.as_raw(), &spec, self.info.width, self.info.height) }
            .map_err(|e| format!("votre carte n'encode pas en {} : {e}", spec.codec.name()))?;
        let lane = Arc::new(Lane { enc, waiting: Default::default(), key: AtomicBool::new(true), stop: AtomicBool::new(false) });
        let (l, failed) = (lane.clone(), self.failed.clone());
        let reader = std::thread::Builder::new().name("encodeur".into()).spawn(move || loop {
            match l.enc.output() {
                Ok(Some(d)) if d.is_empty() => {
                    if l.stop.load(SeqCst) {
                        return;
                    }
                }
                Ok(Some(d)) => {
                    // Sans images B, elles sortent dans l'ordre où elles sont entrées.
                    let Some((_, pts)) = l.waiting.lock().unwrap().pop_front() else { continue };
                    let mut s = to_sample(spec.codec, &d);
                    if s.key && s.headers.is_empty() {
                        s.headers = l.enc.headers.clone();
                    }
                    packet(Picture { pts, sample: Arc::new(s) });
                }
                Ok(None) => return,
                Err(e) => return failed(e),
            }
        });
        let reader = reader.map_err(|e| e.to_string())?;
        self.lanes.lock().unwrap().push(lane.clone());
        Ok(Branch { lane, reader: Some(reader) })
    }

    /// Demande une image clé tout de suite, pour qu'un enregistrement démarre sans attendre.
    pub fn force_key(&self, b: &Branch) {
        b.lane.key.store(true, SeqCst);
    }

    pub fn remove(&self, mut b: Branch) {
        self.lanes.lock().unwrap().retain(|l| !Arc::ptr_eq(l, &b.lane));
        b.lane.enc.drain();
        // Si le pilote n'annonce jamais la fin du flux, on ne l'attend pas éternellement.
        let limit = Instant::now() + Duration::from_secs(2);
        while b.reader.as_ref().is_some_and(|r| !r.is_finished()) && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(5));
        }
        b.lane.stop.store(true, SeqCst);
        if let Some(r) = b.reader.take() {
            let _ = r.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Les encodeurs lisent des images de la capture : ils s'arrêtent d'abord.
        for l in self.lanes.lock().unwrap().drain(..) {
            l.stop.store(true, SeqCst);
        }
        self.stop.store(true, SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

type Ready = Option<mpsc::Sender<Res<(Info, ID3D11Device)>>>;

unsafe fn run(target: Target, fps: u32, lanes: &Mutex<Vec<Arc<Lane>>>, stop: &AtomicBool, ready: &mut Ready) -> Res<()> {
    let mut g = Grab::open(target, true)?;
    // La taille est fixée ici. Si la fenêtre change ensuite, l'image est mise à l'échelle : un
    // fichier vidéo ne peut pas changer de taille en route.
    let (w, h) = (g.size.Width as u32 & !1, g.size.Height as u32 & !1);
    let mut conv = Converter::new(&g.dev, &g.ctx, g.size, w, h, fps)?;
    let _ = g.session.SetIsCursorCaptureEnabled(true);
    let half = Duration::from_nanos(500_000_000 / fps as u64);
    let _ = g.session.SetMinUpdateInterval(windows_time::TimeSpan::try_from(half).unwrap_or_default());
    let timer = Timer::new()?;
    g.session.StartCapture().ctx("Démarrage de la capture")?;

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
                conv.fit(size);
            } else {
                let busy: Vec<usize> = lanes.lock().unwrap().iter().flat_map(|l| l.waiting.lock().unwrap().iter().map(|w| w.0).collect::<Vec<_>>()).collect();
                if let Some(i) = (0..RING).find(|i| Some(*i) != slot && !busy.contains(i)) {
                    conv.run(&texture(&f)?, i)?;
                    slot = Some(i);
                    // Gardée jusqu'à la prochaine : la carte peut encore être en train de la lire.
                    held = Some(f);
                }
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
            let info = Info { width: w, height: h, max_fps: target.refresh(), direct: true };
            let _ = tx.send(Ok((info, g.dev.clone())));
            start = (Instant::now(), now());
        }
        // Rythme constant. En cas de retard, des images manquent au lieu d'arriver en rafale : leur
        // date reste juste. La petite marge absorbe un réveil légèrement en avance.
        let due = (start.0.elapsed().as_secs_f64() * fps as f64 + 0.1) as u64;
        if due >= tick {
            let pts = start.1 + (due as i128 * 1_000_000_000 / fps as i128) as i64;
            for l in lanes.lock().unwrap().iter() {
                l.send(conv.outs[cur].0.as_raw(), cur, pts)?;
            }
            tick = due + 1;
        }
        timer.until(start.0 + Duration::from_secs_f64(tick as f64 / fps as f64));
    }
    drop(held);
    Ok(())
}

impl Lane {
    unsafe fn send(&self, texture: *mut std::ffi::c_void, slot: usize, pts: i64) -> Res<()> {
        {
            let mut w = self.waiting.lock().unwrap();
            if w.len() >= MAX_IN_FLIGHT {
                return Ok(());
            }
            // Inscrite avant l'envoi : l'encodeur peut répondre tout de suite.
            w.push_back((slot, pts));
        }
        let key = self.key.swap(false, SeqCst);
        let sent = self.enc.submit(texture, pts / 100, key);
        if !matches!(sent, Ok(true)) {
            self.waiting.lock().unwrap().pop_back();
            if key {
                self.key.store(true, SeqCst);
            }
        }
        sent.map(|_| ())
    }
}

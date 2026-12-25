//! Capture d'écran Windows -> conversion NV12 -> encodeur, sans jamais ramener l'image côté processeur.

use crate::amf::{Encoder, Settings};
use crate::bits::{to_sample, Codec};
use crate::common::{Quality, Source};
use crate::log;
use crate::mp4::Mp4Writer;
use std::collections::HashMap;
use std::fs::File;
use std::io::BufWriter;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{factory, Interface, PCWSTR};
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, HMONITOR, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

/// Images NV12 en rotation. L'encodeur peut en garder plusieurs en attente.
const RING: usize = 12;
const MAX_IN_FLIGHT: u64 = RING as u64 - 3;

pub struct Job {
    pub source: Source,
    /// Fenêtre du jeu ; sert aussi à trouver son écran.
    pub hwnd: isize,
    pub codec: Codec,
    pub quality: Quality,
    pub fps: u32,
    pub max: Option<Duration>,
    pub path: PathBuf,
}

#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub width: u32,
    pub height: u32,
    pub coded_height: u32,
    pub frames: u64,
    pub fresh: u64,
    pub late: u64,
    pub seconds: f64,
    pub megabits: f64,
    /// Part d'un cœur de processeur utilisée par le programme.
    pub cpu_percent: f64,
}

type Res<T> = Result<T, String>;

pub trait Ctx<T> {
    fn ctx(self, what: &str) -> Res<T>;
}
impl<T> Ctx<T> for windows::core::Result<T> {
    fn ctx(self, what: &str) -> Res<T> {
        self.map_err(|e| format!("{what} : {} (0x{:08X})", e.message(), e.code().0))
    }
}

fn cpu_time() -> f64 {
    let mut t = [FILETIME::default(); 4];
    let [a, b, k, u] = &mut t;
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), a, b, k, u);
    }
    let f = |x: &FILETIME| ((x.dwHighDateTime as u64) << 32 | x.dwLowDateTime as u64) as f64 / 1e7;
    f(&t[2]) + f(&t[3])
}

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

/// Arrête proprement la capture, même en cas d'erreur.
struct Session(GraphicsCaptureSession, Direct3D11CaptureFramePool);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.Close();
        let _ = self.1.Close();
    }
}

pub fn record(job: &Job, stop: &AtomicBool) -> Res<Stats> {
    unsafe { record_inner(job, stop) }
}

unsafe fn record_inner(job: &Job, stop: &AtomicBool) -> Res<Stats> {
    if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
        return Err("la capture Windows (Graphics Capture) n'est pas disponible sur ce PC".into());
    }
    let hwnd = HWND(job.hwnd as *mut _);
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
    let adapter = adapter_for(monitor)?;

    let (mut dev, mut ctx) = (None, None);
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    D3D11CreateDevice(
        &adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), flags, None,
        D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx),
    )
    .ctx("Direct3D 11")?;
    let (dev, ctx): (ID3D11Device, ID3D11DeviceContext) = (dev.ok_or("Direct3D")?, ctx.ok_or("Direct3D")?);
    // L'encodeur utilise la même carte depuis un autre fil.
    let _ = ctx.cast::<ID3D11Multithread>().ctx("Direct3D multifil")?.SetMultithreadProtected(true);
    let dxgi: IDXGIDevice = dev.cast().ctx("IDXGIDevice")?;
    // Notre travail est minuscule : il doit passer même quand le jeu occupe la carte à 100 %.
    if let Err(e) = dxgi.SetGPUThreadPriority(7) {
        log!("  priorité GPU normale ({})", e.message());
    }
    let rt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).and_then(|i| i.cast()).ctx("Direct3D WinRT")?;

    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ctx("Capture")?;
    let item: GraphicsCaptureItem = match job.source {
        Source::Screen => interop.CreateForMonitor(monitor),
        Source::Window => interop.CreateForWindow(hwnd),
    }
    .ctx("Capture de la source")?;
    let mut size = item.Size().ctx("Taille de la source")?;
    if size.Width < 64 || size.Height < 64 {
        return Err("la fenêtre est réduite ou trop petite".into());
    }
    let (w, h) = (size.Width as u32 & !1, size.Height as u32 & !1);

    let mut conv = Converter::new(&dev, &ctx, size, w, h, job.fps)?;
    let settings = Settings { codec: job.codec, width: w, height: h, fps: job.fps, quality: job.quality };
    let enc = Arc::new(Encoder::new(dev.as_raw(), &settings)?);

    // Deux tampons, dont un que nous gardons : Windows ne copie qu'une image par image de vidéo,
    // même si le jeu tourne à 500 FPS.
    let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&rt, format, 2, size).ctx("Capture")?;
    let session = Session(pool.CreateCaptureSession(&item).ctx("Capture")?, pool);
    let (session, pool) = (&session.0, &session.1);
    // Options absentes des anciens Windows : sans gravité.
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(true);
    let half_tick = 10_000_000 / job.fps as i64 / 2;
    let _ = session.SetMinUpdateInterval(windows_time::TimeSpan::try_from(Duration::from_nanos(half_tick as u64 * 100)).unwrap_or_default());

    let file = File::create(&job.path).map_err(|e| format!("{} : {e}", job.path.display()))?;
    let mut mp4 = Mp4Writer::new(BufWriter::with_capacity(1 << 20, file), job.codec, w, h, job.fps);
    mp4.set_headers(enc.headers.clone());

    let done = Arc::new(AtomicU64::new(0));
    let error: Arc<Mutex<Option<String>>> = Arc::default();
    let failed = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(job.fps as usize * 5);

    // Fil 1 : récupère les images encodées.
    let reader = {
        let (enc, done, error, failed) = (enc.clone(), done.clone(), error.clone(), failed.clone());
        std::thread::spawn(move || loop {
            match enc.output() {
                Ok(Some(d)) if d.is_empty() => {
                    if failed.load(SeqCst) {
                        break;
                    }
                }
                Ok(Some(d)) => {
                    done.fetch_add(1, SeqCst);
                    if tx.send(d).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    *error.lock().unwrap() = Some(e);
                    failed.store(true, SeqCst);
                    break;
                }
            }
        })
    };
    // Fil 2 : écrit sur le disque, pour qu'un disque lent ne bloque pas l'encodeur.
    let codec = job.codec;
    let writer = {
        let (error, failed) = (error.clone(), failed.clone());
        std::thread::spawn(move || {
            for d in rx {
                if let Err(e) = mp4.push(to_sample(codec, &d)) {
                    *error.lock().unwrap() = Some(format!("écriture du fichier : {e}"));
                    failed.store(true, SeqCst);
                    break;
                }
            }
            let coded = mp4.coded_size().1;
            let bytes = mp4.bytes();
            mp4.finish().map(|(n, _)| (n, bytes, coded)).map_err(|e| format!("fin du fichier : {e}"))
        })
    };

    let result = (|| -> Res<(u64, u64, u64, f64, f64)> {
        let timer = Timer::new()?;
        session.StartCapture().ctx("Démarrage de la capture")?;
        let mut held = None;
        let mut slot_used = [0u64; RING]; // dernier envoi qui utilise cet emplacement
        let mut slot: Option<usize> = None;
        let (mut sent, mut fresh, mut late) = (0u64, 0u64, 0u64);
        // Première image : elle peut tarder si l'écran est figé.
        let wait = Instant::now();
        let mut start = Instant::now();
        let mut cpu = cpu_time();
        let mut tick = 0u64;
        while !stop.load(SeqCst) && !failed.load(SeqCst) {
            if job.max.is_some_and(|m| sent > 0 && start.elapsed() >= m) {
                break;
            }
            let mut newest = None;
            while let Ok(f) = pool.TryGetNextFrame() {
                newest = Some(f);
            }
            if let Some(f) = newest {
                let now = f.ContentSize().ctx("Taille de l'image")?;
                let finished = done.load(SeqCst);
                let free = (0..RING).find(|&i| Some(i) != slot && slot_used[i] <= finished);
                if now != size && now.Width > 0 && now.Height > 0 {
                    // Changement de résolution en cours de partie.
                    size = now;
                    held = None;
                    drop(f);
                    conv.ins.clear();
                    let texture_size = SizeInt32 { Width: size.Width, Height: size.Height };
                    pool.Recreate(&rt, format, 2, texture_size).ctx("Changement de résolution")?;
                    conv.fit(size);
                    log!("Nouvelle taille de la source : {}x{}", size.Width, size.Height);
                } else if let Some(i) = free {
                    let access: IDirect3DDxgiInterfaceAccess = f.Surface().and_then(|s| s.cast()).ctx("Image")?;
                    let tex: ID3D11Texture2D = access.GetInterface().ctx("Image")?;
                    conv.run(&tex, i)?;
                    slot = Some(i);
                    fresh += 1;
                    // Gardée jusqu'à la prochaine : la carte peut encore être en train de la lire.
                    held = Some(f);
                }
            }
            let Some(cur) = slot else {
                if wait.elapsed() > Duration::from_secs(5) {
                    return Err("aucune image reçue de Windows en 5 secondes".into());
                }
                timer.until(Instant::now() + Duration::from_millis(5));
                continue;
            };
            if sent == 0 {
                start = Instant::now();
                cpu = cpu_time();
                tick = 0;
            }
            // Rythme constant : si on a pris du retard, l'image est répétée pour rester à l'heure.
            // La petite marge absorbe un réveil légèrement en avance.
            let target = (start.elapsed().as_secs_f64() * job.fps as f64 + 0.1) as u64 + 1;
            late += target.saturating_sub(tick + 1);
            while sent < target && sent - done.load(SeqCst).min(sent) < MAX_IN_FLIGHT {
                if !enc.submit(conv.outs[cur].0.as_raw(), (sent * 10_000_000 / job.fps as u64) as i64)? {
                    break;
                }
                sent += 1;
                slot_used[cur] = sent;
            }
            tick = target;
            timer.until(start + Duration::from_secs_f64(tick as f64 / job.fps as f64));
        }
        drop(held);
        Ok((sent, fresh, late, start.elapsed().as_secs_f64(), cpu_time() - cpu))
    })();

    enc.drain();
    if result.is_err() {
        failed.store(true, SeqCst);
    }
    // Si le pilote n'annonce jamais la fin du flux, on ne l'attend pas éternellement.
    let limit = Instant::now() + Duration::from_secs(5);
    while !reader.is_finished() && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(5));
    }
    failed.store(true, SeqCst);
    let _ = reader.join();
    let written = writer.join().map_err(|_| "le fil d'écriture s'est arrêté")?;
    if let Some(e) = error.lock().unwrap().take() {
        return Err(e);
    }
    let (_, fresh, late, seconds, cpu) = result?;
    let (n, bytes, coded_height) = written?;
    if n == 0 {
        return Err("l'encodeur n'a produit aucune image".into());
    }
    Ok(Stats {
        width: w,
        height: h,
        coded_height,
        frames: n as u64,
        fresh,
        late,
        seconds,
        megabits: bytes as f64 * 8.0 / 1e6 / (n as f64 / job.fps as f64),
        cpu_percent: cpu / seconds * 100.0,
    })
}

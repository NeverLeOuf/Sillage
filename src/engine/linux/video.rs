//! Image sous Linux : bureau (PipeWire) -> carte graphique (VA-API) -> images encodées.
//!
//! Une seule capture sert à tout. La conversion est faite une fois, puis chaque sortie (fichier et
//! clips d'un côté, stream de l'autre) ajoute ou retire son encodeur sans toucher aux autres.

use crate::hold::Hold;
use super::portal::Portal;
use crate::bits::{to_sample, Codec, Sample};
use crate::engine::output::Picture;
use crate::engine::share_video::Job;
use super::share;
use crate::engine::api::{Preview, PreviewFrame, PreviewImage, Thumbnail};
use crate::engine::scene::{Content, Stage, MAX_LAYERS};
use crate::engine::video::{output_size, copy, shrink, EncoderSpec, Info, Rate, Shape};
use gst::prelude::*;
use gst_video::prelude::*;
use gst::glib;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

type Res<T> = Result<T, String>;

/// Prépare GStreamer. Dans l'AppImage, seuls les modules embarqués sont utilisés.
pub fn init() -> Res<()> {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir = std::env::var_os("APPDIR").map(|d| PathBuf::from(d).join("usr")).filter(|d| d.join("lib/gstreamer-1.0").is_dir());
        if let Some(d) = dir {
            std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", d.join("lib/gstreamer-1.0"));
            // Lecture des modules dans ce programme : un programme à part prendrait les bibliothèques du système.
            std::env::set_var("GST_REGISTRY_FORK", "no");
            std::env::set_var("GST_REGISTRY_1_0", crate::home().join("gstreamer-registre.bin"));
            std::env::remove_var("GST_PLUGIN_PATH");
            std::env::remove_var("GST_PLUGIN_PATH_1_0");
        }
    });
    gst::init().map_err(|e| format!("GStreamer ne démarre pas : {e}"))?;
    if gst::ElementFactory::find("pipewiresrc").is_none() {
        return Err("PipeWire manque ou est trop ancien : il faut la version 1.4 ou plus récente".into());
    }
    Ok(())
}

/// Essais sans carte AMD, absents de la version livrée.
pub(super) fn fake() -> bool {
    cfg!(debug_assertions) && std::env::var_os("FAUSSE_CARTE").is_some()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gpu {
    /// Exemple : renderD128
    pub node: String,
    /// Quick Sync passe par la même interface (VA-API). Jamais essayé sur une vraie puce Intel.
    intel: bool,
}

impl Gpu {
    /// Le 7800X3D contient aussi une petite carte AMD : on prend celle qui a le plus de mémoire.
    pub fn find() -> Res<Gpu> {
        if fake() {
            return Ok(Gpu { node: "faux".into(), intel: false });
        }
        let read = |p: String| std::fs::read_to_string(p).unwrap_or_default().trim().to_string();
        std::fs::read_dir("/sys/class/drm")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("renderD"))
            .filter_map(|node| match read(format!("/sys/class/drm/{node}/device/vendor")).as_str() {
                "0x1002" => Some(Gpu { node, intel: false }),
                "0x8086" => Some(Gpu { node, intel: true }),
                _ => None,
            })
            .max_by_key(|g| (!g.intel, read(format!("/sys/class/drm/{}/device/mem_info_vram_total", g.node)).parse::<u64>().unwrap_or(0)))
            .ok_or_else(|| "aucune carte AMD ou Intel trouvée".into())
    }

    /// Nom commercial, lu dans la liste fournie avec libdrm.
    pub fn name(&self) -> String {
        if self.intel {
            return "Carte Intel (Quick Sync, expérimental)".into();
        }
        let read = |f: &str| std::fs::read_to_string(format!("/sys/class/drm/{}/device/{f}", self.node)).unwrap_or_default();
        let hex = |f: &str| read(f).trim().trim_start_matches("0x").to_uppercase();
        let (id, rev) = (hex("device"), hex("revision"));
        let list = std::fs::read_to_string("/usr/share/libdrm/amdgpu.ids").unwrap_or_default();
        marketing_name(&list, &id, &rev).unwrap_or_else(|| "Carte AMD".into())
    }

    /// GStreamer nomme la première carte « vaXXX » et les suivantes « varenderD129XXX ».
    pub(super) fn factory(&self, kind: &str) -> Option<gst::ElementFactory> {
        if fake() {
            let e = match kind {
                "postproc" => "videoconvertscale",
                "compositor" => "compositor",
                "h264enc" => "x264enc",
                "av1enc" => "svtav1enc",
                "h264dec" => "avdec_h264",
                "av1dec" => "av1dec",
                _ => return None,
            };
            return gst::ElementFactory::find(e);
        }
        // Les puces Intel récentes n'ont plus que l'encodeur basse consommation, sous un autre nom.
        self.exact(kind).or_else(|| self.exact(&format!("{}lpenc", kind.strip_suffix("enc")?)))
    }

    fn exact(&self, kind: &str) -> Option<gst::ElementFactory> {
        if let Some(f) = gst::ElementFactory::find(&format!("va{}{kind}", self.node)) {
            return Some(f);
        }
        // Sans ce contrôle, on pourrait encoder sur la mauvaise carte.
        let f = gst::ElementFactory::find(&format!("va{kind}"))?;
        let path: Option<String> = f.create().build().ok()?.property("device-path");
        path.filter(|p| p.ends_with(&format!("/{}", self.node))).map(|_| f)
    }

    pub fn supports(&self, c: Codec) -> bool {
        self.factory(encoder_kind(c)).is_some()
    }
}

/// Assemble les calques sur la carte. À chaque image de la capture, chaque calque reçoit une image de même
/// date : l'assembleur n'attend jamais, même si une caméra se bloque.
struct Composer {
    size: Mutex<(u32, u32)>,
    /// Filtres dont la taille est fixée à la première image, avec leur format.
    outs: Vec<(gst::Element, String)>,
}

struct Slot {
    src: gst_app::AppSrc,
    pad: gst::Pad,
    /// Image déjà copiée, et ses dimensions.
    ready: Option<(Arc<Thumbnail>, gst::Buffer)>,
}

impl Slot {
    /// `None` : rien à montrer.
    fn show(&mut self, t: Option<Arc<Thumbnail>>, (x, y, w, h): (i32, i32, i32, i32), z: u32, pts: Option<gst::ClockTime>, dur: Option<gst::ClockTime>) {
        let t = t.unwrap_or_else(blank);
        if !self.ready.as_ref().is_some_and(|r| Arc::ptr_eq(&r.0, &t)) {
            if self.ready.as_ref().is_none_or(|r| (r.0.width, r.0.height) != (t.width, t.height)) {
                let c = gst::Caps::builder("video/x-raw").field("format", "RGBA").field("width", t.width as i32).field("height", t.height as i32);
                self.src.set_caps(Some(&c.field("framerate", gst::Fraction::new(0, 1)).build()));
            }
            self.ready = Some((t.clone(), gst::Buffer::from_slice(Pixels(t))));
        }
        for (k, v) in [("xpos", x), ("ypos", y), ("width", w), ("height", h)] {
            self.pad.set_property(k, v);
        }
        self.pad.set_property("zorder", z);
        if let Some((_, b)) = &self.ready {
            // Copie légère : les pixels sont partagés, seule la date change.
            let mut b = b.copy();
            if let Some(b) = b.get_mut() {
                b.set_pts(pts);
                b.set_duration(dur);
            }
            let _ = self.src.push_buffer(b);
        }
    }
}

struct Pixels(Arc<Thumbnail>);
impl AsRef<[u8]> for Pixels {
    fn as_ref(&self) -> &[u8] {
        &self.0.rgba
    }
}

fn blank() -> Arc<Thumbnail> {
    static B: std::sync::OnceLock<Arc<Thumbnail>> = std::sync::OnceLock::new();
    B.get_or_init(|| Arc::new(Thumbnail { width: 16, height: 16, rgba: vec![0; 16 * 16 * 4] })).clone()
}

impl Composer {
    fn insert(pipeline: &gst::Pipeline, gpu: &Gpu, from: &gst::Element, tee: &gst::Element, stage: Stage, surface: &str, fps: u32) -> Res<Arc<Composer>> {
        let comp = gpu.factory("compositor").and_then(|f| f.create().build().ok());
        let comp = comp.ok_or("votre carte ne sait pas assembler les calques d'une scène")?;
        if comp.has_property("start-time-selection") {
            comp.set_property_from_str("start-time-selection", "first");
        }
        // L'assembleur logiciel des essais perd la transparence s'il sort directement en I420.
        comp.set_property("latency", 40_000_000u64);
        let text = format!("{},framerate={fps}/1", if fake() { "video/x-raw,format=AYUV" } else { surface });
        let out = caps(&text)?;
        pipeline.add_many([&comp, &out]).map_err(|e| e.to_string())?;
        let mut chain = vec![comp.clone(), out.clone()];
        let mut outs = vec![(out, text)];
        if fake() {
            chain.extend([make("videoconvertscale")?, caps(surface)?]);
            outs.push((chain[3].clone(), surface.into()));
            pipeline.add_many(&chain[2..]).map_err(|e| e.to_string())?;
        }
        chain.push(tee.clone());
        gst::Element::link_many(&chain).map_err(|_| "assemblage des calques impossible")?;
        let pad = || comp.request_pad_simple("sink_%u").ok_or("assemblage des calques impossible");
        let slot = || -> Res<Slot> {
            let src = gst_app::AppSrc::builder().format(gst::Format::Time).build();
            pipeline.add(&src).map_err(|e| e.to_string())?;
            let pad = pad()?;
            src.static_pad("src").ok_or("calque")?.link(&pad).map_err(|e| e.to_string())?;
            Ok(Slot { src, pad, ready: None })
        };
        // Le fond noir, puis les calques.
        let slots = Mutex::new((0..=MAX_LAYERS).map(|_| slot()).collect::<Res<Vec<Slot>>>()?);
        let game = pad()?;
        let source = from.static_pad("src").ok_or("capture sans sortie")?;
        // Laisse aux calques le temps d'arriver sans perdre d'image du jeu.
        let queue = make("queue")?;
        pipeline.add(&queue).map_err(|e| e.to_string())?;
        from.link(&queue).map_err(|e| e.to_string())?;
        queue.static_pad("src").ok_or("calque")?.link(&game).map_err(|_| "assemblage des calques impossible")?;
        let me = Arc::new(Composer { size: Mutex::new((0, 0)), outs });
        let c = me.clone();
        let black = Arc::new(Thumbnail { width: 16, height: 16, rgba: [0, 0, 0, 255].repeat(256) });
        source.add_probe(gst::PadProbeType::BUFFER, move |_, i| {
            let Some(b) = i.buffer() else { return gst::PadProbeReturn::Ok };
            let (pts, dur) = (b.pts(), b.duration());
            let size = *c.size.hold();
            let mut slots = slots.hold();
            let mut slots = slots.iter_mut();
            if let Some(s) = slots.next() {
                s.show(Some(black.clone()), (0, 0, size.0 as i32, size.1 as i32), 0, pts, dur);
            }
            let mut shown = false;
            for (z, p) in stage.layers().iter().enumerate() {
                let z = z as u32 + 1;
                if let Content::Capture = p.content {
                    let (x, y, w, h) = p.fit(size, size);
                    [("xpos", x), ("ypos", y), ("width", w), ("height", h)].iter().for_each(|(k, v)| game.set_property(k, v));
                    game.set_property("zorder", z);
                    shown = true;
                } else if let Some(s) = slots.next() {
                    let t = p.picture();
                    let place = t.as_ref().map_or((0, 0, 16, 16), |t| p.fit((t.width, t.height), size));
                    s.show(t, place, z, pts, dur);
                }
            }
            game.set_property("alpha", if shown { 1.0 } else { 0.0 });
            slots.for_each(|s| s.show(None, (0, 0, 16, 16), 50, pts, dur));
            gst::PadProbeReturn::Ok
        });
        Ok(me)
    }

    fn resize(&self, w: u32, h: u32) {
        *self.size.hold() = (w, h);
        for (e, format) in &self.outs {
            if let Ok(c) = format!("{format},width={w},height={h}").parse::<gst::Caps>() {
                e.set_property("caps", c);
            }
        }
    }
}

fn encoder_kind(c: Codec) -> &'static str {
    match c {
        Codec::H264 => "h264enc",
        Codec::Hevc => "h265enc",
        Codec::Av1 => "av1enc",
    }
}

pub struct Capture {
    pipeline: gst::Pipeline,
    fps: u32,
    tee: gst::Element,
    gpu: Gpu,
    /// Format des images converties.
    surface: &'static str,
    guards: Arc<Mutex<Vec<Guard>>>,
    pub info: Info,
    base: i64,
    _portal: Portal,
}

/// Surveille une sortie : ses pannes ne concernent qu'elle.
struct Guard {
    names: Vec<glib::GString>,
    dead: Arc<AtomicBool>,
    failed: Box<dyn Fn(String) + Send + Sync>,
}

pub struct Branch {
    elements: Vec<gst::Element>,
    pad: gst::Pad,
    /// L'encodeur, ou ce qui règle la cadence de l'aperçu.
    main: gst::Element,
}

pub(super) fn make(name: &str) -> Res<gst::Element> {
    gst::ElementFactory::make(name).build().map_err(|_| format!("composant manquant : {name}"))
}

pub(super) fn caps(text: &str) -> Res<gst::Element> {
    let c: gst::Caps = text.parse().map_err(|_| format!("format invalide : {text}"))?;
    let e = make("capsfilter")?;
    e.set_property("caps", c);
    Ok(e)
}

impl Capture {
    /// Lance la capture. `failed` est appelé une seule fois si elle s'arrête sans qu'on l'ait demandé.
    pub fn start(portal: Portal, gpu: &Gpu, shape: Shape, direct: bool, failed: impl Fn(String) + Send + 'static) -> Res<Capture> {
        init()?;
        let fps = shape.fps;
        let post = gpu.factory("postproc").ok_or("le convertisseur vidéo ne répond pas : vérifiez que « mesa » et « libva » sont à jour")?;
        let post = post.create().build().map_err(|e| e.to_string())?;
        let src = make("pipewiresrc")?;
        // GStreamer garde ce descripteur et le ferme lui-même.
        src.set_property("fd", unsafe { libc::dup(portal.fd.as_raw_fd()) });
        src.set_property("path", portal.node.to_string());
        src.set_property("do-timestamp", true);
        // Image immobile (menu, chargement) : le bureau n'envoie plus rien. On répète la dernière
        // pour que la vidéo et le stream continuent.
        src.set_property("keepalive-time", 100i32);
        let input = if direct { "video/x-raw(memory:DMABuf)" } else { "video/x-raw" };
        // Le bureau est prié de ne pas envoyer 360 images/s. Il refuse une limite plus haute que la
        // fréquence de l'écran : dans ce cas, le deuxième choix prend tout ce que l'écran donne.
        let limit = caps(&format!("{input},max-framerate={fps}/1;{input}"))?;
        // Rythme constant AVANT la conversion : on ne convertit que les images gardées.
        let rate = make("videorate")?;
        rate.set_property("skip-to-first", true);
        let steady = caps(&format!("{input},framerate={fps}/1"))?;
        let surface = if fake() { "video/x-raw,format=I420" } else { "video/x-raw(memory:VAMemory),format=NV12,colorimetry=bt709" };
        let out = caps(surface)?;
        let tee = make("tee")?;
        tee.set_property("allow-not-linked", true);

        let pipeline = gst::Pipeline::new();
        let chain = [&src, &limit, &rate, &steady, &post, &out];
        pipeline.add_many(chain).map_err(|e| e.to_string())?;
        pipeline.add(&tee).map_err(|e| e.to_string())?;
        gst::Element::link_many(chain).map_err(|_| "la carte graphique refuse ce format d'image")?;
        let sizes = match &shape.stage {
            None => {
                out.link(&tee).map_err(|e| e.to_string())?;
                None
            }
            Some(stage) => Some(Composer::insert(&pipeline, gpu, &out, &tee, stage.clone(), surface, fps)?),
        };
        // Le son utilise la même horloge : les dates se comparent directement.
        pipeline.use_clock(Some(&gst::SystemClock::obtain()));

        // La taille est fixée à la première image. Si la fenêtre change ensuite, l'image est mise à
        // l'échelle : un fichier vidéo ne peut pas changer de taille en route.
        let found: Arc<Mutex<Option<Info>>> = Arc::default();
        let pad = post.static_pad("sink").ok_or("convertisseur sans entrée")?;
        let (f, o) = (found.clone(), out.clone());
        pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, i| {
            if let Some(gst::EventView::Caps(c)) = i.event().map(|e| e.view()) {
                let mut found = f.hold();
                if let (None, Some(s)) = (&*found, c.caps().structure(0)) {
                    let get = |k: &str| s.get::<i32>(k).unwrap_or(0) as u32;
                    let (width, height) = output_size(get("width"), get("height"), shape.max_height);
                    let max_fps = s.get::<gst::Fraction>("max-framerate").ok().map(|r| r.numer() as f64 / r.denom() as f64);
                    let size = format!("{},width={width},height={height}", o.property::<gst::Caps>("caps"));
                    if let Some(c) = &sizes {
                        c.resize(width, height);
                    }
                    if let Ok(c) = size.parse::<gst::Caps>() {
                        o.set_property("caps", c);
                    }
                    *found = Some(Info { width, height, source_height: get("height"), max_fps, direct });
                }
            }
            gst::PadProbeReturn::Ok
        });

        let guards: Arc<Mutex<Vec<Guard>>> = Arc::default();
        let g = guards.clone();
        // Appelé sur le fil en panne, avant que l'erreur ne remonte vers la capture.
        pipeline.bus().ok_or("pipeline sans bus")?.set_sync_handler(move |_, m| {
            if let (gst::MessageView::Error(_), Some(src)) = (m.view(), m.src()) {
                let name = src.name();
                if let Some(g) = g.hold().iter().find(|g| g.names.contains(&name)) {
                    if !g.dead.swap(true, Ordering::SeqCst) {
                        crate::log_line(&format!("sortie arrêtée : {}", describe(m)));
                        (g.failed)("l'encodeur vidéo a échoué".into());
                    }
                    return gst::BusSyncReply::Drop;
                }
            }
            gst::BusSyncReply::Pass
        });

        let stop = |e: String| {
            let _ = pipeline.set_state(gst::State::Null);
            Err(e)
        };
        if pipeline.set_state(gst::State::Playing).is_err() {
            let why = pipeline.bus().and_then(|b| b.pop_filtered(&[gst::MessageType::Error])).map(|m| describe(&m));
            return stop(why.unwrap_or_else(|| "la capture ne démarre pas".into()));
        }
        // Prêt quand la première image est passée par le convertisseur.
        let limit = Instant::now() + Duration::from_secs(6);
        let bus = pipeline.bus().ok_or("pipeline sans bus")?;
        let ready = post.static_pad("src").ok_or("convertisseur sans sortie")?;
        while found.hold().is_none() || ready.current_caps().is_none() {
            if let Some(m) = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(20), &[gst::MessageType::Error, gst::MessageType::Eos]) {
                return stop(describe(&m));
            }
            if Instant::now() > limit {
                return stop("le bureau n'envoie aucune image".into());
            }
        }
        let info = found.hold().clone().ok_or("taille inconnue")?;
        let base = pipeline.base_time().map_or(0, |t| t.nseconds() as i64);
        let weak = pipeline.downgrade();
        std::thread::spawn(move || loop {
            let m = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(500), &[gst::MessageType::Error, gst::MessageType::Eos]);
            // Arrêt demandé : la pipeline n'existe plus.
            if weak.upgrade().is_none_or(|p| p.current_state() == gst::State::Null) {
                return;
            }
            if let Some(m) = m {
                return failed(describe(&m));
            }
        });
        Ok(Capture { pipeline, fps, tee, gpu: gpu.clone(), surface, guards, info, base, _portal: portal })
    }

    /// Ajoute un encodeur pendant que la capture tourne.
    pub fn add(&self, spec: EncoderSpec, packet: impl Fn(Picture) + Send + Sync + 'static, failed: impl Fn(String) + Send + Sync + 'static) -> Res<Branch> {
        let missing = || format!("votre carte n'encode pas en {}", spec.codec.name());
        let enc = self.gpu.factory(encoder_kind(spec.codec)).ok_or_else(missing)?.create().build().map_err(|_| missing())?;
        configure(&enc, &spec);
        let queue = make("queue")?;
        queue.set_property("max-size-buffers", 4u32);
        queue.set_property("max-size-bytes", 0u32);
        queue.set_property("max-size-time", 0u64);
        // Encodeur débordé : on perd une image au lieu de freiner la capture et le jeu.
        queue.set_property_from_str("leaky", "downstream");
        let (parse, format) = match spec.codec {
            Codec::H264 => ("h264parse", "video/x-h264,stream-format=byte-stream,alignment=au"),
            Codec::Hevc => ("h265parse", "video/x-h265,stream-format=byte-stream,alignment=au"),
            Codec::Av1 => ("av1parse", "video/x-av1,stream-format=obu-stream,alignment=tu"),
        };
        let parse = make(parse)?;
        if parse.has_property("config-interval") {
            parse.set_property("config-interval", -1i32);
        }
        let base = self.base;
        let sink = gst_app::AppSink::builder()
            .caps(&format.parse::<gst::Caps>().map_err(|e| e.to_string())?)
            .sync(false)
            .callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |s| {
                        let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let time = sample.segment().and_then(|s| s.downcast_ref::<gst::ClockTime>()).and_then(|s| s.to_running_time(buffer.pts()));
                        let data = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                        if let Some(t) = time {
                            packet(Picture { pts: base + t.nseconds() as i64, sample: Arc::new(to_sample(spec.codec, &data)) });
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            )
            .build();
        let mut chain = vec![queue];
        if spec.fps < self.fps {
            // Avant la réduction : elle ne traite que les images gardées.
            let rate = make("videorate")?;
            rate.set_property("drop-only", true);
            chain.extend([rate, caps(&format!("{},framerate={}/1", self.surface, spec.fps))?]);
        }
        let (w, h) = output_size(self.info.width, self.info.height, spec.max_height);
        if (w, h) != (self.info.width, self.info.height) {
            let post = self.gpu.factory("postproc").and_then(|f| f.create().build().ok()).ok_or_else(missing)?;
            chain.extend([post, caps(&format!("{},width={w},height={h}", self.surface))?]);
        }
        chain.extend([enc.clone(), parse, sink.upcast()]);
        // Essai d'une panne du stream seul.
        if fake() && matches!(spec.rate, Rate::Constant(_)) {
            if let Some(n) = std::env::var("PANNE").ok().and_then(|n| n.parse::<i32>().ok()) {
                let e = make("identity")?;
                e.set_property("error-after", n);
                chain.insert(1, e);
            }
        }
        self.attach(chain, enc, failed).ok_or_else(missing)
    }

    /// Petites images pour la fenêtre, réduites par la carte. Avec `want.gpu`, elles y restent ; sinon le processeur les lit.
    /// `failed` n'est appelée que si l'aperçu tombe en marche.
    pub fn add_preview(
        &self, (w, h): (u32, u32), want: Preview, frame: impl Fn(PreviewFrame) + Send + Sync + 'static, failed: impl Fn(String) + Send + Sync + 'static,
    ) -> Res<Branch> {
        let queue = make("queue")?;
        queue.set_property("max-size-buffers", 1u32);
        queue.set_property_from_str("leaky", "downstream");
        let rate = make("videorate")?;
        rate.set_property("drop-only", true);
        rate.set_property("max-rate", want.fps as i32);
        let post = self.gpu.factory("postproc").and_then(|f| f.create().build().ok()).ok_or("aperçu indisponible")?;
        let main = rate.clone();
        let mut chain = vec![queue, rate, post.clone()];
        let kept: gst::Caps = if want.gpu {
            let formats = share::readable(drm_formats(&post).into_iter());
            if formats.is_empty() {
                return Err("la carte ne partage pas ses images avec la fenêtre".into());
            }
            let mut c = gst::Caps::builder("video/x-raw").features(["memory:DMABuf"]).field("format", "DMA_DRM");
            c = c.field("drm-format", gst::List::new(formats)).field("width", w as i32).field("height", h as i32);
            c.build()
        } else {
            chain.extend([caps(&format!("video/x-raw,width={w},height={h}"))?, make("videoconvertscale")?]);
            "video/x-raw,format=RGBA".parse().map_err(|_| "aperçu indisponible")?
        };
        let failed = Arc::new(failed);
        let refused = failed.clone();
        let sink = gst_app::AppSink::builder()
            .caps(&kept)
            .sync(false)
            .max_buffers(1)
            .drop(true)
            .callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |s| {
                        let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        if want.gpu {
                            let Some((width, height, shared)) = share::Shared::new(&sample) else {
                                refused("image partagée illisible".into());
                                return Err(gst::FlowError::Eos);
                            };
                            frame(PreviewFrame { width, height, image: PreviewImage::Gpu(shared) });
                        } else if let Some(t) = pixels(&sample, copy) {
                            frame(PreviewFrame { width: t.width, height: t.height, image: PreviewImage::Cpu(Arc::new(t)) });
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            )
            .build();
        // Une image gardée en réserve dans le pipeline retiendrait une surface de plus.
        sink.set_property("enable-last-sample", false);
        chain.push(sink.upcast());
        self.attach(chain, main, move |e| failed(e)).ok_or_else(|| "aperçu indisponible".into())
    }

    /// Change la cadence d'un aperçu qui tourne.
    pub fn set_preview_fps(&self, b: &Branch, fps: u32) {
        b.main.set_property("max-rate", fps as i32);
    }

    /// Branche une suite d'éléments sur la capture qui tourne.
    fn attach(&self, elements: Vec<gst::Element>, main: gst::Element, failed: impl Fn(String) + Send + Sync + 'static) -> Option<Branch> {
        let dead = Arc::new(AtomicBool::new(false));
        let names: Vec<glib::GString> = elements.iter().map(|e| e.name()).collect();
        self.guards.hold().push(Guard { names: names.clone(), dead: dead.clone(), failed: Box::new(failed) });
        let link = || -> Option<gst::Pad> {
            gst::Element::link_many(&elements).ok()?;
            for e in elements.iter().rev() {
                e.sync_state_with_parent().ok()?;
            }
            let pad = self.tee.request_pad_simple("src_%u")?;
            // Cet encodeur tombé, la capture ne doit plus rien lui envoyer : son erreur remonterait jusqu'à elle.
            let d = dead.clone();
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                if d.load(Ordering::SeqCst) { gst::PadProbeReturn::Drop } else { gst::PadProbeReturn::Ok }
            });
            pad.link(&elements[0].static_pad("sink")?).ok()?;
            Some(pad)
        };
        self.pipeline.add_many(&elements).ok()?;
        match link() {
            Some(pad) => Some(Branch { elements, pad, main }),
            None => {
                self.discard(&elements);
                None
            }
        }
    }

    /// Demande une image clé tout de suite, pour qu'un enregistrement démarre sans attendre.
    pub fn force_key(&self, b: &Branch) {
        // L'encodeur AV1 des essais ne sait pas le faire.
        if fake() && b.main.factory().is_some_and(|f| f.name() == "svtav1enc") {
            return;
        }
        if let Some(p) = b.main.static_pad("src") {
            p.send_event(gst_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build());
        }
    }

    pub fn remove(&self, b: Branch) {
        // La sortie est coupée entre deux images : les autres encodeurs ne s'arrêtent pas.
        let (tx, rx) = std::sync::mpsc::channel();
        let sink = b.elements[0].static_pad("sink");
        b.pad.add_probe(gst::PadProbeType::IDLE, move |pad, _| {
            if let Some(s) = &sink {
                let _ = pad.unlink(s);
            }
            let _ = tx.send(());
            gst::PadProbeReturn::Remove
        });
        let _ = rx.recv_timeout(Duration::from_secs(1));
        self.tee.release_request_pad(&b.pad);
        self.discard(&b.elements);
    }

    fn discard(&self, elements: &[gst::Element]) {
        if let Some(first) = elements.first().map(|e| e.name()) {
            self.guards.hold().retain(|g| !g.names.contains(&first));
        }
        for e in elements {
            let _ = e.set_state(gst::State::Null);
        }
        let _ = self.pipeline.remove_many(elements);
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

pub fn describe(m: &gst::Message) -> String {
    match m.view() {
        gst::MessageView::Error(e) => {
            let text = e.error().to_string();
            if ["target not found", "unconnected", "no target"].iter().any(|t| text.contains(t)) {
                return "la fenêtre ou l'écran partagé a été fermé".into();
            }
            let detail = e.debug().map(|d| d.lines().last().unwrap_or("").to_string()).unwrap_or_default();
            format!("{text} ({detail})")
        }
        _ => "la fenêtre ou l'écran partagé a été fermé".into(),
    }
}

/// Décode une vidéo et la réencode, sans que les images quittent la carte. `next` donne les images encodées et leur
/// date, `out` reçoit le résultat, à cadence constante. Tout se passe sur le fil appelant.
pub fn transcode(job: &Job, mut next: impl FnMut() -> Option<(i64, Vec<u8>)>, mut out: impl FnMut(Sample)) -> Res<()> {
    init()?;
    let gpu = Gpu::find()?;
    let named = |kind: &str, c: Codec| gpu.factory(kind).and_then(|f| f.create().build().ok()).ok_or_else(|| format!("votre carte ne relit pas le {}", c.name()));
    let (kind, parse, format) = match job.codec {
        Codec::H264 => ("h264dec", "h264parse", "video/x-h264,stream-format=byte-stream,alignment=au"),
        Codec::Hevc => ("h265dec", "h265parse", "video/x-h265,stream-format=byte-stream,alignment=au"),
        Codec::Av1 => ("av1dec", "av1parse", "video/x-av1,stream-format=obu-stream,alignment=tu"),
    };
    let input: gst::Caps = format!("{format},framerate={}/1", job.fps).parse().map_err(|_| "export impossible")?;
    let src = gst_app::AppSrc::builder().caps(&input).format(gst::Format::Time).block(true).max_bytes(4 << 20).build();
    let decoder = named(kind, job.codec)?;
    // Les images d'avant le passage ne servent qu'au décodeur. L'AV1 peut avoir deux lignes de trop, voir mp4.rs.
    let (from, size) = (job.from as u64, job.size);
    let pad = decoder.static_pad("src").ok_or("export impossible")?;
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let Some(b) = info.buffer_mut() else { return gst::PadProbeReturn::Ok };
        if b.pts().is_none_or(|t| t.nseconds() + 1_000_000 < from) {
            return gst::PadProbeReturn::Drop;
        }
        if b.meta::<gst_video::VideoMeta>().is_some_and(|m| m.height() > size.1) {
            gst_video::VideoCropMeta::add(b.make_mut(), (0, 0, size.0, size.1));
        }
        gst::PadProbeReturn::Ok
    });
    let surface = if fake() { "video/x-raw,format=I420" } else { "video/x-raw(memory:VAMemory),format=NV12" };
    let rate = make("videorate")?;
    rate.set_property("skip-to-first", true);
    let (w, h) = output_size(job.size.0, job.size.1, job.spec.max_height);
    let enc = named("h264enc", Codec::H264)?;
    configure(&enc, &job.spec);
    let done = make("h264parse")?;
    done.set_property("config-interval", -1i32);
    let (tx, rx) = std::sync::mpsc::channel();
    let sink = gst_app::AppSink::builder()
        .caps(&"video/x-h264,stream-format=byte-stream,alignment=au".parse::<gst::Caps>().map_err(|e| e.to_string())?)
        .sync(false)
        .callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let data = sample.buffer().ok_or(gst::FlowError::Error)?.map_readable().map_err(|_| gst::FlowError::Error)?;
                    tx.send(to_sample(Codec::H264, &data)).map_err(|_| gst::FlowError::Eos)?;
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        )
        .build();
    // La conversion logicielle des essais a besoin d'un format commun avant la cadence.
    let first = if fake() { vec![make("videoconvertscale")?] } else { vec![] };
    let post = gpu.factory("postproc").and_then(|f| f.create().build().ok()).ok_or("export impossible")?;
    let mut all: Vec<gst::Element> = vec![src.clone().upcast(), make(parse)?, decoder];
    all.extend(first);
    all.extend([rate, caps(&format!("{},framerate={}/1", surface.split(',').next().unwrap_or(surface), job.spec.fps))?, post]);
    all.extend([caps(&format!("{surface},width={w},height={h}"))?, enc, done, sink.upcast()]);
    let p = gst::Pipeline::new();
    p.add_many(&all).and_then(|_| gst::Element::link_many(&all)).map_err(|_| "export impossible")?;
    let bus = p.bus().ok_or("pipeline sans bus")?;
    let p = Stop(p);
    p.0.set_state(gst::State::Playing).map_err(|_| "votre carte refuse cet export".to_string())?;
    while let Some((at, d)) = next() {
        let mut b = gst::Buffer::from_mut_slice(d);
        if let Some(b) = b.get_mut() {
            b.set_pts(gst::ClockTime::from_nseconds(at as u64));
        }
        if src.push_buffer(b).is_err() {
            break;
        }
        rx.try_iter().for_each(&mut out);
    }
    let _ = src.end_of_stream();
    loop {
        let m = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(50), &[gst::MessageType::Error, gst::MessageType::Eos]);
        rx.try_iter().for_each(&mut out);
        match m.as_ref().map(|m| m.view()) {
            None => {}
            Some(gst::MessageView::Eos(_)) => return Ok(()),
            Some(_) => {
                crate::log_line(&format!("export arrêté : {}", m.as_ref().map(describe).unwrap_or_default()));
                return Err("la carte n'a pas pu relire ou réencoder la vidéo".into());
            }
        }
    }
}

/// Images par seconde que la carte convertit et encode au plus, dans la taille donnée.
pub fn bench(codec: Codec, (w, h): (u32, u32)) -> Res<f32> {
    init()?;
    let gpu = Gpu::find()?;
    let bad = "essai de vitesse impossible";
    let post = || gpu.factory("postproc").and_then(|f| f.create().build().ok()).ok_or(bad);
    let enc = gpu.factory(encoder_kind(codec)).and_then(|f| f.create().build().ok()).ok_or_else(|| format!("votre carte n'encode pas en {}", codec.name()))?;
    configure(&enc, &EncoderSpec { codec, rate: Rate::Quality(21), fps: 60, max_height: None, key_seconds: 2 });
    let memory = if fake() { "video/x-raw" } else { "video/x-raw(memory:VAMemory)" };
    let nv12 = if fake() { "I420" } else { "NV12" };
    let size = format!("width={w},height={h},framerate=60/1");
    let source = |c: &str| -> Res<gst_app::AppSrc> {
        let c: gst::Caps = c.parse().map_err(|_| bad)?;
        let s = gst_app::AppSrc::builder().caps(&c).format(gst::Format::Time).block(true).max_bytes(0).build();
        s.set_property("max-buffers", 4u64);
        Ok(s)
    };
    // Une première chaîne dépose quelques images sur la carte ; la seconde les encode en boucle. Dans la même
    // pipeline : elles partagent ainsi la même connexion à la carte.
    let up = source(&format!("video/x-raw,format=BGRx,{size}"))?;
    let onboard = format!("{memory},format=BGRx,{size}");
    let there = gst_app::AppSink::builder().caps(&onboard.parse::<gst::Caps>().map_err(|_| bad)?).sync(false).build();
    let again = source(&onboard)?;
    let count = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let c = count.clone();
    let end = gst_app::AppSink::builder()
        .sync(false)
        .callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        )
        .build();
    // Chaque chaîne démarre sans attendre l'autre.
    [&there, &end].iter().for_each(|s| s.set_property("async", false));
    let first = [up.clone().upcast(), post()?, there.clone().upcast()];
    let second = [again.clone().upcast(), post()?, caps(&format!("{memory},format={nv12},{size}"))?, enc, end.upcast()];
    let p = gst::Pipeline::new();
    for chain in [&first[..], &second[..]] {
        p.add_many(chain).and_then(|_| gst::Element::link_many(chain)).map_err(|_| bad)?;
    }
    let p = Stop(p);
    p.0.set_state(gst::State::Playing).map_err(|_| bad)?;
    let wait = gst::ClockTime::from_seconds(3);
    let mut pictures = vec![];
    for n in 0..4u32 {
        let mut b = gst::Buffer::from_mut_slice(crate::engine::video::bench_picture(n, w, h));
        if let Some(b) = b.get_mut() {
            b.set_pts(gst::ClockTime::from_mseconds(n as u64 * 16));
        }
        up.push_buffer(b).map_err(|_| bad)?;
        pictures.push(there.try_pull_sample(wait).and_then(|s| s.buffer_owned()).ok_or(bad)?);
    }
    let mut start = None;
    for n in 0u64.. {
        let mut b = pictures[n as usize % 4].copy();
        if let Some(b) = b.get_mut() {
            b.set_pts(gst::ClockTime::from_nseconds(n * 1_000_000_000 / 60));
        }
        again.push_buffer(b).map_err(|_| "la carte n'a pas suivi l'essai de vitesse")?;
        let done = count.load(Ordering::SeqCst);
        // Les premières images paient la mise en route.
        match start {
            None if done >= 5 => start = Some((Instant::now(), done)),
            Some((t, before)) if t.elapsed() >= crate::engine::video::BENCH => return Ok((done - before) as f32 / t.elapsed().as_secs_f32()),
            _ => {}
        }
    }
    Err(bad.into())
}

/// Arrête la pipeline même si l'on sort plus tôt que prévu.
struct Stop(gst::Pipeline);

impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

/// Formats que l'élément sait partager par « dma_buf », d'après le pilote.
fn drm_formats(e: &gst::Element) -> Vec<String> {
    let Some(caps) = e.static_pad("src").map(|p| p.query_caps(None)) else { return vec![] };
    let mut found = vec![];
    for s in caps.iter() {
        if let Ok(l) = s.get::<gst::List>("drm-format") {
            found.extend(l.iter().filter_map(|v| v.get::<String>().ok()));
        } else if let Ok(f) = s.get::<String>("drm-format") {
            found.push(f);
        }
    }
    found
}

/// Règle l'encodeur. Les options varient selon le modèle : celles qui manquent sont ignorées.
fn configure(e: &gst::Element, s: &EncoderSpec) {
    let set = |k: &str, v: String| {
        if e.has_property(k) {
            e.set_property_from_str(k, &v);
        }
    };
    set("key-int-max", (s.fps * s.key_seconds).to_string());
    if fake() {
        set("speed-preset", "ultrafast".into());
        set("tune", "zerolatency".into());
        set("preset", "12".into());
        if let Rate::Constant(k) = s.rate {
            set("bitrate", k.to_string());
        }
        if s.codec == Codec::Av1 {
            set("intra-period-length", (s.fps * s.key_seconds - 1).to_string());
        }
        return;
    }
    set("b-frames", "0".into());
    match s.rate {
        Rate::Quality(q) => {
            set("rate-control", "cqp".into());
            if s.codec == Codec::Av1 {
                set("qp", (q * 4).to_string());
            } else {
                set("qpi", q.to_string());
                set("qpp", q.to_string());
            }
            set("target-usage", "4".into());
        }
        Rate::Constant(k) => {
            set("rate-control", "cbr".into());
            set("bitrate", k.to_string());
            set("target-usage", "2".into());
        }
    }
}

/// Donne accès aux pixels RGBA d'une image : données, largeur, hauteur, octets par ligne.
pub(super) fn pixels<T>(s: &gst::Sample, f: impl FnOnce(&[u8], usize, usize, usize) -> T) -> Option<T> {
    let info = gst_video::VideoInfo::from_caps(s.caps()?).ok()?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(s.buffer()?, &info).ok()?;
    let stride = frame.plane_stride()[0] as usize;
    Some(f(frame.plane_data(0).ok()?, info.width() as usize, info.height() as usize, stride))
}

/// Une image fixe de la source, réduite, pour l'interface.
pub fn thumbnail(portal: &Portal) -> Option<Thumbnail> {
    init().ok()?;
    let src = make("pipewiresrc").ok()?;
    src.set_property("fd", unsafe { libc::dup(portal.fd.as_raw_fd()) });
    src.set_property("path", portal.node.to_string());
    let raw = caps("video/x-raw").ok()?;
    let scale = make("videoconvertscale").ok()?;
    let c: gst::Caps = "video/x-raw,format=RGBA".parse().ok()?;
    let sink = gst_app::AppSink::builder().caps(&c).sync(false).max_buffers(1).build();
    let pipeline = gst::Pipeline::new();
    let chain = [&src, &raw, &scale, sink.upcast_ref::<gst::Element>()];
    pipeline.add_many(chain).ok()?;
    gst::Element::link_many(chain).ok()?;
    let _ = pipeline.set_state(gst::State::Playing);
    let sample = sink.try_pull_sample(gst::ClockTime::from_seconds(3));
    let image = sample.and_then(|s| pixels(&s, shrink));
    let _ = pipeline.set_state(gst::State::Null);
    image
}

/// Lignes « 744C, C8, AMD Radeon RX 7900 XTX ».
pub fn marketing_name(list: &str, id: &str, rev: &str) -> Option<String> {
    list.lines().find_map(|l| {
        let mut p = l.splitn(3, ',').map(str::trim);
        let same = |a: &str, b: &str| u32::from_str_radix(a, 16).is_ok_and(|a| u32::from_str_radix(b, 16) == Ok(a));
        (same(p.next()?, id) && same(p.next()?, rev)).then(|| p.next().map(String::from))?
    })
}

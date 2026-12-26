//! Image sous Linux : bureau (PipeWire) -> carte graphique (VA-API) -> images encodées.
//!
//! Une seule capture sert à tout. La conversion est faite une fois, puis chaque sortie (fichier et
//! clips d'un côté, stream de l'autre) ajoute ou retire son encodeur sans toucher aux autres.

use super::portal::Portal;
use crate::bits::{to_sample, Codec};
use crate::engine::output::Picture;
use crate::engine::api::Thumbnail;
use crate::engine::video::{output_size, preview_size, shrink, EncoderSpec, Info, Rate, Shape, PREVIEW_FPS};
use gst::prelude::*;
use gst_video::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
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
fn fake() -> bool {
    cfg!(debug_assertions) && std::env::var_os("FAUSSE_CARTE").is_some()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gpu {
    /// Exemple : renderD128
    pub node: String,
}

impl Gpu {
    /// Le 7800X3D contient aussi une petite carte AMD : on prend celle qui a le plus de mémoire.
    pub fn find() -> Res<Gpu> {
        if fake() {
            return Ok(Gpu { node: "faux".into() });
        }
        let read = |p: String| std::fs::read_to_string(p).unwrap_or_default().trim().to_string();
        std::fs::read_dir("/sys/class/drm")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("renderD") && read(format!("/sys/class/drm/{n}/device/vendor")) == "0x1002")
            .max_by_key(|n| read(format!("/sys/class/drm/{n}/device/mem_info_vram_total")).parse::<u64>().unwrap_or(0))
            .map(|node| Gpu { node })
            .ok_or_else(|| "aucune carte AMD trouvée".into())
    }

    /// GStreamer nomme la première carte « vaXXX » et les suivantes « varenderD129XXX ».
    fn factory(&self, kind: &str) -> Option<gst::ElementFactory> {
        if fake() {
            let e = match kind {
                "postproc" => "videoconvertscale",
                "h264enc" => "x264enc",
                "av1enc" => "svtav1enc",
                _ => return None,
            };
            return gst::ElementFactory::find(e);
        }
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

fn encoder_kind(c: Codec) -> &'static str {
    match c {
        Codec::H264 => "h264enc",
        Codec::Hevc => "h265enc",
        Codec::Av1 => "av1enc",
    }
}

pub struct Capture {
    pipeline: gst::Pipeline,
    tee: gst::Element,
    gpu: Gpu,
    pub info: Info,
    base: i64,
    _portal: Portal,
}

pub struct Branch {
    elements: Vec<gst::Element>,
    pad: gst::Pad,
}

fn make(name: &str) -> Res<gst::Element> {
    gst::ElementFactory::make(name).build().map_err(|_| format!("composant manquant : {name}"))
}

fn caps(text: &str) -> Res<gst::Element> {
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
        let chain = [&src, &limit, &rate, &steady, &post, &out, &tee];
        pipeline.add_many(chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(chain).map_err(|_| "la carte graphique refuse ce format d'image")?;
        // Le son utilise la même horloge : les dates se comparent directement.
        pipeline.use_clock(Some(&gst::SystemClock::obtain()));

        // La taille est fixée à la première image. Si la fenêtre change ensuite, l'image est mise à
        // l'échelle : un fichier vidéo ne peut pas changer de taille en route.
        let found: Arc<Mutex<Option<Info>>> = Arc::default();
        let pad = post.static_pad("sink").ok_or("convertisseur sans entrée")?;
        let (f, o) = (found.clone(), out.clone());
        pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, i| {
            if let Some(gst::EventView::Caps(c)) = i.event().map(|e| e.view()) {
                let mut found = f.lock().unwrap();
                if let (None, Some(s)) = (&*found, c.caps().structure(0)) {
                    let get = |k: &str| s.get::<i32>(k).unwrap_or(0) as u32;
                    let (width, height) = output_size(get("width"), get("height"), shape.max_height);
                    let max_fps = s.get::<gst::Fraction>("max-framerate").ok().map(|r| r.numer() as f64 / r.denom() as f64);
                    let size = format!("{},width={width},height={height}", o.property::<gst::Caps>("caps"));
                    if let Ok(c) = size.parse::<gst::Caps>() {
                        o.set_property("caps", c);
                    }
                    *found = Some(Info { width, height, max_fps, direct });
                }
            }
            gst::PadProbeReturn::Ok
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
        while found.lock().unwrap().is_none() || ready.current_caps().is_none() {
            if let Some(m) = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(20), &[gst::MessageType::Error, gst::MessageType::Eos]) {
                return stop(describe(&m));
            }
            if Instant::now() > limit {
                return stop("le bureau n'envoie aucune image".into());
            }
        }
        let info = found.lock().unwrap().clone().ok_or("taille inconnue")?;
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
        Ok(Capture { pipeline, tee, gpu: gpu.clone(), info, base, _portal: portal })
    }

    /// Ajoute un encodeur pendant que la capture tourne.
    pub fn add(&self, spec: EncoderSpec, packet: impl Fn(Picture) + Send + Sync + 'static) -> Res<Branch> {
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
        self.attach(vec![queue, enc, parse, sink.upcast()]).ok_or_else(missing)
    }

    /// Petites images pour la fenêtre. La carte les réduit avant de les donner au processeur.
    pub fn add_preview(&self, frame: impl Fn(Thumbnail) + Send + Sync + 'static) -> Res<Branch> {
        let (w, h) = preview_size(self.info.width, self.info.height);
        let queue = make("queue")?;
        queue.set_property("max-size-buffers", 1u32);
        queue.set_property_from_str("leaky", "downstream");
        let rate = make("videorate")?;
        rate.set_property("drop-only", true);
        rate.set_property("max-rate", PREVIEW_FPS as i32);
        let post = self.gpu.factory("postproc").and_then(|f| f.create().build().ok()).ok_or("aperçu indisponible")?;
        let small = caps(&format!("video/x-raw,width={w},height={h}"))?;
        let rgba: gst::Caps = "video/x-raw,format=RGBA".parse().map_err(|_| "aperçu indisponible")?;
        let sink = gst_app::AppSink::builder()
            .caps(&rgba)
            .sync(false)
            .max_buffers(1)
            .drop(true)
            .callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |s| {
                        let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        if let Some(t) = pixels(&sample, |data, w, h, stride| {
                            let rgba = (0..h).flat_map(|y| &data[y * stride..y * stride + w * 4]).copied().collect();
                            Thumbnail { width: w as u32, height: h as u32, rgba }
                        }) {
                            frame(t);
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            )
            .build();
        self.attach(vec![queue, rate, post, small, make("videoconvertscale")?, sink.upcast()]).ok_or_else(|| "aperçu indisponible".into())
    }

    /// Branche une suite d'éléments sur la capture qui tourne.
    fn attach(&self, elements: Vec<gst::Element>) -> Option<Branch> {
        let link = || -> Option<gst::Pad> {
            gst::Element::link_many(&elements).ok()?;
            for e in elements.iter().rev() {
                e.sync_state_with_parent().ok()?;
            }
            let pad = self.tee.request_pad_simple("src_%u")?;
            pad.link(&elements[0].static_pad("sink")?).ok()?;
            Some(pad)
        };
        self.pipeline.add_many(&elements).ok()?;
        match link() {
            Some(pad) => Some(Branch { elements, pad }),
            None => {
                self.discard(&elements);
                None
            }
        }
    }

    /// Demande une image clé tout de suite, pour qu'un enregistrement démarre sans attendre.
    pub fn force_key(&self, b: &Branch) {
        // L'encodeur AV1 des essais ne sait pas le faire.
        if fake() && b.elements[2].factory().is_some_and(|f| f.name() == "av1parse") {
            return;
        }
        if let Some(p) = b.elements[1].static_pad("src") {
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

fn describe(m: &gst::Message) -> String {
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

/// Règle l'encodeur. Les options varient selon le modèle : celles qui manquent sont ignorées.
fn configure(e: &gst::Element, s: &EncoderSpec) {
    let set = |k: &str, v: String| {
        if e.has_property(k) {
            e.set_property_from_str(k, &v);
        }
    };
    set("key-int-max", (s.fps * 2).to_string());
    if fake() {
        set("speed-preset", "ultrafast".into());
        set("tune", "zerolatency".into());
        set("preset", "12".into());
        if let Rate::Constant(k) = s.rate {
            set("bitrate", k.to_string());
        }
        if s.codec == Codec::Av1 {
            set("intra-period-length", (s.fps * 2 - 1).to_string());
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
fn pixels<T>(s: &gst::Sample, f: impl FnOnce(&[u8], usize, usize, usize) -> T) -> Option<T> {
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

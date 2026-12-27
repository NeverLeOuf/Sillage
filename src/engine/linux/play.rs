//! Relecture d'une vidéo de Sillage : la carte décode, PipeWire joue le son.

use super::video::{caps, fake, init, make, pixels, Gpu};
use super::Res;
use crate::bits::Codec;
use crate::engine::api::Thumbnail;
use crate::engine::play::{Fill, Keep, Next};
use crate::engine::video::copy;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gst::prelude::*;
use pipewire as pw;
use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pw::spa::pod::{serialize::PodSerializer, Object, Pod, Value};
use std::sync::Arc;
use std::time::Duration;

/// Décodeur d'images, réduites à la taille voulue.
pub struct Frames {
    pipeline: gst::Pipeline,
    src: gst_app::AppSrc,
    sink: gst_app::AppSink,
}

impl Drop for Frames {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Frames {
    pub fn open(codec: Codec, size: (u32, u32), fps: u32, (w, h): (u32, u32), keep: Arc<Keep>) -> Res<Frames> {
        init()?;
        let gpu = Gpu::find()?;
        let (kind, parse, format) = match codec {
            Codec::H264 => ("h264dec", "h264parse", "video/x-h264,stream-format=byte-stream,alignment=au"),
            Codec::Hevc => ("h265dec", "h265parse", "video/x-h265,stream-format=byte-stream,alignment=au"),
            Codec::Av1 => ("av1dec", "av1parse", "video/x-av1,stream-format=obu-stream,alignment=tu"),
        };
        let bad = "lecture impossible";
        let input: gst::Caps = format!("{format},framerate={fps}/1").parse().map_err(|_| bad)?;
        let src = gst_app::AppSrc::builder().caps(&input).format(gst::Format::Time).build();
        let decoder = gpu.factory(kind).and_then(|f| f.create().build().ok()).ok_or_else(|| format!("votre carte ne relit pas le {}", codec.name()))?;
        let pad = decoder.static_pad("src").ok_or(bad)?;
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            let Some(b) = info.buffer_mut() else { return gst::PadProbeReturn::Ok };
            // Écartée ici, une image ne coûte ni réduction ni copie.
            if !keep.decoded(b.pts().map_or(0, |t| t.nseconds() as i64)) {
                return gst::PadProbeReturn::Drop;
            }
            // L'AV1 peut avoir deux lignes de trop, voir mp4.rs.
            if b.meta::<gst_video::VideoMeta>().is_some_and(|m| m.height() > size.1) {
                gst_video::VideoCropMeta::add(b.make_mut(), (0, 0, size.0, size.1));
            }
            gst::PadProbeReturn::Ok
        });
        let mut all: Vec<gst::Element> = vec![src.clone().upcast(), make(parse)?, decoder];
        if !fake() {
            all.push(gpu.factory("postproc").and_then(|f| f.create().build().ok()).ok_or(bad)?);
            all.push(caps(&format!("video/x-raw,width={w},height={h}"))?);
        }
        all.push(make("videoconvertscale")?);
        let kept: gst::Caps = format!("video/x-raw,format=RGBA,width={w},height={h}").parse().map_err(|_| bad)?;
        let sink = gst_app::AppSink::builder().caps(&kept).sync(false).build();
        sink.set_property("enable-last-sample", false);
        all.push(sink.clone().upcast());
        let pipeline = gst::Pipeline::new();
        pipeline.add_many(&all).and_then(|_| gst::Element::link_many(&all)).map_err(|_| bad)?;
        let me = Frames { pipeline, src, sink };
        me.pipeline.set_state(gst::State::Playing).map_err(|_| "votre carte refuse de relire cette vidéo")?;
        Ok(me)
    }

    pub fn push(&mut self, at: i64, data: Vec<u8>) -> Res<()> {
        let mut b = gst::Buffer::from_mut_slice(data);
        if let Some(b) = b.get_mut() {
            b.set_pts(gst::ClockTime::from_nseconds(at as u64));
        }
        self.src.push_buffer(b).map(|_| ()).map_err(|_| "votre carte n'a pas pu relire cette vidéo".into())
    }

    /// Plus rien à décoder : les images retenues par le décodeur sortent.
    pub fn end(&mut self) {
        let _ = self.src.end_of_stream();
    }

    pub fn next(&mut self, wait: Duration) -> Res<Next> {
        if let Some(s) = self.sink.try_pull_sample(gst::ClockTime::from_nseconds(wait.as_nanos() as u64)) {
            let at = s.buffer().and_then(|b| b.pts()).map_or(0, |t| t.nseconds() as i64);
            let image: Thumbnail = pixels(&s, copy).ok_or("image illisible")?;
            return Ok(Next::Image(at, image));
        }
        if self.sink.is_eos() {
            return Ok(Next::End);
        }
        let failed = self.pipeline.bus().and_then(|b| b.pop_filtered(&[gst::MessageType::Error]));
        if let Some(m) = failed {
            crate::log!("lecture arrêtée : {}", super::video::describe(&m));
            return Err("votre carte n'a pas pu relire cette vidéo".into());
        }
        Ok(Next::Nothing)
    }
}

/// Décodeur AAC. Rend 1024 échantillons stéréo par bloc.
pub struct Aac(fdk_aac::dec::Decoder);

// Le décodeur n'est utilisé que par un fil à la fois.
unsafe impl Send for Aac {}

impl Aac {
    pub fn new(config: &[u8]) -> Res<Aac> {
        let mut d = fdk_aac::dec::Decoder::new(fdk_aac::dec::Transport::Raw);
        d.config_raw(config).map_err(|e| format!("son illisible : {e}"))?;
        Ok(Aac(d))
    }

    pub fn decode(&mut self, block: &[u8]) -> Vec<i16> {
        let mut pcm = vec![0; 2048];
        let ok = self.0.fill(block).is_ok() && self.0.decode_frame(&mut pcm).is_ok();
        if !ok {
            pcm.fill(0);
        }
        pcm
    }

    /// Retard propre au décodeur, en échantillons.
    pub fn delay(&self) -> i64 {
        self.0.stream_info().outputDelay as i64
    }

    /// À appeler avant de reprendre ailleurs.
    pub fn reset(&mut self) {}
}

/// Sortie son. S'arrête quand on la lâche.
pub struct Speaker {
    stop: pw::channel::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Speaker {
    /// `fill` remplit chaque tampon ; il est appelé depuis un fil en temps réel.
    pub fn open(fill: Fill) -> Speaker {
        let (stop, rx) = pw::channel::channel();
        let run = move || {
            if let Err(e) = speak(fill, rx) {
                crate::log!("lecture sans son : {e}");
            }
        };
        Speaker { stop, thread: std::thread::Builder::new().name("lecture-son".into()).spawn(run).ok() }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn speak(mut fill: Fill, stop: pw::channel::Receiver<()>) -> Result<(), pw::Error> {
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_rc(None)?;
    let _stop = stop.attach(main.loop_(), {
        let main = main.clone();
        move |_| main.quit()
    });
    let props = pw::properties::properties! {
        "media.type" => "Audio",
        "media.category" => "Playback",
        "media.role" => "Movie",
        "application.name" => "Sillage",
        // Ce nom écarte la relecture d'un enregistrement en cours, voir sound.rs.
        "node.name" => "sillage-bip-lecture",
        "node.description" => "Sillage (lecture)",
        "node.latency" => "1024/48000"
    };
    let stream = pw::stream::StreamRc::new(core, "Sillage (lecture)", props)?;
    let _listener = stream
        .add_local_listener::<()>()
        .process(move |s, _| {
            let Some(mut b) = s.dequeue_buffer() else { return };
            let Some(d) = b.datas_mut().first_mut() else { return };
            let mut bytes = 0;
            if let Some(out) = d.data() {
                let n = (out.len() / 4).min(1024);
                let mut pcm = [0i16; 1024];
                for part in out[..n * 4].chunks_mut(pcm.len() * 2) {
                    let pcm = &mut pcm[..part.len() / 2];
                    fill(pcm);
                    part.as_chunks_mut::<2>().0.iter_mut().zip(pcm).for_each(|(o, i)| o.copy_from_slice(&i.to_le_bytes()));
                }
                bytes = n * 4;
            }
            let c = d.chunk_mut();
            *c.offset_mut() = 0;
            *c.stride_mut() = 4;
            *c.size_mut() = bytes as u32;
        })
        .register()?;
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::S16LE);
    info.set_rate(48_000);
    info.set_channels(2);
    let mut position = [0; pw::spa::param::audio::MAX_CHANNELS];
    position[0] = pw::spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = pw::spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let object = Value::Object(Object {
        type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: pw::spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    });
    let bytes = PodSerializer::serialize(std::io::Cursor::new(vec![]), &object).map_err(|_| pw::Error::CreationFailed)?.0.into_inner();
    let mut params = [Pod::from_bytes(&bytes).ok_or(pw::Error::CreationFailed)?];
    let flags = pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::RT_PROCESS;
    stream.connect(pw::spa::utils::Direction::Output, None, flags, &mut params)?;
    main.run();
    Ok(())
}

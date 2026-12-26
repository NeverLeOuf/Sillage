//! Caméras, par PipeWire : la même caméra peut servir à Discord en même temps.
//! Elles tournent à part : une caméra en panne n'arrête jamais l'enregistrement.

use super::video::{describe, init};
use super::Res;
use crate::engine::api::{Device, Thumbnail};
use crate::engine::video::copy;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video::prelude::*;
use gstreamer_video::{VideoConverter, VideoFormat, VideoFrame, VideoFrameRef, VideoInfo};

pub struct Source {
    pub id: String,
    pipeline: gst::Pipeline,
}

/// Les caméras branchées.
pub fn list() -> Vec<Device> {
    super::sound::devices().2
}

impl Source {
    /// `failed` est appelé si la caméra s'arrête.
    pub fn open(id: &str, frame: impl Fn(Thumbnail) + Send + Sync + 'static, failed: impl Fn(String) + Send + 'static) -> Res<Source> {
        init()?;
        let make = |n: &str| gst::ElementFactory::make(n).build().map_err(|_| format!("composant manquant : {n}"));
        let src = make("pipewiresrc")?;
        src.set_property("target-object", id);
        // Le JPEG d'abord : en images brutes, l'USB ne laisse passer que 10 images/s en 720p.
        let size = "width=[1,1280],height=[1,720],framerate=[24/1,60/1]";
        let any: gst::Caps = format!("image/jpeg,{size};video/x-raw,{size};image/jpeg;video/x-raw").parse().map_err(|_| "format de caméra")?;
        let filter = make("capsfilter")?;
        filter.set_property("caps", any);
        let sink = gst_app::AppSink::builder().sync(false).max_buffers(1).drop(true).build();
        let pipeline = gst::Pipeline::new();
        let chain = [&src, &filter, sink.upcast_ref()];
        pipeline.add_many(chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(chain).map_err(|_| "la caméra refuse ce format")?;
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    // Une image abîmée est fréquente au démarrage : on attend la suivante.
                    if let Some(t) = decode(&sample) {
                        frame(t);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        if pipeline.set_state(gst::State::Playing).is_err() {
            let _ = pipeline.set_state(gst::State::Null);
            return Err("la caméra ne répond pas".into());
        }
        let bus = pipeline.bus().ok_or("caméra sans bus")?;
        let weak = pipeline.downgrade();
        std::thread::spawn(move || loop {
            let m = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(500), &[gst::MessageType::Error, gst::MessageType::Eos]);
            if weak.upgrade().is_none() {
                return;
            }
            if let Some(m) = m {
                return failed(format!("la caméra s'est arrêtée : {}", describe(&m)));
            }
        });
        Ok(Source { id: id.into(), pipeline })
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn decode(s: &gst::Sample) -> Option<Thumbnail> {
    if s.caps()?.structure(0)?.name() == "image/jpeg" {
        let data = s.buffer()?.map_readable().ok()?;
        let i = image::load_from_memory_with_format(&data, image::ImageFormat::Jpeg).ok()?.to_rgba8();
        return Some(copy(&i, i.width() as usize, i.height() as usize, i.width() as usize * 4));
    }
    let from = VideoInfo::from_caps(s.caps()?).ok()?;
    let to = VideoInfo::builder(VideoFormat::Rgba, from.width(), from.height()).fps(from.fps()).build().ok()?;
    let source = VideoFrameRef::from_buffer_ref_readable(s.buffer()?, &from).ok()?;
    let mut out = VideoFrame::from_buffer_writable(gst::Buffer::with_size(to.size()).ok()?, &to).ok()?;
    VideoConverter::new(&from, &to, None).ok()?.frame_ref(&source, &mut out.as_mut_video_frame_ref());
    let stride = to.stride()[0] as usize;
    Some(copy(out.plane_data(0).ok()?, to.width() as usize, to.height() as usize, stride))
}

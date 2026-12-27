//! Son sous Linux : trois entrées PipeWire (jeu, micro, voix). Chaque application qui joue du son est
//! reliée à l'entrée « jeu » ou « voix » ; PipeWire fait lui-même le mélange et la conversion en 48 kHz.
//! Rien n'est modifié dans les réglages du bureau : les liens s'ajoutent, puis disparaissent avec nous.

use crate::engine::api::{Device, Track};
use crate::engine::audio::{Listen, Sink};
use pipewire as pw;
use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pw::spa::pod::{serialize::PodSerializer, Object, Pod, Value};
use pw::types::ObjectType;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Applications vocales, reconnues à leur nom.
const VOICE: [&str; 12] = [
    "discord", "webrtc voiceengine", "vesktop", "webcord", "legcord", "armcord", "equibop", "teamspeak", "ts3client", "mumble",
    "guilded", "zapzap",
];

pub fn now() -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as i64 * 1_000_000_000 + t.tv_nsec as i64
}

pub struct Sound {
    stop: pw::channel::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Sound {
    /// `failed` est appelé si PipeWire ne répond pas ou se coupe.
    pub fn start(what: Listen, sink: Sink, failed: impl Fn(String) + Send + 'static) -> Sound {
        let (stop, rx) = pw::channel::channel();
        let thread = std::thread::Builder::new()
            .name("son".into())
            .spawn(move || {
                if let Err(e) = run(what, sink, rx) {
                    failed(format!("le son n'est pas disponible : {e}"));
                }
            })
            .ok();
        Sound { stop, thread }
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Node {
    track: Track,
}

struct Port {
    node: u32,
    channel: String,
}

#[derive(Default)]
struct Graph {
    nodes: HashMap<u32, Node>,
    outputs: HashMap<u32, Port>,
    inputs: HashMap<u32, Port>,
    /// (port de sortie, port d'entrée) ; le lien disparaît avec l'objet.
    links: HashMap<(u32, u32), pw::link::Link>,
}

/// Entrées de Sillage auxquelles relier une voie : tout est ramené en stéréo.
fn sides(channel: &str) -> &'static [&'static str] {
    match channel {
        "FL" | "RL" | "SL" | "AUX0" => &["FL"],
        "FR" | "RR" | "SR" | "AUX1" => &["FR"],
        "LFE" => &[],
        _ => &["FL", "FR"],
    }
}

/// Les micros, puis les programmes qui jouent du son.
pub fn list() -> (Vec<Device>, Vec<String>) {
    let (mics, apps, _) = devices();
    (mics, apps)
}

type Found = (Vec<Device>, Vec<String>, Vec<Device>);

/// Micros, programmes qui jouent du son et caméras.
pub fn devices() -> Found {
    let found: Rc<RefCell<Found>> = Rc::default();
    let look = || -> Result<(), pw::Error> {
        pw::init();
        let main = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&main, None)?;
        let core = context.connect_rc(None)?;
        let registry = core.get_registry_rc()?;
        let f = found.clone();
        let _registry = registry
            .add_listener_local()
            .global(move |g| {
                let Some(p) = g.props.filter(|_| g.type_ == ObjectType::Node) else { return };
                let id = p.get("node.name").unwrap_or("");
                match p.get("media.class") {
                    // Un partage d'écran en cours est aussi une source vidéo, mais pas une caméra.
                    Some("Video/Source") if p.get("device.api").is_none() && p.get("media.role") != Some("Camera") => {}
                    Some(class @ ("Audio/Source" | "Audio/Source/Virtual" | "Video/Source")) => {
                        let name = p.get("node.description").or(p.get("node.nick")).unwrap_or(id);
                        let d = Device { id: id.into(), name: name.into() };
                        let mut f = f.borrow_mut();
                        if class == "Video/Source" { f.2.push(d) } else { f.0.push(d) }
                    }
                    Some("Stream/Output/Audio") if !id.contains("sillage-bip") => {
                        f.borrow_mut().1.push(p.get("application.name").unwrap_or(id).to_lowercase());
                    }
                    _ => {}
                }
            })
            .register();
        // PipeWire répond à « sync » après avoir tout listé. Une seconde au plus s'il ne répond pas.
        let asked = core.sync(0)?;
        let m = main.clone();
        let _core = core.add_listener_local().done(move |_, seq| if seq == asked { m.quit() }).register();
        let m = main.clone();
        let timer = main.loop_().add_timer(move |_| m.quit());
        let _ = timer.update_timer(Some(std::time::Duration::from_secs(1)), None);
        main.run();
        Ok(())
    };
    let _ = look();
    let (mics, mut apps, cameras) = found.take();
    apps.sort();
    apps.dedup();
    (mics, apps, cameras)
}

fn run(what: Listen, sink: Sink, stop: pw::channel::Receiver<()>) -> Result<(), pw::Error> {
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;
    let _stop = stop.attach(main.loop_(), {
        let main = main.clone();
        move |_| main.quit()
    });
    let lost = Rc::new(RefCell::new(false));
    let _core = core
        .add_listener_local()
        .error({
            let (main, lost) = (main.clone(), lost.clone());
            move |id, _, res, _| {
                // -EPIPE sur le cœur : PipeWire s'est arrêté.
                if id == 0 && res == -libc::EPIPE {
                    *lost.borrow_mut() = true;
                    main.quit();
                }
            }
        })
        .register();

    let mut streams = vec![];
    for track in Track::ALL {
        streams.push(capture(&core, track, what.mic.as_deref(), sink.clone())?);
    }
    let ours: Rc<Vec<(Track, pw::stream::StreamRc)>> = Rc::new(streams.iter().map(|s| (s.0, s.1.clone())).collect());

    let graph = Rc::new(RefCell::new(Graph::default()));
    let _registry = registry
        .add_listener_local()
        .global({
            let (graph, core, ours) = (graph.clone(), core.clone(), ours.clone());
            let is_voice = move |name: &str| match &what.voice {
                Some(v) => name.contains(v.as_str()),
                None => VOICE.iter().any(|v| name.contains(v)),
            };
            move |g| {
                let Some(p) = g.props else { return };
                let mut graph = graph.borrow_mut();
                match g.type_ {
                    ObjectType::Node if p.get("media.class") == Some("Stream/Output/Audio") => {
                        let name = format!("{} {}", p.get("application.name").unwrap_or(""), p.get("node.name").unwrap_or("")).to_lowercase();
                        // Les bips de Sillage ne doivent pas s'entendre dans la vidéo.
                        if !name.contains("sillage-bip") {
                            let track = if is_voice(&name) { Track::Voice } else { Track::Game };
                            graph.nodes.insert(g.id, Node { track });
                        }
                    }
                    ObjectType::Port => {
                        let Some(node) = p.get("node.id").and_then(|v| v.parse().ok()) else { return };
                        let port = Port { node, channel: p.get("audio.channel").unwrap_or("MONO").into() };
                        if p.get("port.direction") == Some("out") {
                            graph.outputs.insert(g.id, port);
                        } else if ours.iter().any(|s| s.1.node_id() == node) {
                            graph.inputs.insert(g.id, port);
                        }
                    }
                    _ => return,
                }
                connect(&core, &mut graph, &ours);
            }
        })
        .global_remove({
            let graph = graph.clone();
            move |id| {
                let mut g = graph.borrow_mut();
                g.nodes.remove(&id);
                g.outputs.remove(&id);
                g.inputs.remove(&id);
                g.links.retain(|k, _| k.0 != id && k.1 != id);
            }
        })
        .register();
    main.run();
    graph.borrow_mut().links.clear();
    if *lost.borrow() {
        return Err(pw::Error::CreationFailed);
    }
    Ok(())
}

fn connect(core: &pw::core::CoreRc, g: &mut Graph, ours: &[(Track, pw::stream::StreamRc)]) {
    let mut wanted = vec![];
    for (&out, port) in &g.outputs {
        let Some(node) = g.nodes.get(&port.node) else { continue };
        let Some(target) = ours.iter().find(|s| s.0 == node.track).map(|s| s.1.node_id()) else { continue };
        for (&input, i) in &g.inputs {
            if i.node == target && sides(&port.channel).contains(&i.channel.as_str()) && !g.links.contains_key(&(out, input)) {
                wanted.push((out, input, port.node, target));
            }
        }
    }
    for (out, input, from, to) in wanted {
        let props = pw::properties::properties! {
            "link.output.node" => from.to_string(),
            "link.output.port" => out.to_string(),
            "link.input.node" => to.to_string(),
            "link.input.port" => input.to_string(),
            // Notre écoute ne doit ni réveiller ni retenir le son du jeu.
            "link.passive" => "true",
            "object.linger" => "false"
        };
        if let Ok(l) = core.create_object::<pw::link::Link>("link-factory", &props) {
            g.links.insert((out, input), l);
        }
    }
}

type Stream = (Track, pw::stream::StreamRc, pw::stream::StreamListener<()>);

fn capture(core: &pw::core::CoreRc, track: Track, mic: Option<&str>, sink: Sink) -> Result<Stream, pw::Error> {
    let name = match track {
        Track::Game => "Sillage (jeu)",
        Track::Mic => "Sillage (micro)",
        Track::Voice => "Sillage (voix)",
    };
    let mut props = pw::properties::properties! {
        "media.type" => "Audio",
        "media.category" => "Capture",
        "media.role" => "Production",
        "application.name" => "Sillage",
        "node.name" => name,
        "node.description" => name,
        // Une grande latence demandée ici ne change pas celle du jeu.
        "node.latency" => "1024/48000"
    };
    if track != Track::Mic {
        props.insert("node.autoconnect", "false");
    } else if let Some(m) = mic {
        // Micro absent : PipeWire prend celui par défaut.
        props.insert("target.object", m);
    }
    let stream = pw::stream::StreamRc::new(core.clone(), name, props)?;
    let listener = stream
        .add_local_listener::<()>()
        .process(move |s, _| {
            let Some(mut b) = s.dequeue_buffer() else { return };
            let Some(d) = b.datas_mut().first_mut() else { return };
            let (from, len) = (d.chunk().offset() as usize, d.chunk().size() as usize);
            let Some(bytes) = d.data().and_then(|x| x.get(from..from + len)) else { return };
            // Tampon fixe : ce fil est en temps réel, il ne doit rien allouer.
            let mut pcm = [0f32; 16384];
            let mut n = 0;
            for (o, i) in pcm.iter_mut().zip(bytes.chunks_exact(4)) {
                *o = f32::from_le_bytes([i[0], i[1], i[2], i[3]]);
                n += 1;
            }
            // Heure du cycle de PipeWire, et non celle où ce fil a enfin pu tourner.
            let (now, cycle) = (now(), s.time().map_or(0, |t| t.now()));
            let end = if (0..200_000_000).contains(&(now - cycle)) { cycle } else { now };
            let at = end - n as i64 / 2 * 1_000_000_000 / 48_000;
            sink(track, at, &pcm[..n]);
        })
        .register()?;
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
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
    let mut flags = pw::stream::StreamFlags::MAP_BUFFERS;
    if track == Track::Mic {
        flags |= pw::stream::StreamFlags::AUTOCONNECT;
    }
    stream.connect(pw::spa::utils::Direction::Input, None, flags, &mut params)?;
    Ok((track, stream, listener))
}

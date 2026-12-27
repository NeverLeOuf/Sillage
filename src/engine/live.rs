//! Stream en RTMP ou RTMPS. H.264 classique ; HEVC et AV1 par « Enhanced RTMP » (YouTube).
//!
//! L'envoi a son propre fil : une connexion lente ne bloque ni la capture ni l'enregistrement.
//! Si elle ne suit plus, on saute jusqu'à la prochaine image clé, puis on reprend.

use crate::hold::Hold;
use super::api::{Service, Settings, Stream, StreamStatus};
use super::audio::Block;
use super::output::{Format, Packet, Picture};
use crate::bits::Codec;
use crate::mp4::codec_config;
use bytes::Bytes;
use rml_rtmp::handshake::{Handshake, HandshakeProcessResult, PeerType};
use rml_rtmp::sessions::{
    ClientSession, ClientSessionConfig, ClientSessionEvent as Event, ClientSessionResult as Outcome, PublishRequestType, StreamMetadata,
};
use rml_rtmp::time::RtmpTimestamp;
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Au-delà, la connexion ne suit plus : on saute des images.
const MAX_LATE: i64 = 3_000_000_000;
/// Durée des essais de reconnexion avant d'abandonner.
const GIVE_UP: Duration = Duration::from_secs(120);

pub struct Target {
    /// Essayées dans l'ordre.
    urls: Vec<String>,
    key: String,
}

impl Target {
    pub fn new(s: &Settings) -> Result<Target, String> {
        let mut key = s.stream_key.trim().to_string();
        let urls = match s.service {
            // La clé passe en clair en RTMP : cette adresse ne sert que si la version chiffrée ne répond pas.
            Service::Twitch => vec!["rtmps://ingest.global-contribute.live-video.net:443/app".into(), "rtmp://live.twitch.tv/app".into()],
            Service::YouTube => vec!["rtmps://a.rtmps.youtube.com:443/live2".into()],
            Service::Kick => {
                let u = s.stream_url.trim().trim_end_matches('/');
                if u.is_empty() {
                    return Err("il manque l'adresse du serveur, à copier dans le tableau de bord de Kick".into());
                }
                // Kick n'affiche pas toujours la fin de l'adresse.
                let bare = u.split_once("://").is_some_and(|(_, r)| !r.contains('/'));
                vec![if bare { format!("{u}/app") } else { u.into() }]
            }
            Service::Custom => {
                let mut u = s.stream_url.trim().trim_end_matches('/').to_string();
                // Certains services donnent une seule adresse, clé comprise.
                if key.is_empty() {
                    if let Some((a, k)) = u.clone().rsplit_once('/') {
                        (u, key) = (a.into(), k.into());
                    }
                }
                vec![u]
            }
        };
        if key.is_empty() {
            return Err("il manque la clé de stream".into());
        }
        urls.iter().try_for_each(|u| Address::parse(u).map(|_| ()))?;
        Ok(Target { urls, key })
    }
}

impl Target {
    /// Twitch reçoit le stream sans le montrer à personne.
    pub fn test(&mut self) {
        self.key += if self.key.contains('?') { "&bandwidthtest=true" } else { "?bandwidthtest=true" };
    }
}

#[derive(Debug, PartialEq)]
struct Address {
    tls: bool,
    host: String,
    port: u16,
    app: String,
}

impl Address {
    fn parse(u: &str) -> Result<Address, String> {
        let bad = || "l'adresse du stream doit ressembler à rtmp://serveur/app".to_string();
        let (scheme, rest) = u.split_once("://").ok_or_else(bad)?;
        let tls = match scheme {
            "rtmp" => false,
            "rtmps" => true,
            _ => return Err(bad()),
        };
        let (host, app) = rest.split_once('/').ok_or_else(bad)?;
        let (host, port) = match host.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().map_err(|_| bad())?),
            None => (host, if tls { 443 } else { 1935 }),
        };
        if host.is_empty() || app.is_empty() {
            return Err(bad());
        }
        Ok(Address { tls, host: host.into(), port, app: app.into() })
    }
}

struct Shared {
    queue: VecDeque<Packet>,
    /// Attend une image clé : au départ, après une coupure ou après un retard.
    need_key: bool,
    status: StreamStatus,
    since: Option<Instant>,
    dropped: u64,
    sent: VecDeque<(Instant, usize)>,
    stop: bool,
    ended: Option<String>,
}

pub struct Live {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn pts(p: &Packet) -> i64 {
    match p {
        Packet::Video(v) => v.pts,
        Packet::Audio(b) => b.pts,
    }
}

impl Live {
    pub fn start(target: Target, format: Format, kbps: u32) -> Live {
        let shared = Arc::new((
            Mutex::new(Shared {
                queue: VecDeque::new(),
                need_key: true,
                status: StreamStatus::Connecting,
                since: None,
                dropped: 0,
                sent: VecDeque::new(),
                stop: false,
                ended: None,
            }),
            Condvar::new(),
        ));
        let s = shared.clone();
        let thread = std::thread::Builder::new().name("stream".into()).spawn(move || run(&s, &target, &format, kbps)).ok();
        Live { shared, thread: Mutex::new(thread) }
    }

    pub fn video(&self, p: &Picture) {
        self.push(Packet::Video(p.clone()));
    }

    pub fn audio(&self, b: &Block) {
        self.push(Packet::Audio(b.clone()));
    }

    fn push(&self, p: Packet) {
        let mut s = self.shared.0.hold();
        if s.status != StreamStatus::Live {
            return;
        }
        let video = matches!(p, Packet::Video(_));
        if s.need_key {
            if !matches!(&p, Packet::Video(v) if v.sample.key) {
                s.dropped += (video && s.since.is_some_and(|t| t.elapsed() > Duration::from_secs(3))) as u64;
                return;
            }
            s.need_key = false;
        } else if s.queue.front().is_some_and(|f| pts(&p) - pts(f) > MAX_LATE) {
            let lost = s.queue.iter().filter(|p| matches!(p, Packet::Video(_))).count() as u64;
            s.queue.clear();
            s.need_key = true;
            s.dropped += lost + video as u64;
            return;
        }
        s.queue.push_back(p);
        self.shared.1.notify_one();
    }

    pub fn status(&self, out: &mut Stream) {
        let mut s = self.shared.0.hold();
        while s.sent.front().is_some_and(|x| x.0.elapsed() > Duration::from_secs(3)) {
            s.sent.pop_front();
        }
        let bytes: usize = s.sent.iter().map(|x| x.1).sum();
        let span = s.sent.front().map_or(1.0, |x| x.0.elapsed().as_secs_f64().max(1.0));
        *out = Stream { status: s.status, since: s.since, kbps: (bytes as f64 * 8.0 / 1000.0 / span) as u32, dropped: s.dropped };
    }

    /// Raison de l'arrêt définitif, s'il y en a une.
    pub fn ended(&self) -> Option<String> {
        self.shared.0.hold().ended.clone()
    }

    pub fn stop(&self) {
        self.shared.0.hold().stop = true;
        self.shared.1.notify_all();
        let thread = self.thread.hold().take();
        // Un serveur muet ne doit pas bloquer le moteur : le fil finit seul s'il tarde.
        if let Some(t) = thread {
            let limit = Instant::now() + Duration::from_secs(2);
            while !t.is_finished() && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

enum Stop {
    /// L'utilisateur a arrêté.
    Asked,
    /// Inutile de réessayer.
    Refused(String),
    Cut(String),
}

fn run(shared: &(Mutex<Shared>, Condvar), target: &Target, format: &Format, kbps: u32) {
    let mut failing = Instant::now();
    let mut ever = false;
    let mut pause = 1;
    for turn in 0.. {
        let url = &target.urls[turn % target.urls.len()];
        let r = publish(shared, url, &target.key, format, kbps);
        let mut s = shared.0.hold();
        let was_live = s.status == StreamStatus::Live;
        s.queue.clear();
        s.need_key = true;
        if was_live {
            (ever, failing, pause) = (true, Instant::now(), 1);
        }
        let why = match r {
            Stop::Asked => return,
            Stop::Refused(e) => {
                s.ended = Some(e);
                return;
            }
            Stop::Cut(e) => e,
        };
        // Jamais connecté : mieux vaut le dire vite que faire attendre deux minutes.
        let patience = if ever { GIVE_UP } else { Duration::from_secs(15) };
        if failing.elapsed() > patience || (!ever && turn + 1 >= 3 * target.urls.len()) {
            s.ended = Some(if ever { format!("la connexion n'est pas revenue ({why})") } else { format!("{why}. Vérifiez la clé de stream et la connexion") });
            return;
        }
        s.status = if ever { StreamStatus::Reconnecting } else { StreamStatus::Connecting };
        let end = Instant::now() + Duration::from_secs(pause);
        pause = (pause * 2).min(10);
        while !s.stop && Instant::now() < end {
            s = shared.1.wait_timeout(s, Duration::from_millis(200)).unwrap().0;
        }
        if s.stop {
            return;
        }
    }
}

trait Wire: Read + Write {}
impl<T: Read + Write> Wire for T {}

fn connect(a: &Address) -> Result<(Box<dyn Wire>, TcpStream), String> {
    let e = |e: &dyn std::fmt::Display| format!("le serveur {} ne répond pas ({e})", a.host);
    let mut last = String::from("adresse inconnue");
    for ip in (a.host.as_str(), a.port).to_socket_addrs().map_err(|x| e(&x))? {
        match TcpStream::connect_timeout(&ip, Duration::from_secs(5)) {
            Ok(t) => {
                let _ = t.set_nodelay(true);
                let _ = t.set_write_timeout(Some(Duration::from_secs(8)));
                let _ = t.set_read_timeout(Some(Duration::from_secs(8)));
                let raw = t.try_clone().map_err(|x| e(&x))?;
                if !a.tls {
                    return Ok((Box::new(t), raw));
                }
                let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
                // L'échange de clés post-quantique manque à « ring » ; Twitch et YouTube ne le demandent pas.
                #[allow(deprecated)]
                let provider = Arc::new(rustls::crypto::ring::default_provider());
                let c = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(|x| e(&x))?;
                let c = c.with_root_certificates(roots).with_no_client_auth();
                let name = a.host.clone().try_into().map_err(|x: rustls::pki_types::InvalidDnsNameError| e(&x))?;
                let conn = rustls::ClientConnection::new(Arc::new(c), name).map_err(|x| e(&x))?;
                return Ok((Box::new(rustls::StreamOwned::new(conn, t)), raw));
            }
            Err(x) => last = x.to_string(),
        }
    }
    Err(e(&last))
}

fn publish(shared: &(Mutex<Shared>, Condvar), url: &str, key: &str, format: &Format, kbps: u32) -> Stop {
    let a = match Address::parse(url) {
        Ok(a) => a,
        Err(e) => return Stop::Refused(e),
    };
    let (mut wire, raw) = match connect(&a) {
        Ok(w) => w,
        Err(e) => return Stop::Cut(e),
    };
    match talk(shared, wire.as_mut(), &raw, &a, key, format, kbps) {
        Ok(()) => Stop::Asked,
        Err(s) => s,
    }
}

fn cut(e: impl std::fmt::Display) -> Stop {
    Stop::Cut(format!("connexion coupée ({e})"))
}

fn proto(e: impl std::fmt::Debug) -> Stop {
    Stop::Cut(format!("réponse inattendue du serveur ({e:?})"))
}

#[allow(clippy::too_many_arguments)]
fn talk(shared: &(Mutex<Shared>, Condvar), w: &mut dyn Wire, raw: &TcpStream, a: &Address, key: &str, f: &Format, kbps: u32) -> Result<(), Stop> {
    let stopped = || shared.0.hold().stop;
    let mut buf = [0u8; 8192];
    let mut hs = Handshake::new(PeerType::Client);
    w.write_all(&hs.generate_outbound_p0_and_p1().map_err(proto)?).map_err(cut)?;
    w.flush().map_err(cut)?;
    let mut rest = loop {
        let n = w.read(&mut buf).map_err(cut)?;
        if n == 0 {
            return Err(cut("fermée par le serveur"));
        }
        match hs.process_bytes(&buf[..n]).map_err(proto)? {
            HandshakeProcessResult::InProgress { response_bytes } => w.write_all(&response_bytes).map_err(cut)?,
            HandshakeProcessResult::Completed { response_bytes, remaining_bytes } => {
                w.write_all(&response_bytes).map_err(cut)?;
                break remaining_bytes;
            }
        }
        w.flush().map_err(cut)?;
    };

    let mut c = ClientSessionConfig::new();
    c.flash_version = "FMLE/3.0 (compatible; Sillage)".into();
    c.tc_url = Some(format!("{}://{}/{}", if a.tls { "rtmps" } else { "rtmp" }, a.host, a.app));
    let (mut session, first) = ClientSession::new(c).map_err(proto)?;
    let send = |w: &mut dyn Wire, r: Outcome| -> Result<Option<Event>, Stop> {
        match r {
            Outcome::OutboundResponse(p) => w.write_all(&p.bytes).map_err(cut).map(|_| None),
            Outcome::RaisedEvent(e) => Ok(Some(e)),
            Outcome::UnhandleableMessageReceived(_) => Ok(None),
        }
    };
    for r in first {
        send(w, r)?;
    }
    let r = session.request_connection(a.app.split('?').next().unwrap_or_default().to_string()).map_err(proto)?;
    send(w, r)?;
    w.flush().map_err(cut)?;

    // Échanges jusqu'à l'autorisation de publier.
    let mut accepted = false;
    while !accepted {
        if stopped() {
            return Ok(());
        }
        if rest.is_empty() {
            let n = w.read(&mut buf).map_err(cut)?;
            if n == 0 {
                return Err(cut("fermée par le serveur"));
            }
            rest = buf[..n].to_vec();
        }
        for r in session.handle_input(&std::mem::take(&mut rest)).map_err(proto)? {
            match send(w, r)? {
                Some(Event::ConnectionRequestAccepted) => {
                    let r = session.request_publishing(key.to_string(), PublishRequestType::Live).map_err(proto)?;
                    send(w, r)?;
                }
                Some(Event::ConnectionRequestRejected { description }) => return Err(Stop::Refused(format!("le serveur refuse la connexion ({description})"))),
                Some(Event::PublishRequestAccepted) => accepted = true,
                Some(Event::UnhandleableOnStatusCode { code }) if !code.ends_with("Start") => {
                    return Err(Stop::Refused(format!("le serveur refuse le stream ({code}). Vérifiez la clé")));
                }
                _ => {}
            }
        }
        w.flush().map_err(cut)?;
    }

    let mut meta = StreamMetadata::new();
    meta.video_width = Some(f.width);
    meta.video_height = Some(f.height);
    meta.video_frame_rate = Some(f.fps as f32);
    meta.video_bitrate_kbps = Some(kbps);
    meta.video_codec_id = Some(match f.codec {
        Codec::H264 => 7,
        c => u32::from_be_bytes(*fourcc(c)),
    });
    meta.audio_codec_id = Some(10);
    meta.audio_bitrate_kbps = Some(192);
    meta.audio_sample_rate = Some(48_000);
    meta.audio_channels = Some(2);
    meta.audio_is_stereo = Some(true);
    meta.encoder = Some("Sillage".into());
    let r = session.publish_metadata(&meta).map_err(proto)?;
    send(w, r)?;
    let asc = f.audio.first().map(|a| a.1.clone()).unwrap_or_default();
    let r = session.publish_audio_data(Bytes::from([&[0xAF, 0], &asc[..]].concat()), RtmpTimestamp::new(0), false).map_err(proto)?;
    send(w, r)?;
    w.flush().map_err(cut)?;
    {
        let mut s = shared.0.hold();
        s.status = StreamStatus::Live;
        s.since.get_or_insert_with(Instant::now);
    }

    // On lit sans attendre : le serveur parle peu, mais ses demandes doivent recevoir une réponse.
    let _ = raw.set_read_timeout(Some(Duration::from_millis(1)));
    let mut start: Option<i64> = None;
    let mut headers: Vec<Vec<u8>> = vec![];
    let mut checked = Instant::now();
    loop {
        let next = {
            let mut s = shared.0.hold();
            if s.stop {
                break;
            }
            if s.queue.is_empty() {
                s = shared.1.wait_timeout(s, Duration::from_millis(100)).unwrap().0;
            }
            s.queue.pop_front()
        };
        let mut sent = 0;
        if let Some(p) = next {
            let zero = *start.get_or_insert(pts(&p));
            let ms = (pts(&p) - zero) / 1_000_000;
            let out = match &p {
                _ if ms < 0 => vec![],
                Packet::Video(v) => {
                    let mut out = vec![];
                    if v.sample.key && !v.sample.headers.is_empty() && v.sample.headers != headers {
                        headers = v.sample.headers.clone();
                        out.push(video_tag(f.codec, true, true, &codec_config(f.codec, &headers)[8..]));
                    }
                    out.push(video_tag(f.codec, v.sample.key, false, &v.sample.data));
                    out
                }
                Packet::Audio(b) => vec![[&[0xAF, 1], &b.data[..]].concat()],
            };
            for data in out {
                sent += data.len();
                let t = RtmpTimestamp::new(ms as u32);
                let data = Bytes::from(data);
                let r = if matches!(p, Packet::Video(_)) { session.publish_video_data(data, t, false) } else { session.publish_audio_data(data, t, false) };
                send(w, r.map_err(proto)?)?;
            }
            w.flush().map_err(cut)?;
        }
        if sent > 0 {
            shared.0.hold().sent.push_back((Instant::now(), sent));
        }
        if checked.elapsed() > Duration::from_millis(500) {
            checked = Instant::now();
            match w.read(&mut buf) {
                Ok(0) => return Err(cut("fermée par le serveur")),
                Ok(n) => {
                    for r in session.handle_input(&buf[..n]).map_err(proto)? {
                        send(w, r)?;
                    }
                    w.flush().map_err(cut)?;
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => return Err(cut(e)),
            }
        }
    }
    for r in session.stop_publishing().map_err(proto)? {
        send(w, r)?;
    }
    let _ = w.flush();
    Ok(())
}

fn fourcc(c: Codec) -> &'static [u8; 4] {
    match c {
        Codec::H264 => b"avc1",
        Codec::Hevc => b"hvc1",
        Codec::Av1 => b"av01",
    }
}

fn video_tag(c: Codec, key: bool, config: bool, data: &[u8]) -> Vec<u8> {
    let kind = if key { 0x10 } else { 0x20 };
    let mut v = match c {
        // type d'image + 7 (H.264), en-têtes ou images, décalage nul
        Codec::H264 => vec![kind | 7, !config as u8, 0, 0, 0],
        c => {
            // Enhanced RTMP : 0 = en-têtes, 1 = images, 3 = images sans décalage
            let packet = if config { 0 } else if c == Codec::Hevc { 3 } else { 1 };
            [&[0x80 | kind | packet], &fourcc(c)[..]].concat()
        }
    };
    v.extend_from_slice(data);
    v
}

/// Débit d'envoi, en kbit/s, vers le serveur de mesure public de Cloudflare. Dure 8 secondes au plus.
pub fn measure_upload() -> Result<u32, String> {
    measure(&Address { tls: true, host: "speed.cloudflare.com".into(), port: 443, app: "__up".into() }, Duration::from_secs(8))
}

fn measure(a: &Address, long: Duration) -> Result<u32, String> {
    const MAX: usize = 400_000_000;
    let (mut w, _raw) = connect(a)?;
    let lost = |e: std::io::Error| format!("la mesure s'est interrompue ({e})");
    let head = format!(
        "POST /{}?bytes={MAX} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/octet-stream\r\nContent-Length: {MAX}\r\nConnection: close\r\n\r\n",
        a.app, a.host
    );
    w.write_all(head.as_bytes()).map_err(lost)?;
    let piece = vec![0u8; 64 << 10];
    let start = Instant::now();
    // La première seconde remplit les tampons du système et lance la connexion : elle ne compte pas.
    let mut from: Option<(Instant, usize)> = None;
    let mut sent = 0;
    while sent < MAX && start.elapsed() < long {
        w.write_all(&piece).map_err(lost)?;
        sent += piece.len();
        if from.is_none() && start.elapsed() > Duration::from_secs(1) {
            from = Some((Instant::now(), sent));
        }
    }
    let (t, before) = from.unwrap_or((start, 0));
    Ok(((sent - before) as f64 * 8.0 / 1000.0 / t.elapsed().as_secs_f64().max(0.001)) as u32)
}

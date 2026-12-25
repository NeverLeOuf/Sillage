//! Linux : partage d'écran du bureau (portail + PipeWire) -> GStreamer -> puce vidéo AMD (VA-API).
//! Les images restent sur la carte graphique tant que le bureau les fournit en DMA-BUF.

use crate::bench::{parse_csv, Fps};
use crate::bits::Codec;
use crate::common::{ask, quality_name, save_results, settings, Options, Quality};
use crate::ui::{wait_button, Wait};
use crate::{home, log, say};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Res<T> = Result<T, String>;

const INSTALL_MANGOHUD: &str = "MangoHud n'est pas installé. Il se trouve dans votre gestionnaire de paquets sous le nom « mangohud ».";
const PASS: u64 = if cfg!(debug_assertions) { 3 } else { 40 };
const PASS_OTHER: u64 = 2 * PASS;
pub const RIVALS: [&str; 2] = ["OBS", "GPU Screen Recorder"];

// ---------------------------------------------------------------- Partage d'écran

/// Un seul moteur pour tout le programme : la connexion D-Bus est partagée et en dépend.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        let mut b = tokio::runtime::Builder::new_multi_thread();
        b.worker_threads(1).enable_all().build().expect("moteur asynchrone")
    })
}

struct Portal {
    session: Session<Screencast>,
    fd: OwnedFd,
    node: u32,
}

impl Portal {
    /// Demande l'écran au bureau. Le choix est retenu : la fenêtre ne s'affiche que la première fois.
    fn open() -> Res<Portal> {
        let rt = runtime();
        let memo = home().join("ecran-choisi.txt");
        let token = fs::read_to_string(&memo).ok();
        let (session, fd, node, new) = rt
            .block_on(async {
                let p = Screencast::new().await?;
                let session = p.create_session(Default::default()).await?;
                let cursors = p.available_cursor_modes().await.unwrap_or_default();
                let cursor = if cursors.contains(CursorMode::EMBEDDED) { CursorMode::EMBEDDED } else { CursorMode::HIDDEN };
                let o = SelectSourcesOptions::default()
                    .set_cursor_mode(cursor)
                    .set_sources(SourceType::from(SourceType::MONITOR))
                    .set_multiple(false)
                    .set_persist_mode(PersistMode::ExplicitlyRevoked)
                    .set_restore_token(token.as_deref().map(str::trim));
                p.select_sources(&session, o).await?.response()?;
                let r = p.start(&session, None, Default::default()).await?.response()?;
                let node = r.streams().first().map(|s| s.pipe_wire_node_id());
                let fd = p.open_pipe_wire_remote(&session, Default::default()).await?;
                Ok::<_, ashpd::Error>((session, fd, node, r.restore_token().map(String::from)))
            })
            .map_err(|e| format!("partage d'écran refusé ou indisponible : {e}"))?;
        if let Some(t) = new {
            let _ = fs::write(memo, t);
        }
        Ok(Portal { session, fd, node: node.ok_or("aucun écran choisi")? })
    }
}

impl Drop for Portal {
    fn drop(&mut self) {
        let _ = runtime().block_on(self.session.close());
    }
}

// ---------------------------------------------------------------- Carte graphique

fn read(p: impl AsRef<Path>) -> String {
    fs::read_to_string(p).unwrap_or_default().trim().to_string()
}

/// Programme GStreamer : celui de l'AppImage s'il existe, sinon celui du système.
/// Les réglages ne valent que pour lui, pour ne pas perturber les autres programmes lancés.
fn gst(tool: &str) -> Command {
    let Some(dir) = std::env::var_os("APPDIR").map(|d| PathBuf::from(d).join("usr")).filter(|d| d.join("bin").join(tool).exists()) else {
        return Command::new(tool);
    };
    let mut c = Command::new(dir.join("bin").join(tool));
    c.env("LD_LIBRARY_PATH", dir.join("lib"))
        .env("GST_PLUGIN_SYSTEM_PATH_1_0", dir.join("lib/gstreamer-1.0"))
        .env("GST_PLUGIN_SCANNER_1_0", dir.join("libexec/gst-plugin-scanner"))
        .env("GST_REGISTRY_1_0", home().join("gstreamer-registre.bin"))
        .env_remove("GST_PLUGIN_PATH")
        .env_remove("GST_PLUGIN_PATH_1_0");
    c
}

fn inspect(element: &str) -> Option<String> {
    let o = gst("gst-inspect-1.0").args(["--no-colors", element]).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Essais sans carte AMD (tests/linux.sh), absents de la version livrée.
fn faux() -> bool {
    cfg!(debug_assertions) && std::env::var_os("FAUSSE_CARTE").is_some()
}

struct Gpu {
    /// Exemple : renderD128
    node: String,
}

impl Gpu {
    /// Le 7800X3D contient aussi une petite carte AMD : on prend celle qui a le plus de mémoire.
    fn find() -> Res<Gpu> {
        if faux() {
            return Ok(Gpu { node: "faux".into() });
        }
        let mut all: Vec<(u64, String)> = fs::read_dir("/sys/class/drm")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("renderD"))
            .filter(|n| read(format!("/sys/class/drm/{n}/device/vendor")) == "0x1002")
            .map(|n| (read(format!("/sys/class/drm/{n}/device/mem_info_vram_total")).parse().unwrap_or(0), n))
            .collect();
        all.sort();
        let (vram, node) = all.pop().ok_or("aucune carte AMD trouvée")?;
        log!("Carte : AMD {} ({} Go), {node}", read(format!("/sys/class/drm/{node}/device/device")), (vram + (1 << 29)) >> 30);
        Ok(Gpu { node })
    }

    /// GStreamer nomme la première carte « vaXXX » et les suivantes « varenderD129XXX ».
    fn element(&self, kind: &str) -> Option<(String, String)> {
        if faux() {
            let e = match kind { "postproc" => "videoconvert", "h264enc" => "x264enc", "av1enc" => "svtav1enc", _ => return None };
            return inspect(e).map(|i| (e.to_string(), i));
        }
        let own = format!("va{}{kind}", self.node);
        if let Some(i) = inspect(&own) {
            return Some((own, i));
        }
        let first = format!("va{kind}");
        // Sans ce contrôle, on pourrait encoder sur la mauvaise carte.
        inspect(&first).filter(|i| i.contains(&format!("/dev/dri/{}\"", self.node))).map(|i| (first, i))
    }
}

// ---------------------------------------------------------------- Enregistrement

struct Recorder {
    child: Child,
    path: PathBuf,
    logs: PathBuf,
    started: Instant,
    cpu0: f64,
    fps: u32,
    _portal: Portal,
}

#[derive(Debug, Default, PartialEq)]
pub struct Mp4Info {
    pub frames: u32,
    pub seconds: f64,
}

fn encoder(o: &Options, enc: &str, help: &str) -> String {
    let qp = o.quality.qp();
    let gop = o.fps * 2;
    let speed = if o.quality == Quality::Low { 7 } else { 4 };
    let wanted = match o.codec {
        Codec::Av1 => vec![("rate-control", "cqp".into()), ("qp", (qp * 4).to_string())],
        _ => vec![("rate-control", "cqp".into()), ("qpi", qp.to_string()), ("qpp", qp.to_string()), ("b-frames", "0".into())],
    };
    let common = [("key-int-max", gop.to_string()), ("target-usage", speed.to_string())];
    let mut s = enc.to_string();
    for (k, v) in wanted.into_iter().chain(common) {
        // Les options changent selon la version de GStreamer.
        if help.lines().any(|l| l.trim_start().split_whitespace().next() == Some(k)) {
            s += &format!(" {k}={v}");
        }
    }
    s
}

fn pipeline(o: &Options, gpu: &Gpu, fd: i32, node: u32, path: &Path, dmabuf: bool) -> Res<Vec<String>> {
    let kind = match o.codec {
        Codec::H264 => "h264enc",
        Codec::Hevc => "h265enc",
        Codec::Av1 => "av1enc",
    };
    let missing = |what: &str| format!("{what} ne répond pas sur cette carte. Vérifiez que « mesa » et « libva » sont installés et à jour.");
    inspect("pipewiresrc").ok_or("PipeWire manque ou est trop ancien : il faut la version 1.4 ou plus récente")?;
    let (post, _) = gpu.element("postproc").ok_or_else(|| missing("Le convertisseur vidéo"))?;
    let (enc, help) = gpu.element(kind).ok_or_else(|| missing(&format!("L'encodeur {}", o.codec.name())))?;
    let parse = match o.codec {
        Codec::H264 => "h264parse",
        Codec::Hevc => "h265parse",
        Codec::Av1 => "av1parse",
    };
    let fps = o.fps;
    let input = if dmabuf { "video/x-raw(memory:DMABuf)" } else { "video/x-raw" };
    let surface = if post == "videoconvert" { "video/x-raw,format=I420" } else { "video/x-raw(memory:VAMemory),format=NV12,colorimetry=bt709" };
    // Le bureau est prié de ne pas envoyer 360 images/s. Il refuse une limite plus haute que la fréquence de
    // l'écran : dans ce cas, le deuxième choix prend tout ce que l'écran donne. Ensuite videorate donne un rythme constant
    // AVANT la conversion : on ne convertit que les images gardées.
    let text = format!(
        "pipewiresrc fd={fd} path={node} do-timestamp=true ! {input},max-framerate={fps}/1;{input} ! \
         videorate skip-to-first=true ! {input},framerate={fps}/1 ! {post} ! {surface} ! \
         queue max-size-buffers=4 max-size-time=0 max-size-bytes=0 ! {} ! {parse} ! \
         queue max-size-buffers=0 max-size-time=5000000000 max-size-bytes=0 ! mp4mux ! filesink buffer-mode=2",
        encoder(o, &enc, &help)
    );
    let mut v: Vec<String> = text.split_whitespace().map(String::from).collect();
    v.push(format!("location={}", path.display()));
    Ok(v)
}

/// Temps processeur consommé par un programme, en secondes.
fn cpu_of(pid: u32) -> f64 {
    let s = read(format!("/proc/{pid}/stat"));
    let f: Vec<f64> = s.rsplit(')').next().unwrap_or("").split_whitespace().map(|x| x.parse().unwrap_or(0.0)).collect();
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    (f.get(11).unwrap_or(&0.0) + f.get(12).unwrap_or(&0.0)) / hz
}

fn log_tail(p: &Path) -> String {
    let t = read(p);
    let mut l: Vec<&str> = t.lines().filter(|l| l.contains("ERROR") || l.contains("rror:") || l.contains("WARNING") || l.contains("not-negotiated")).take(4).collect();
    if l.is_empty() {
        l = t.lines().rev().take(3).collect();
    }
    l.join("\n    ")
}

/// Images par seconde que le bureau accepte d'envoyer, d'après le journal de GStreamer.
pub fn screen_limit(log: &str) -> Option<f64> {
    let line = log.lines().filter(|l| l.contains("pipewiresrc0.GstPad:src: caps")).last()?;
    let (n, d) = line.split("max-framerate=(fraction)").nth(1)?.split([',', ' ']).next()?.split_once('/')?;
    Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?).filter(|v| *v > 0.0)
}

impl Recorder {
    fn start(o: &Options, gpu: &Gpu, label: &str) -> Res<Recorder> {
        match Self::start_with(o, gpu, label, true) {
            Err(e) if e.starts_with("GStreamer s'est arrêté") || e.starts_with("aucune image") => {
                log!("  image non partagée par la carte graphique, essai en passant par le processeur\n    {e}");
                Self::start_with(o, gpu, label, false)
            }
            r => r,
        }
    }

    fn start_with(o: &Options, gpu: &Gpu, label: &str, dmabuf: bool) -> Res<Recorder> {
        let dir = videos();
        let _ = fs::create_dir_all(&dir);
        let t = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let path = dir.join(format!("{label}-{}-{}-{t}.mp4", o.codec.name(), quality_name(o.quality)));
        let portal = Portal::open()?;
        // dup() rend le descripteur transmissible à GStreamer.
        let fd = unsafe { libc::dup(portal.fd.as_raw_fd()) };
        let args = pipeline(o, gpu, fd, portal.node, &path, dmabuf);
        let logs = home().join("gstreamer.txt");
        let spawned = args.and_then(|args| {
            let out = fs::File::create(&logs).map_err(|e| e.to_string())?;
            let err = out.try_clone().map_err(|e| e.to_string())?;
            let mut c = gst("gst-launch-1.0");
            unsafe {
                use std::os::unix::process::CommandExt;
                // Si Sillage plante, GStreamer reçoit l'ordre de terminer le fichier.
                c.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGINT);
                    Ok(())
                });
            }
            c
                .args(["-e", "-v", "--no-position", "--no-fault"])
                .args(&args)
                .env("LC_ALL", "C")
                .stdin(Stdio::null())
                .stdout(out)
                .stderr(err)
                .spawn()
                .map_err(|_| "GStreamer n'est pas installé : utilisez l'AppImage, qui le contient".to_string())
        });
        unsafe { libc::close(fd) };
        let mut child = spawned?;
        // Attend que la vidéo commence vraiment à s'écrire.
        let limit = Instant::now() + Duration::from_secs(8);
        loop {
            if child.try_wait().ok().flatten().is_some() {
                let _ = fs::remove_file(&path);
                return Err(format!("GStreamer s'est arrêté :\n    {}", log_tail(&logs)));
            }
            if fs::metadata(&path).is_ok_and(|m| m.len() > 1000) {
                break;
            }
            if Instant::now() > limit {
                let _ = child.kill();
                let _ = child.wait();
                let _ = fs::remove_file(&path);
                return Err(format!("aucune image reçue en 8 secondes :\n    {}", log_tail(&logs)));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let cpu0 = cpu_of(child.id());
        Ok(Recorder { child, path, logs, started: Instant::now(), cpu0, fps: o.fps, _portal: portal })
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Termine le fichier proprement et affiche le bilan.
    fn finish(mut self) -> Res<()> {
        let cpu = (cpu_of(self.child.id()) - self.cpu0) / self.started.elapsed().as_secs_f64() * 100.0;
        if !self.alive() {
            return Err(format!("l'enregistrement s'est arrêté tout seul :\n    {}", log_tail(&self.logs)));
        }
        unsafe { libc::kill(self.child.id() as i32, libc::SIGINT) };
        let limit = Instant::now() + Duration::from_secs(10);
        while self.alive() {
            if Instant::now() > limit {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return Err("le fichier vidéo n'a pas pu être terminé".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let info = mp4_info(&self.path)?;
        let text = read(&self.logs);
        let direct = text.lines().any(|l| l.contains("pipewiresrc") && l.contains("memory:DMABuf"));
        let bytes = fs::metadata(&self.path).map_or(0, |m| m.len());
        log!(
            "  {}, {} images en {:.1} s ({:.1} par seconde) ; {:.1} Mbit/s ; processeur : {:.1} % d'un cœur ; image {}",
            size_of(&text).unwrap_or_else(|| "taille inconnue".into()),
            info.frames, info.seconds, info.frames as f64 / info.seconds.max(0.001),
            bytes as f64 * 8.0 / 1e6 / info.seconds.max(0.001), cpu,
            if direct { "restée sur la carte graphique" } else { "copiée par le processeur (plus lent)" }
        );
        if let Some(hz) = screen_limit(&text).filter(|hz| hz + 1.0 < self.fps as f64) {
            log!(
                "  Attention : l'écran choisi est réglé sur {hz:.0} Hz, donc la vidéo à {} images/s contient des images répétées.\n  \
                 Choisissez l'écran du jeu, ou changez sa fréquence dans les réglages d'affichage du bureau.",
                self.fps
            );
        }
        Ok(())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if self.alive() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn size_of(log: &str) -> Option<String> {
    let l = log.lines().find(|l| l.contains("pipewiresrc") && l.contains("width=(int)"))?;
    let n = |k: &str| l.split(k).nth(1).map(|r| r.chars().take_while(char::is_ascii_digit).collect::<String>());
    Some(format!("{}x{}", n("width=(int)")?, n("height=(int)")?))
}

/// Compte les images d'un MP4 en lisant ses tables, sans outil extérieur.
pub fn mp4_info(p: &Path) -> Res<Mp4Info> {
    let mut f = fs::File::open(p).map_err(|e| e.to_string())?;
    let mut d = vec![];
    f.read_to_end(&mut d).map_err(|e| e.to_string())?;
    let mut info = Mp4Info::default();
    fn walk(d: &[u8], info: &mut Mp4Info) {
        let be = |i: usize| d.get(i..i + 4).map_or(0, |b| u32::from_be_bytes(b.try_into().unwrap()));
        let mut i = 0;
        while i + 8 <= d.len() {
            let (mut size, mut head) = (be(i) as usize, 8);
            if size == 1 {
                size = ((be(i + 8) as usize) << 32) | be(i + 12) as usize;
                head = 16;
            } else if size == 0 {
                size = d.len() - i;
            }
            if size < head || i + size > d.len() {
                return;
            }
            let body = &d[i + head..i + size];
            let b = |k: usize| body.get(k..k + 4).map_or(0, |b| u32::from_be_bytes(b.try_into().unwrap()));
            match &d[i + 4..i + 8] {
                b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => walk(body, info),
                b"stsz" => info.frames = b(8),
                b"mdhd" => {
                    let (scale, dur) = if body.first() == Some(&1) { (b(20), ((b(24) as u64) << 32) | b(28) as u64) } else { (b(12), b(16) as u64) };
                    info.seconds = dur as f64 / scale.max(1) as f64;
                }
                _ => {}
            }
            i += size;
        }
    }
    walk(&d, &mut info);
    if info.frames == 0 {
        return Err("la vidéo ne contient aucune image".into());
    }
    Ok(info)
}

// ---------------------------------------------------------------- Menu

fn sound(freq: u32, times: u32) {
    let p = std::env::temp_dir().join("sillage-bip.wav");
    let rate = 48_000u32;
    let mut pcm: Vec<u8> = vec![];
    for i in 0..rate / 5 * times {
        let on = i % (rate / 5) < rate / 8;
        let v = if on { (i as f32 * freq as f32 * std::f32::consts::TAU / rate as f32).sin() * 9000.0 } else { 0.0 };
        pcm.extend((v as i16).to_le_bytes());
    }
    let mut w = b"RIFF".to_vec();
    w.extend((36 + pcm.len() as u32).to_le_bytes());
    w.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    w.extend(rate.to_le_bytes());
    w.extend((rate * 2).to_le_bytes());
    w.extend(b"\x02\0\x10\0data");
    w.extend((pcm.len() as u32).to_le_bytes());
    w.extend(pcm);
    if fs::write(&p, w).is_ok() {
        // En arrière-plan et limité dans le temps : sans sortie audio, pw-play attend pour toujours.
        std::thread::spawn(move || {
            if let Ok(mut c) = Command::new("pw-play").arg(&p).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                std::thread::sleep(Duration::from_secs(3));
                let _ = c.kill();
                let _ = c.wait();
            }
        });
    }
}

/// Dossier « Vidéos » de l'utilisateur, sous-dossier Sillage.
pub fn videos() -> PathBuf {
    let out = Command::new("xdg-user-dir").arg("VIDEOS").output().ok();
    let dir = out.map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim())).filter(|d| d.is_dir());
    dir.unwrap_or_else(home).join("Sillage")
}

pub fn diagnostic(o: &Options) -> Res<()> {
    log!("\n=== Test du PC (Linux) ===");
    let os = read("/etc/os-release");
    let name = os.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).unwrap_or("?").trim_matches('"').to_string();
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| "?".into());
    log!("Système : {name}, noyau {}, bureau {} ({})", read("/proc/sys/kernel/osrelease"), env("XDG_CURRENT_DESKTOP"), env("XDG_SESSION_TYPE"));
    log!("Sillage {}{}", env!("CARGO_PKG_VERSION"), if std::env::var_os("APPIMAGE").is_some() { " (AppImage)" } else { "" });
    if let Ok(p) = Command::new("pacman").args(["-Q", "mesa", "libva", "pipewire", "mangohud", "xdg-desktop-portal"]).output() {
        log!("Versions : {}", String::from_utf8_lossy(&p.stdout).trim().replace('\n', ", "));
    }
    let gpu = Gpu::find()?;
    say!("Une fenêtre va vous demander quel écran partager : choisissez celui du jeu.");
    say!("Bougez ensuite une fenêtre pendant le test : 4 secondes par essai.");
    let mut ok = 0;
    for codec in Codec::ALL {
        for fps in [60, 120] {
            log!("{} à {fps} images/s", codec.name());
            let t = Options { codec, fps, ..*o };
            let r = Recorder::start(&t, &gpu, &format!("test{fps}")).and_then(|r| {
                std::thread::sleep(Duration::from_secs(4));
                r.finish()
            });
            match r {
                Ok(()) => ok += 1,
                Err(e) => log!("  ÉCHEC : {e}"),
            }
        }
    }
    log!("{ok} tests réussis sur 6.");
    Ok(())
}

pub fn free_record(o: &Options) -> Res<()> {
    log!("\n=== Enregistrement : {} ===", o.describe());
    let gpu = Gpu::find()?;
    let mut r = Recorder::start(o, &gpu, "jeu")?;
    let name = r.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    sound(900, 1);
    let how = wait_button("Ça enregistre. Jouez, puis revenez ici pour arrêter.", "Arrêter l'enregistrement", true, || r.alive());
    if how == Wait::Stopped {
        sound(300, 3);
    }
    r.finish()?;
    log!("  fichier : Sillage/{name}, dans votre dossier Vidéos");
    Ok(())
}

/// Demande à MangoHud, déjà présent dans le jeu, de démarrer ou d'arrêter son relevé.
fn mangohud(command: &str) -> Res<()> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixStream};
    let a = SocketAddr::from_abstract_name("sillage").map_err(|e| e.to_string())?;
    let mut s = UnixStream::connect_addr(&a).map_err(|_| "le jeu ne répond pas : a-t-il été lancé avec la ligne à coller dans Steam ?")?;
    s.write_all(command.as_bytes()).map_err(|e| e.to_string())?;
    // MangoHud lit la commande à l'image suivante : il ne faut pas raccrocher trop tôt.
    std::thread::sleep(Duration::from_millis(500));
    Ok(())
}

fn csv_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "csv") && !p.to_string_lossy().ends_with("_summary.csv"))
        .collect()
}

/// Renvoie le nom du jeu et ses FPS.
fn measure_pass(dir: &Path, secs: u64) -> Res<(String, Fps)> {
    for f in csv_files(dir) {
        let _ = fs::remove_file(f);
    }
    mangohud(":logging=1;")?;
    std::thread::sleep(Duration::from_secs(secs));
    mangohud(":logging=0;")?;
    std::thread::sleep(Duration::from_millis(500));
    let file = csv_files(dir).pop().ok_or("MangoHud n'a rien enregistré")?;
    let stem = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    // « jeu_2026-12-25_20-15-00 »
    let game = stem.rsplitn(3, '_').last().unwrap_or("jeu").replace(',', " ");
    Ok((game, parse_csv(&fs::read_to_string(&file).map_err(|e| e.to_string())?)?))
}

pub fn measure(o: &Options, other: Option<&str>) -> Res<()> {
    // Pas à côté du programme : un espace dans le chemin casserait la ligne à coller dans Steam.
    let dir = PathBuf::from(std::env::var("HOME").map_err(|_| "dossier personnel inconnu")?).join(".cache/sillage");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if Command::new("mangohud").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_err() {
        return Err(INSTALL_MANGOHUD.into());
    }
    let gpu = if other.is_none() { Some(Gpu::find()?) } else { None };
    log!("\n=== Mesure des FPS : {} ===", other.map_or_else(|| o.describe(), Into::into));
    say!("1. Dans Steam : clic droit sur le jeu > Propriétés > Options de lancement, collez cette ligne :\n");
    let line = format!("MANGOHUD=1 MANGOHUD_CONFIG=no_display,control=sillage,log_interval=0,output_folder={} %command%", dir.display());
    crate::ui::offer_copy(&line);
    say!("{line}\n");
    say!("   Rien ne s'affiche dans le jeu. Effacez la ligne quand vous avez fini.");
    say!("2. Lancez le jeu et choisissez une scène qui se répète (stand de tir, replay, benchmark).");
    if let Some(n) = other {
        say!("3. Lancez l'enregistrement avec {n} : même encodeur si possible, {} images/s.", o.fps);
    }
    let total = if other.is_some() { PASS_OTHER + 5 } else { 4 * (PASS + 6) };
    say!("Durée : environ {} minutes. Un bip annonce le début, trois bips la fin.", (total + 59) / 60);
    wait_button("Quand le jeu est prêt, démarrez puis retournez dedans dans les 10 secondes.", "Démarrer la mesure", false, || true);
    std::thread::sleep(Duration::from_secs(10));
    sound(900, 1);
    let mut lines: Vec<(&str, Fps)> = vec![];
    let mut game = String::new();
    if let Some(n) = other {
        let (g, f) = measure_pass(&dir, PASS_OTHER)?;
        game = g;
        lines.push((n, f));
    } else {
        // Alterner évite de confondre l'effet du programme avec la partie qui évolue.
        for i in 0..4 {
            let on = i % 2 == 1;
            let rec = match (on, &gpu) {
                (true, Some(g)) => Some(Recorder::start(o, g, "mesure")?),
                _ => None,
            };
            std::thread::sleep(Duration::from_secs(5));
            let r = measure_pass(&dir, PASS);
            if let Some(rec) = rec {
                rec.finish()?;
            }
            let (g, r) = r?;
            log!("  {} : {:.0} FPS, 1 % low {:.0}", if on { "avec Sillage  " } else { "sans capture  " }, r.avg, r.low1);
            game = g;
            lines.push((if on { "Sillage" } else { "Sans" }, r));
        }
    }
    sound(600, 3);
    save_results(&game, o, &lines)
}

pub fn main() {
    let mut o = Options::load();
    match std::env::args().nth(1).as_deref() {
        Some("test") => {
            if let Err(e) = diagnostic(&o) {
                log!("ÉCHEC : {e}");
            }
            return;
        }
        Some("son") => return sound_test(),
        Some("moteur") => return engine_script(std::env::args().skip(2)),
        Some("menu") => {}
        _ => match crate::ui::run() {
            Ok(()) => return,
            Err(e) => println!("La fenêtre ne s'ouvre pas ({e}), voici le menu."),
        },
    }
    loop {
        println!("\nSillage, version d’essai (sans le son) - {}", o.describe());
        println!("  1. Tester mon PC (à faire en premier, 30 secondes)");
        println!("  2. Enregistrer une partie");
        println!("  3. Mesurer la perte de FPS : sans capture / avec Sillage");
        println!("  4. Mesurer un autre logiciel : OBS ou GPU Screen Recorder");
        println!("  5. Changer les réglages");
        println!("  6. Quitter");
        let r = match ask("Votre choix : ").as_str() {
            "1" => diagnostic(&o),
            "2" => free_record(&o),
            "3" => measure(&o, None),
            "4" => match ask("1 = OBS, 2 = GPU Screen Recorder : ").as_str() {
                "1" => measure(&o, Some(RIVALS[0])),
                "2" => measure(&o, Some(RIVALS[1])),
                _ => Err("choix non reconnu".into()),
            },
            "5" => {
                settings(&mut o);
                Ok(())
            }
            "6" => return,
            _ => Ok(()),
        };
        if let Err(e) = r {
            log!("ÉCHEC : {e}");
        }
    }
}

/// Essai : écoute 5 secondes et affiche le niveau de chaque piste.
fn sound_test() {
    use crate::engine::linux::sound::Sound;
    let peaks = std::sync::Arc::new(std::sync::Mutex::new([(0f32, 0usize); 3]));
    let p = peaks.clone();
    let s = Sound::start(
        std::sync::Arc::new(move |t, _, pcm: &[f32]| {
            let mut p = p.lock().unwrap();
            let e = &mut p[t as usize];
            *e = (pcm.iter().fold(e.0, |m, v| m.max(v.abs())), e.1 + pcm.len() / 2);
        }),
        |e| println!("{e}"),
    );
    std::thread::sleep(Duration::from_secs(5));
    drop(s);
    println!("niveau maximal et échantillons reçus (jeu, micro, voix) : {:?}", peaks.lock().unwrap());
}

/// Pilote le moteur depuis le terminal, pour les essais :
/// `sillage moteur ecran enregistrer 5 clip arreter`. Un nombre fait attendre, en secondes.
fn engine_script(words: impl Iterator<Item = String>) {
    use crate::engine::{api::*, Engine};
    let e = Engine::start(|| {});
    let ready = || {
        std::thread::sleep(Duration::from_millis(150));
        while e.state().busy {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    for w in words {
        let mut set = e.state().settings;
        let c = match w.as_str() {
            "ecran" => Command::ChooseSource(SourceKind::Screen),
            "fenetre" => Command::ChooseSource(SourceKind::Window),
            "enregistrer" => Command::StartRecording,
            "arreter" => Command::StopRecording,
            "clips" => Command::SetReplay(true),
            "sans-clips" => Command::SetReplay(false),
            "clip" => Command::SaveClip,
            "stream" => Command::StartStream,
            "fin-stream" => Command::StopStream,
            w => {
                if let Ok(s) = w.parse::<f64>() {
                    std::thread::sleep(Duration::from_secs_f64(s));
                    let s = e.state();
                    println!("{:?}\n  {:?}\n  {:?}\n  {:?}\n  niveaux {:.2?}, alerte {:?}", s.source, s.recording, s.replay, s.stream, s.levels, s.alert);
                    continue;
                }
                match w.split_once('=') {
                    Some(("codec", v)) => set.codec = Codec::parse(v).unwrap_or(set.codec),
                    Some(("fps", v)) => set.fps = v.parse().unwrap_or(set.fps),
                    Some(("url", v)) => (set.service, set.stream_url) = (Service::Custom, v.into()),
                    Some(("cle", v)) => set.stream_key = v.into(),
                    Some(("clip", v)) => set.clip_seconds = v.parse().unwrap_or(set.clip_seconds),
                    _ => println!("mot inconnu : {w}"),
                }
                Command::SetSettings(set)
            }
        };
        println!("> {w}");
        e.send(c);
        ready();
    }
    e.quit();
    let s = e.state();
    println!("fin : enregistrement {:?}, clip {:?}, raccourci {:?}, alerte {:?}", s.last_recording, s.last_clip, s.clip_shortcut, s.alert);
}

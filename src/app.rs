//! Menu et enchaînement des tests.

use crate::bench::{parse_csv, Fps};
use crate::bits::Codec;
use crate::capture::{record, Job, Stats};
use crate::common::{ask, quality_name, save_results, settings, Options, Source};
use crate::{home, log};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::{w, HSTRING, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Console::SetConsoleOutputCP;
use windows::Win32::System::Diagnostics::Debug::Beep;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_CONTROL, MOD_NOREPEAT, VK_F9};
use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;

type Res<T> = Result<T, String>;

const PASS: u64 = 40;
const PASS_OBS: u64 = 80;

fn job(o: &Options, hwnd: isize, max: Option<u64>, label: &str) -> Job {
    let dir = home().join("videos");
    let _ = std::fs::create_dir_all(&dir);
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Job {
        source: o.source,
        hwnd,
        codec: o.codec,
        quality: o.quality,
        fps: o.fps,
        max: max.map(Duration::from_secs),
        path: dir.join(format!("{label}-{}-{}-{t}.mp4", o.codec.name(), quality_name(o.quality))),
    }
}

fn beep(times: u32, hz: u32) {
    for _ in 0..times {
        unsafe {
            let _ = Beep(hz, 120);
        }
    }
}

fn foreground() -> (isize, u32) {
    unsafe {
        let h = GetForegroundWindow();
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        (h.0 as isize, pid)
    }
}

fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return "inconnu".into() };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return "inconnu".into();
        }
        String::from_utf16_lossy(&buf[..n as usize]).rsplit('\\').next().unwrap_or("inconnu").to_string()
    }
}

/// Lance l'enregistrement sur son propre fil, avec WinRT initialisé.
fn start(job: Job, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<Res<Stats>> {
    std::thread::spawn(move || {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
        record(&job, &stop)
    })
}

fn wait_for(h: std::thread::JoinHandle<Res<Stats>>) -> Res<Stats> {
    h.join().map_err(|_| "arrêt inattendu de l'enregistrement".to_string())?
}

fn show(s: &Stats) {
    log!(
        "  {}x{}, {} images en {:.1} s, dont {} nouvelles et {} en retard ; {:.1} Mbit/s ; processeur : {:.1} % d'un cœur",
        s.width, s.height, s.frames, s.seconds, s.fresh, s.late, s.megabits, s.cpu_percent
    );
    if s.coded_height != s.height {
        log!("  image codée en {} lignes : {} lignes noires en bas chez certains lecteurs", s.coded_height, s.coded_height - s.height);
    }
}

/// Version d'Adrenalin : certaines versions ont des défauts connus avec la vidéo.
fn driver_version() -> Option<String> {
    let key = r"HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let out = Command::new("reg").args(["query", key, "/s", "/v", "RadeonSoftwareVersion"]).output().ok()?;
    parse_reg(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_reg(text: &str) -> Option<String> {
    text.lines().find_map(|l| l.split_once("REG_SZ")).map(|(_, v)| v.trim().to_string())
}

fn diagnostic(o: &Options) {
    log!("\n=== Test du PC ===");
    let v = Command::new("cmd").args(["/c", "ver"]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    log!("Windows : {}", v.unwrap_or_default());
    log!("Pilote AMD : {}", driver_version().unwrap_or_else(|| "version inconnue".into()));
    println!("Bougez la souris ou une fenêtre pendant le test : 4 secondes par encodeur.");
    let hwnd = foreground().0;
    let mut ok = 0;
    for codec in Codec::ALL {
        for fps in [60, 120] {
            let t = Options { codec, quality: o.quality, fps, source: Source::Screen };
            log!("{} à {fps} images/s", codec.name());
            match wait_for(start(job(&t, hwnd, Some(4), &format!("test{fps}")), Arc::default())) {
                Ok(s) => {
                    ok += 1;
                    show(&s)
                }
                Err(e) => log!("  ÉCHEC : {e}"),
            }
        }
    }
    log!("{ok} tests réussis sur 6.");
}

fn free_record(o: &Options) -> Res<()> {
    log!("\n=== Enregistrement : {} ===", o.describe());
    unsafe {
        RegisterHotKey(None, 1, MOD_CONTROL | MOD_NOREPEAT, VK_F9.0 as u32)
            .map_err(|_| "Ctrl+F9 est déjà pris par un autre logiciel".to_string())?;
    }
    println!("Retournez dans le jeu : début dans 8 secondes (un bip). Ctrl+F9 pour arrêter (deux bips).");
    std::thread::sleep(Duration::from_secs(8));
    let stop = Arc::new(AtomicBool::new(false));
    let job = job(o, foreground().0, None, "jeu");
    let name = job.path.file_name().unwrap_or_default().to_string_lossy().to_string();
    beep(1, 900);
    let h = start(job, stop.clone());
    while !h.is_finished() {
        unsafe {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                if m.message == WM_HOTKEY {
                    stop.store(true, SeqCst);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    unsafe {
        let _ = UnregisterHotKey(None, 1);
    }
    let s = wait_for(h)?;
    beep(2, 600);
    show(&s);
    log!("  fichier : videos\\{name}");
    Ok(())
}

fn presentmon() -> Res<PathBuf> {
    std::fs::read_dir(home())
        .ok()
        .and_then(|d| {
            d.flatten().map(|e| e.path()).find(|p| {
                let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
                n.starts_with("presentmon") && n.ends_with(".exe")
            })
        })
        .ok_or_else(|| {
            "PresentMon manque. Téléchargez « PresentMon-…-x64.exe » (version console) sur \
             https://github.com/GameTechDev/PresentMon/releases et mettez-le à côté de ce programme."
                .into()
        })
}

fn measure_pass(pm: &PathBuf, pid: u32, secs: u64) -> Res<Fps> {
    let csv = home().join("mesure.csv");
    let _ = std::fs::remove_file(&csv);
    // Le strict minimum de suivi, pour que la mesure ne pèse pas sur le jeu.
    let status = Command::new(pm)
        .args(["--process_id", &pid.to_string(), "--timed", &secs.to_string(), "--terminate_after_timed"])
        .args(["--stop_existing_session", "--no_console_stats"])
        .args(["--no_track_display", "--no_track_gpu", "--no_track_input"])
        .arg("--output_file")
        .arg(&csv)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("PresentMon ne démarre pas : {e}"))?;
    let text = std::fs::read_to_string(&csv).map_err(|_| {
        format!("PresentMon n'a rien mesuré. {}", String::from_utf8_lossy(&status.stderr).trim())
    })?;
    parse_csv(&text)
}

/// Logiciels à comparer : argument de lancement, nom affiché.
const RIVALS: [(&str, &str); 3] = [("obs", "OBS"), ("relive", "AMD ReLive"), ("gamebar", "Xbox Game Bar")];

fn rival(arg: &str) -> Option<&'static str> {
    RIVALS.iter().find(|r| r.0 == arg).map(|r| r.1)
}

/// `other` : mesure un autre logiciel, que l'utilisateur lance lui-même.
fn measure(o: &Options, other: Option<&'static str>) -> Res<()> {
    let pm = presentmon()?;
    log!("\n=== Mesure des FPS : {} ===", other.map_or_else(|| o.describe(), Into::into));
    let total = if other.is_some() { PASS_OBS + 5 } else { 4 * (PASS + 5) };
    if let Some(name) = other {
        println!("Lancez d'abord l'enregistrement avec {name} : même encodeur si possible, {} images/s.", o.fps);
    }
    println!("Le jeu doit être lancé. Choisissez une scène qui se répète : stand de tir, replay ou partie contre des bots.");
    println!("Durée : environ {} minutes. Jouez pareil tout du long, sans quitter le jeu.", (total + 59) / 60);
    ask("Appuyez sur Entrée, puis retournez dans le jeu. Un bip annonce le début, trois bips la fin. ");
    std::thread::sleep(Duration::from_secs(10));
    let (hwnd, pid) = foreground();
    if pid == std::process::id() || pid == 0 {
        return Err("le jeu n'était pas au premier plan".into());
    }
    let game = process_name(pid);
    log!("Jeu : {game}");
    beep(1, 900);
    let mut lines: Vec<(&str, Fps)> = vec![];
    if let Some(name) = other {
        lines.push((name, measure_pass(&pm, pid, PASS_OBS)?));
    } else {
        // Alterner évite de confondre l'effet du programme avec la chauffe ou la partie qui évolue.
        for i in 0..4 {
            let on = i % 2 == 1;
            let stop = Arc::new(AtomicBool::new(false));
            let rec = on.then(|| start(job(o, hwnd, None, "mesure"), stop.clone()));
            std::thread::sleep(Duration::from_secs(5));
            let r = measure_pass(&pm, pid, PASS);
            stop.store(true, SeqCst);
            if let Some(h) = rec {
                // Un enregistrement en échec rendrait la mesure trompeuse.
                show(&wait_for(h)?);
            }
            let r = r?;
            log!("  {} : {:.0} FPS, 1 % low {:.0}", if on { "avec Sillage  " } else { "sans capture  " }, r.avg, r.low1);
            lines.push((if on { "Sillage" } else { "Sans" }, r));
        }
    }
    beep(3, 600);
    save_results(&game, o, &lines)
}

/// PresentMon a besoin des droits administrateur ; l'enregistrement, non.
fn elevated(arg: &str) -> bool {
    unsafe {
        if IsUserAnAdmin().as_bool() {
            return true;
        }
        let exe = HSTRING::from(std::env::current_exe().unwrap_or_default().as_os_str());
        println!("Windows va demander les droits administrateur, nécessaires à PresentMon.");
        let r = ShellExecuteW(None, w!("runas"), &exe, &HSTRING::from(arg), None, SW_SHOWNORMAL);
        if r.0 as isize <= 32 {
            println!("Droits refusés : la mesure ne peut pas se faire.");
        }
        false
    }
}

pub fn main() {
    unsafe {
        let _ = SetConsoleOutputCP(65001);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut o = Options::load();
    match std::env::args().nth(1).as_deref() {
        Some("test") => return diagnostic(&o),
        Some(a) if a == "mesure" || rival(a).is_some() => {
            if let Err(e) = measure(&o, rival(a)) {
                beep(1, 300);
                log!("ÉCHEC : {e}");
            }
            ask("Entrée pour fermer. ");
            return;
        }
        _ => {}
    }
    loop {
        println!("\nSillage, version d’essai (sans le son) - {}", o.describe());
        println!("  1. Tester mon PC (à faire en premier, 30 secondes)");
        println!("  2. Enregistrer une partie");
        println!("  3. Mesurer la perte de FPS : sans capture / avec Sillage");
        println!("  4. Mesurer un autre logiciel : OBS, AMD ReLive ou Xbox Game Bar");
        println!("  5. Changer les réglages");
        println!("  6. Quitter");
        let r = match ask("Votre choix : ").as_str() {
            "1" => {
                diagnostic(&o);
                Ok(())
            }
            "2" => free_record(&o),
            c @ ("3" | "4") => presentmon().and_then(|_| {
                let arg = if c == "3" {
                    "mesure"
                } else {
                    let n = ask("1 = OBS, 2 = AMD ReLive, 3 = Xbox Game Bar : ").parse::<usize>().unwrap_or(0);
                    RIVALS.get(n.wrapping_sub(1)).ok_or("choix non reconnu")?.0
                };
                if elevated(arg) {
                    return measure(&o, rival(arg));
                }
                Ok(())
            }),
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

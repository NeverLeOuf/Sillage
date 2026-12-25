//! Réglages, menu et résultats communs à Windows et à Linux.

use crate::bench::{mean, Fps};
use crate::bits::Codec;
use crate::{home, log};
use std::io::Write;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    Screen,
    Window,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Quality {
    Low,
    Medium,
    High,
    VeryHigh,
}

impl Quality {
    pub const ALL: [(Quality, &'static str); 4] = [
        (Quality::Low, "faible"),
        (Quality::Medium, "moyen"),
        (Quality::High, "eleve"),
        (Quality::VeryHigh, "tres-eleve"),
    ];

    /// Quantification constante : plus c'est bas, plus l'image est fidèle.
    pub fn qp(self) -> i64 {
        [30, 25, 21, 17][self as usize]
    }
}

pub struct Options {
    pub codec: Codec,
    pub quality: Quality,
    pub fps: u32,
    pub source: Source,
}

pub fn quality_name(q: Quality) -> &'static str {
    Quality::ALL.iter().find(|x| x.0 == q).map_or("", |x| x.1)
}

impl Options {
    pub fn load() -> Self {
        let mut o = Options { codec: Codec::Av1, quality: Quality::High, fps: 60, source: Source::Screen };
        for a in std::fs::read_to_string(home().join("reglages.txt")).unwrap_or_default().split_whitespace() {
            o.apply(a);
        }
        o
    }

    pub fn save(&self) {
        let src = if self.source == Source::Screen { "ecran" } else { "fenetre" };
        let s = format!("{} {} {} {src}", self.codec.name(), quality_name(self.quality), self.fps);
        let _ = std::fs::write(home().join("reglages.txt"), s);
    }

    pub fn apply(&mut self, word: &str) -> bool {
        if let Some(c) = Codec::parse(word) {
            self.codec = c;
        } else if let Some(q) = Quality::ALL.iter().find(|q| q.1 == word) {
            self.quality = q.0;
        } else if let Some(f) = word.parse().ok().filter(|f| (24..=240).contains(f)) {
            self.fps = f;
        } else if word == "ecran" {
            self.source = Source::Screen;
        } else if word == "fenetre" {
            self.source = Source::Window;
        } else {
            return false;
        }
        true
    }

    pub fn describe(&self) -> String {
        let src = if self.source == Source::Screen { "écran" } else { "fenêtre du jeu" };
        format!("{}, qualité {}, {} images/s, source : {src}", self.codec.name(), quality_name(self.quality), self.fps)
    }
}

pub fn ask(q: &str) -> String {
    print!("{q}");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    // Entrée fermée : on quitte au lieu de boucler.
    if std::io::stdin().read_line(&mut s).unwrap_or(0) == 0 {
        std::process::exit(0);
    }
    s.trim().to_lowercase()
}

/// Ajoute les mesures à resultats.csv et affiche le bilan du jeu.
pub fn save_results(game: &str, o: &Options, lines: &[(&str, Fps)]) -> Result<(), String> {
    let file = home().join("resultats.csv");
    let mut old = std::fs::read_to_string(&file).unwrap_or_default();
    for (k, r) in lines {
        let label = if *k == "Sillage" { format!("Sillage {}", o.describe().replace(',', " /")) } else { k.to_string() };
        old += &format!("{game},{label},{:.2},{:.2},{:.2},{}\n", r.avg, r.low1, r.low01, r.frames);
    }
    std::fs::write(&file, &old).map_err(|e| e.to_string())?;
    summary(&old, game);
    Ok(())
}

fn summary(csv: &str, game: &str) {
    let mut groups: Vec<(String, Vec<Fps>)> = vec![];
    for l in csv.lines() {
        let f: Vec<&str> = l.split(',').collect();
        let n = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        if f.len() < 6 || f[0] != game {
            continue;
        }
        let r = Fps { avg: n(2), low1: n(3), low01: n(4), frames: n(5) as usize };
        match groups.iter_mut().find(|g| g.0 == f[1]) {
            Some(g) => g.1.push(r),
            None => groups.push((f[1].into(), vec![r])),
        }
    }
    let base = groups.iter().find(|g| g.0 == "Sans").map(|g| mean(&g.1));
    log!("\nBilan pour {game} (moyenne de toutes les mesures faites)");
    for (name, v) in &groups {
        let m = mean(v);
        let diff = |a: f64, b: f64| format!("{:+.1} %", (a / b - 1.0) * 100.0);
        let d = match (&base, name.as_str()) {
            (Some(b), n) if n != "Sans" => format!(" ({} ; 1 % low {})", diff(m.avg, b.avg), diff(m.low1, b.low1)),
            _ => String::new(),
        };
        log!("  {name} : {:.0} FPS, 1 % low {:.0}, 0,1 % low {:.0}{d}", m.avg, m.low1, m.low01);
        // Écart naturel entre deux mesures identiques : en dessous, une différence ne veut rien dire.
        if name == "Sans" && v.len() > 1 {
            let (lo, hi) = v.iter().fold((f64::MAX, 0f64), |(l, h), x| (l.min(x.avg), h.max(x.avg)));
            log!("    écart entre mesures identiques : {:.1} %", (hi / lo - 1.0) * 100.0);
        }
    }
}

pub fn settings(o: &mut Options) {
    println!("Actuel : {}", o.describe());
    println!("Tapez ce que vous voulez changer, par exemple : hevc tres-eleve 120");
    println!("  encodeur : av1 hevc h264 | qualité : faible moyen eleve tres-eleve | images/s : 60 120{}", if cfg!(windows) { " | source : ecran fenetre" } else { "" });
    for w in ask("> ").split_whitespace() {
        if !o.apply(w) {
            println!("Non reconnu : {w}");
        }
    }
    o.save();
}

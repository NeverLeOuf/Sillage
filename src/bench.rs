//! Mesure des FPS du jeu à partir du CSV de PresentMon (Windows) ou de MangoHud (Linux).

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fps {
    pub avg: f64,
    /// Moyenne des 1 % d'images les plus lentes.
    pub low1: f64,
    pub low01: f64,
    pub frames: usize,
}

pub fn fps(mut ms: Vec<f64>) -> Option<Fps> {
    ms.retain(|m| m.is_finite() && *m > 0.0);
    if ms.len() < 100 {
        return None;
    }
    let avg = 1000.0 * ms.len() as f64 / ms.iter().sum::<f64>();
    ms.sort_by(|a, b| b.total_cmp(a));
    let low = |part: f64| {
        let n = ((ms.len() as f64 * part).ceil() as usize).max(1);
        1000.0 * n as f64 / ms[..n].iter().sum::<f64>()
    };
    Some(Fps { avg, low1: low(0.01), low01: low(0.001), frames: ms.len() })
}

/// Les noms de colonnes changent selon la version de PresentMon.
pub fn parse_csv(text: &str) -> Result<Fps, String> {
    // MangoHud place les informations du PC avant la ligne des colonnes.
    let known = |l: &&str| ["msbetweenpresents", "frametime", "msbetweenappstart"].iter().any(|n| l.to_ascii_lowercase().contains(n));
    let mut lines = text.trim_start_matches('\u{feff}').lines().skip_while(|l| !known(l));
    let head: Vec<String> = lines.next().unwrap_or("").split(',').map(|s| s.trim().to_ascii_lowercase()).collect();
    let col = |names: &[&str]| names.iter().find_map(|n| head.iter().position(|h| h == n));
    let time = col(&["msbetweenpresents", "frametime", "msbetweenappstart"])
        .ok_or("aucun temps d'image dans la mesure (version non reconnue ?)")?;
    let chain = col(&["swapchainaddress"]);
    let mut by_chain: HashMap<&str, Vec<f64>> = HashMap::new();
    for l in lines {
        let f: Vec<&str> = l.split(',').collect();
        if let Some(ms) = f.get(time).and_then(|v| v.trim().parse().ok()) {
            by_chain.entry(chain.and_then(|c| f.get(c).copied()).unwrap_or("")).or_default().push(ms);
        }
    }
    // Un jeu peut avoir plusieurs surfaces (superpositions) : on garde la principale.
    let main = by_chain.into_values().max_by_key(|v| v.len()).unwrap_or_default();
    fps(main).ok_or_else(|| "moins de 100 images mesurées : le jeu était-il bien au premier plan ?".into())
}

pub fn mean(v: &[Fps]) -> Fps {
    let n = v.len().max(1) as f64;
    let m = |f: fn(&Fps) -> f64| v.iter().map(f).sum::<f64>() / n;
    Fps { avg: m(|x| x.avg), low1: m(|x| x.low1), low01: m(|x| x.low01), frames: v.iter().map(|x| x.frames).sum() }
}

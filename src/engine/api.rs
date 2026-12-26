//! Le contrat entre le moteur et l'interface.
//!
//! L'interface ne fait que deux choses : lire une copie de [`State`] et envoyer des [`Command`].
//! Elle ne connaît ni GStreamer, ni PipeWire, ni AMF, et n'attend jamais le moteur.

use crate::bits::Codec;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug)]
pub enum Command {
    /// Linux : ouvre le choix du bureau, qui seul connaît la liste des fenêtres.
    /// Windows : remplit `State::choices`, que l'interface propose elle-même (sauf s'il n'y a qu'un écran).
    ChooseSource(SourceKind),
    /// Retient une entrée de `State::choices`. `None` : referme la liste.
    Choose(Option<u64>),
    /// Aperçu en direct, à lire avec `Engine::preview`. À couper dès que la fenêtre n'est plus visible :
    /// il fait tourner la capture même sans enregistrement, et coûte un peu de travail à la carte.
    SetPreview(bool),
    /// Enregistre les réglages. Ceux de l'image s'appliquent au prochain démarrage.
    SetSettings(Settings),
    StartRecording,
    StopRecording,
    /// Garde en mémoire les dernières secondes, sans rien écrire sur le disque.
    SetReplay(bool),
    /// Écrit dans un fichier les dernières secondes gardées en mémoire. `None` : tout.
    SaveClip(Option<u32>),
    StartStream,
    StopStream,
    SetAudio(Track, AudioTrack),
    /// Met à jour `State::mics` et `State::sound_apps`. À envoyer en ouvrant leurs listes.
    ListSound,
    DismissAlert,
    /// Essaie tous les encodeurs (environ 40 s). Le compte rendu arrive ligne par ligne dans `State::check`.
    Check,
    /// Termine proprement les fichiers en cours. Voir `Engine::quit`.
    Quit,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum SourceKind {
    Window,
    Screen,
}

/// Pistes son, dans l'ordre où elles sont écrites après le mélange.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Track {
    /// Tout ce que joue le PC, sauf les applications vocales.
    Game,
    Mic,
    /// Discord, TeamSpeak, Mumble...
    Voice,
}

impl Track {
    pub const ALL: [Track; 3] = [Track::Game, Track::Mic, Track::Voice];
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct AudioTrack {
    pub enabled: bool,
    /// 1.0 = niveau d'origine.
    pub volume: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Low,
    Medium,
    High,
    VeryHigh,
    /// Débit fixe, dans `Settings::record_kbps`.
    Custom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Service {
    Twitch,
    YouTube,
    /// Adresse RTMP libre, dans `Settings::stream_url`.
    Custom,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub codec: Codec,
    pub quality: Quality,
    /// Débit de `Quality::Custom`, de 2 000 à 200 000.
    pub record_kbps: u32,
    /// Réduit l'image si la source est plus haute, par exemple 1080. `None` : taille de la source.
    pub max_height: Option<u32>,
    /// De 24 à 240.
    pub fps: u32,
    pub audio: [AudioTrack; 3],
    /// `Device::id` du micro. `None`, ou micro débranché : celui choisi dans les réglages du système.
    pub mic: Option<String>,
    /// Retire le bruit de fond du micro (ventilateur, clavier).
    pub mic_denoise: bool,
    /// Programme mis sur la piste voix, parmi `State::sound_apps`. `None` : reconnu tout seul (Discord, TeamSpeak, Mumble...).
    pub voice_app: Option<String>,
    /// Écrit aussi chaque piste à part, pour le montage. La première piste est toujours le mélange.
    pub separate_tracks: bool,
    /// De 15 à 300.
    pub clip_seconds: u32,
    /// `None` : dossier Vidéos/Sillage.
    pub folder: Option<PathBuf>,
    pub service: Service,
    pub stream_url: String,
    /// Gardée dans un fichier que seul l'utilisateur peut lire. Ne jamais l'afficher en clair.
    pub stream_key: String,
    pub stream_kbps: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            codec: Codec::Av1,
            quality: Quality::High,
            record_kbps: 35_000,
            max_height: None,
            fps: 60,
            audio: [AudioTrack { enabled: true, volume: 1.0 }; 3],
            mic: None,
            mic_denoise: false,
            voice_app: None,
            separate_tracks: true,
            clip_seconds: 30,
            folder: None,
            service: Service::Twitch,
            stream_url: String::new(),
            stream_key: String::new(),
            stream_kbps: 6000,
        }
    }
}

/// Tout ce que l'interface peut afficher.
#[derive(Clone, Debug, Default)]
pub struct State {
    pub settings: Settings,
    /// Source retenue. `None` : rien de choisi, il faut montrer le choix en premier.
    pub source: Option<Source>,
    /// L'aperçu tourne. Faux aussi s'il a été demandé mais que la capture n'a pas pu démarrer.
    pub preview: bool,
    /// Fenêtres ou écrans à proposer (Windows seulement). `None` : rien à demander.
    pub choices: Option<Vec<Choice>>,
    /// La capture démarre ou attend la réponse du bureau.
    pub busy: bool,
    pub recording: Option<Recording>,
    pub replay: Option<Replay>,
    pub last_clip: Option<PathBuf>,
    pub last_recording: Option<PathBuf>,
    pub stream: Option<Stream>,
    /// Niveau de chaque piste, de 0 à 1. À zéro quand rien ne tourne.
    pub levels: [f32; 3],
    pub mics: Vec<Device>,
    /// Programmes qui jouent du son en ce moment, en minuscules.
    pub sound_apps: Vec<String>,
    /// Raccourci de clip attribué par le bureau, par exemple « Alt+F10 ».
    pub clip_shortcut: Option<String>,
    /// Octets libres sur le disque des vidéos.
    pub free_disk: Option<u64>,
    pub alert: Option<Alert>,
    pub check: Option<Check>,
    /// Augmente quand l'utilisateur relance l'app alors qu'elle tourne déjà : il faut montrer la fenêtre.
    pub show_requests: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Check {
    pub running: bool,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub kind: SourceKind,
    /// Titre de la fenêtre et programme, ou écran. Toujours `None` sous Linux : le bureau ne le dit pas.
    pub name: Option<String>,
    /// Dimensions de la vidéo et fréquence, connues une fois la capture lancée.
    pub size: Option<(u32, u32)>,
    pub max_fps: Option<f64>,
    /// L'image reste sur la carte graphique (sinon le processeur la copie, ce qui coûte des FPS).
    pub direct: Option<bool>,
    /// Image fixe pour l'interface, prise au début de la capture.
    pub thumbnail: Option<Arc<Thumbnail>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: u64,
    pub title: String,
    /// Nom du programme, par exemple « cs2.exe ». Vide pour un écran.
    pub app: String,
}

/// Pixels RGBA, ligne par ligne, sans espace.
#[derive(PartialEq)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Thumbnail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

#[derive(Clone, Debug)]
pub struct Recording {
    pub since: Instant,
    pub path: PathBuf,
    pub bytes: u64,
    /// Images que l'encodeur n'a pas pu traiter à temps.
    pub lost: u64,
}

#[derive(Clone, Debug)]
pub struct Replay {
    /// Secondes déjà gardées, jusqu'à `Settings::clip_seconds`.
    pub seconds: f32,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamStatus {
    Connecting,
    Live,
    /// Coupure : le moteur réessaie tout seul.
    Reconnecting,
}

#[derive(Clone, Debug)]
pub struct Stream {
    pub status: StreamStatus,
    pub since: Option<Instant>,
    pub kbps: u32,
    /// Images non envoyées parce que la connexion ne suit pas.
    pub dropped: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub level: Level,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    /// L'enregistrement ou le stream s'est arrêté.
    Error,
}

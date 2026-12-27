//! Le contrat entre le moteur et l'interface.
//!
//! L'interface ne fait que deux choses : lire une copie de [`State`] et envoyer des [`Command`].
//! Elle ne connaît ni GStreamer, ni PipeWire, ni AMF, et n'attend jamais le moteur.

use crate::bits::Codec;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug)]
// Une commande vit le temps d'un envoi : sa taille ne compte pas.
#[allow(clippy::large_enum_variant)]
pub enum Command {
    /// Linux : ouvre le choix du bureau, qui seul connaît la liste des fenêtres.
    /// Windows : remplit `State::choices`, que l'interface propose elle-même (sauf s'il n'y a qu'un écran).
    ChooseSource(SourceKind),
    /// Retient une entrée de `State::choices`. `None` : referme la liste.
    Choose(Option<u64>),
    /// Aperçu en direct, à lire avec `Engine::preview`. `None` : coupé.
    /// À couper dès que la fenêtre n'est plus visible : il fait tourner la capture même sans enregistrement,
    /// et coûte un peu de travail à la carte.
    SetPreview(Option<Preview>),
    /// Mesure le débit d'envoi, une dizaine de secondes. Des données sans contenu partent vers un serveur
    /// public de Cloudflare : l'interface doit le dire, et ne l'envoyer que sur un clic. Voir `State::upload`.
    TestUpload,
    /// Enregistre les réglages. Ceux de l'image s'appliquent au prochain démarrage.
    SetSettings(Settings),
    StartRecording,
    StopRecording,
    /// Met l'enregistrement en pause ou le reprend, dans le même fichier. Clips et stream continuent.
    Pause(bool),
    /// Pose un repère : un chapitre dans l'enregistrement et dans les clips sauvés ensuite.
    Mark,
    /// Image PNG de la source, en pleine taille, dans le dossier des vidéos.
    Screenshot,
    /// Coupe le micro partout, sans toucher aux réglages. Oublié à la fermeture.
    MuteMic(bool),
    /// Garde en mémoire les dernières secondes, sans rien écrire sur le disque.
    SetReplay(bool),
    /// Écrit dans un fichier les dernières secondes gardées en mémoire. `None` : tout.
    SaveClip(Option<u32>),
    StartStream,
    StopStream,
    /// Envoie 15 secondes à Twitch sans passer en direct. Voir `State::stream_test`. Twitch seulement.
    TestStream,
    /// Coupe une vidéo de Sillage sans perte, dans un nouveau fichier. Le début recule jusqu'à l'image clé
    /// précédente, 2 secondes au plus. Voir `State::exporting` et `State::last_export`.
    Cut { path: PathBuf, start: f32, end: f32 },
    /// Version légère d'un passage, réencodée par la carte pour tenir dans `max_mb` millions d'octets.
    /// Voir `State::share` et `State::last_share`.
    Share { path: PathBuf, start: f32, end: f32, max_mb: u32 },
    /// Affiche une scène, même pendant un enregistrement ou un stream.
    SetScene(usize),
    /// Met à jour `State::cameras`.
    ListCameras,
    /// Met à jour `State::mics` et `State::sound_apps`. À envoyer en ouvrant leurs listes.
    ListSound,
    DismissAlert,
    /// Essaie tous les encodeurs (environ 40 s). Le compte rendu arrive ligne par ligne dans `State::check`.
    Check,
    /// Termine proprement les fichiers en cours. Voir `Engine::quit`.
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preview {
    /// De 1 à 30.
    pub fps: u32,
    /// La fenêtre sait afficher une image restée sur la carte. Le moteur peut quand même répondre par des pixels.
    pub gpu: bool,
}

/// Image de l'aperçu, déjà réduite.
#[derive(Debug)]
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub image: PreviewImage,
}

#[derive(Debug)]
pub enum PreviewImage {
    Cpu(Arc<Thumbnail>),
    /// Reste valable et ne change plus tant que son `Arc<PreviewFrame>` est tenu.
    Gpu(super::platform::share::Shared),
}

/// Ce qu'une touche peut déclencher depuis un jeu.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub enum Action {
    Clip,
    /// Lance ou arrête l'enregistrement.
    Record,
    Pause,
    Mark,
    Screenshot,
    Stream,
    MuteMic,
    /// Passe à la scène suivante.
    NextScene,
    /// À maintenir pour parler, avec `Settings::push_to_talk`.
    Talk,
}

impl Action {
    pub const ALL: [Action; 9] = [
        Action::Clip, Action::Record, Action::Pause, Action::Mark, Action::Screenshot, Action::Stream, Action::MuteMic,
        Action::NextScene, Action::Talk,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Action::Clip => "Sauvegarder le clip",
            Action::Record => "Lancer ou arrêter l'enregistrement",
            Action::Pause => "Mettre en pause ou reprendre",
            Action::Mark => "Poser un repère",
            Action::Screenshot => "Prendre une capture d'écran",
            Action::Stream => "Lancer ou arrêter le stream",
            Action::MuteMic => "Couper ou rouvrir le micro",
            Action::NextScene => "Passer à la scène suivante",
            Action::Talk => "Maintenir pour parler",
        }
    }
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
    /// Kick donne à chacun son adresse : elle va dans `Settings::stream_url`.
    Kick,
    /// Adresse RTMP libre, dans `Settings::stream_url`.
    Custom,
}

/// Réglages d'image prêts à l'emploi. Le moteur en déduit `codec`, `quality`, `max_height` et `fps` selon le PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// Le moins de travail possible pour la carte.
    Competitive,
    Balanced,
    /// Pour monter et publier ensuite.
    Quality,
    /// Choisi à la main : l'interface l'envoie avec les quatre réglages. Dans les autres modes, ils sont ignorés.
    Custom,
}

impl Mode {
    /// Les modes prêts à l'emploi.
    pub const ALL: [Mode; 3] = [Mode::Competitive, Mode::Balanced, Mode::Quality];
}

/// Une disposition nommée. Tant que toutes les scènes ne montrent que le jeu en plein cadre, l'image va
/// directement à l'encodeur ; sinon la carte assemble les calques, ce qui lui coûte un peu.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Scene {
    pub name: String,
    /// Du dessous au-dessus. Une seule capture, et 6 autres calques au plus.
    pub layers: Vec<Layer>,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Layer {
    pub kind: LayerKind,
    /// Gauche, haut, largeur et hauteur, de 0 à 1. Le contenu y est centré sans être déformé.
    pub rect: [f32; 4],
    pub visible: bool,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum LayerKind {
    /// Le jeu ou l'écran choisi.
    Capture,
    /// `Device::id`, parmi `State::cameras`.
    Camera(String),
    /// PNG ou JPEG.
    Image(PathBuf),
    /// Couleur : rouge, vert, bleu, opacité.
    Text { text: String, color: [u8; 4] },
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    pub codec: Codec,
    pub quality: Quality,
    /// Débit de `Quality::Custom`, de 2 000 à 200 000.
    pub record_kbps: u32,
    /// Réduit l'image si la source est plus haute, par exemple 1080. `None` : taille de la source.
    pub max_height: Option<u32>,
    /// De 24 à 240.
    pub fps: u32,
    /// Expert : fidélité, de 0 (parfaite) à 51. Remplace `quality`, sauf `Custom`. `None` : automatique.
    pub qp: Option<u8>,
    /// Expert : secondes entre deux images clés, de 1 à 10. `None` : 2. Le stream garde toujours 2.
    pub key_seconds: Option<u32>,
    pub audio: [AudioTrack; 3],
    /// `Device::id` du micro. `None`, ou micro débranché : celui choisi dans les réglages du système.
    pub mic: Option<String>,
    /// Retire le bruit de fond du micro (ventilateur, clavier).
    pub mic_denoise: bool,
    /// Programme mis sur la piste voix, parmi `State::sound_apps`. `None` : reconnu tout seul (Discord, TeamSpeak, Mumble...).
    pub voice_app: Option<String>,
    /// Le micro n'est ouvert que tant que la touche `Action::Talk` est maintenue.
    pub push_to_talk: bool,
    /// Windows : touches, par exemple « Alt+F10 ». Sous Linux, elles se règlent dans le bureau, qui ne
    /// lit celles-ci que la première fois.
    pub keys: BTreeMap<Action, String>,
    /// Écrit aussi chaque piste à part, pour le montage. La première piste est toujours le mélange.
    pub separate_tracks: bool,
    /// De 15 à 300.
    pub clip_seconds: u32,
    /// Jamais vide.
    pub scenes: Vec<Scene>,
    /// Scène affichée.
    pub scene: usize,
    /// `None` : dossier Vidéos/Sillage.
    pub folder: Option<PathBuf>,
    /// Place maximale des vidéos, en Go. Au-delà, les plus anciennes sont EFFACÉES après chaque nouvelle
    /// vidéo : l'interface doit le dire. Les fichiers renommés ne sont jamais touchés. `None` : pas de limite.
    pub max_gb: Option<u32>,
    pub service: Service,
    pub stream_url: String,
    /// Gardée dans un fichier que seul l'utilisateur peut lire. Ne jamais l'afficher en clair.
    pub stream_key: String,
    /// Taille, cadence et débit du stream choisis par le moteur, selon le service et le débit d'envoi mesuré.
    /// Le résultat est dans `State::stream_plan`. Sinon : `stream_kbps`, et l'image de l'enregistrement.
    pub stream_auto: bool,
    pub stream_kbps: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mode: Mode::Balanced,
            codec: Codec::Av1,
            quality: Quality::High,
            record_kbps: 35_000,
            max_height: None,
            fps: 60,
            qp: None,
            key_seconds: None,
            audio: [AudioTrack { enabled: true, volume: 1.0 }; 3],
            mic: None,
            mic_denoise: false,
            voice_app: None,
            push_to_talk: false,
            keys: [(Action::Clip, "Alt+F10".into()), (Action::Record, "Alt+F9".into())].into(),
            separate_tracks: true,
            clip_seconds: 30,
            scenes: vec![Scene { name: "Jeu".into(), layers: vec![Layer { kind: LayerKind::Capture, rect: [0.0, 0.0, 1.0, 1.0], visible: true }] }],
            scene: 0,
            folder: None,
            max_gb: None,
            service: Service::Twitch,
            stream_url: String::new(),
            stream_key: String::new(),
            stream_auto: true,
            stream_kbps: 6000,
        }
    }
}

/// Tout ce que l'interface peut afficher.
#[derive(Clone, Debug, Default)]
pub struct State {
    pub settings: Settings,
    /// Carte qui filme et encode. `None` : pas encore regardé (moins d'une seconde au lancement).
    pub gpu: Option<Gpu>,
    /// Ce que chaque mode donne sur ce PC. Vide tant que la carte n'est pas connue.
    pub modes: Vec<ModeInfo>,
    /// Dernière mesure du débit d'envoi, gardée d'un lancement à l'autre.
    pub upload: Option<Upload>,
    /// Ce qu'enverra le prochain stream, ou celui en cours.
    pub stream_plan: Option<StreamPlan>,
    /// Programme mis sur la piste voix en ce moment, par exemple « discord ». À jour quand la capture tourne.
    pub voice_found: Option<String>,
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
    pub cameras: Vec<Device>,
    /// Programmes qui jouent du son en ce moment, en minuscules.
    pub sound_apps: Vec<String>,
    pub mic_muted: bool,
    /// Touches qui marchent vraiment en ce moment. Voir `State::key`.
    pub keys: BTreeMap<Action, String>,
    pub last_screenshot: Option<PathBuf>,
    pub exporting: bool,
    pub last_export: Option<PathBuf>,
    /// Avancement de la version légère, de 0 à 1. `None` : rien en cours.
    pub share: Option<f32>,
    pub last_share: Option<PathBuf>,
    pub stream_test: Option<StreamTest>,
    /// Mis à jour chaque seconde. `None` quand rien ne tourne.
    pub stats: Option<Stats>,
    /// Octets libres sur le disque des vidéos.
    pub free_disk: Option<u64>,
    pub alert: Option<Alert>,
    pub check: Option<Check>,
    /// Augmente quand l'utilisateur relance l'app alors qu'elle tourne déjà : il faut montrer la fenêtre.
    pub show_requests: u32,
}

impl State {
    /// Touche d'une action, ou `None` si elle n'en a pas ou si un autre logiciel l'a prise.
    pub fn key(&self, a: Action) -> Option<&str> {
        self.keys.get(&a).map(String::as_str)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gpu {
    /// Exemple : « AMD Radeon RX 7900 XTX ».
    pub name: String,
    /// Formats que la carte sait encoder, du meilleur au plus compatible.
    pub codecs: Vec<Codec>,
    /// Pourquoi rien ne peut être enregistré, s'il y a un problème.
    pub problem: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModeInfo {
    pub mode: Mode,
    pub codec: Codec,
    pub height: u32,
    pub fps: u32,
    /// Estimation : la taille réelle dépend du jeu.
    pub mb_per_hour: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Upload {
    pub running: bool,
    /// Débit mesuré. 0 : aucun.
    pub kbps: u32,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamPlan {
    pub codec: Codec,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
}

/// Ce que Sillage coûte au PC.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    /// En pourcentage de tout le processeur.
    pub cpu: f32,
    /// Occupation du circuit vidéo de la carte par Sillage, en pourcentage. Linux seulement.
    pub encoder: Option<f32>,
    /// Occupation du circuit de dessin, celui dont le jeu a besoin, en pourcentage. Linux seulement.
    pub gpu: Option<f32>,
    /// Images encodées par seconde pour l'enregistrement et les clips. 0 sans eux.
    pub fps: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Check {
    pub running: bool,
    pub lines: Vec<String>,
    /// Mesures, à la fin de l'essai.
    pub bench: Option<Bench>,
}

/// Ce que filmer coûte à la carte, mesuré sur ce PC.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bench {
    /// Taille de la vidéo.
    pub size: (u32, u32),
    /// `Some(true)` : l'image ne quitte jamais la carte. `Some(false)` : le processeur la recopie. `None` : capture impossible.
    pub direct: Option<bool>,
    /// Temps de dessin pris au jeu pour chaque image filmée, en millisecondes. `None` si le pilote ne le dit pas.
    pub draw_ms: Option<f32>,
    /// Temps du circuit vidéo pour chaque image. Le jeu ne s'en sert pas.
    pub video_ms: Option<f32>,
    /// Images par seconde que la carte peut convertir et encoder au plus, par format.
    pub max_fps: Vec<(Codec, f32)>,
}

impl Bench {
    /// Combien de fois la carte tient cette cadence. Sous 1, elle perd des images.
    pub fn margin(&self, codec: Codec, fps: u32) -> Option<f32> {
        self.max_fps.iter().find(|m| m.0 == codec).map(|m| m.1 / fps as f32)
    }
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

#[derive(Clone, Debug, Default)]
pub struct Recording {
    /// Durée de la vidéo, pauses non comprises.
    pub seconds: f32,
    pub paused: bool,
    /// Position des repères, en secondes.
    pub marks: Vec<f32>,
    pub path: PathBuf,
    pub bytes: u64,
    /// Images que l'encodeur n'a pas pu traiter à temps.
    pub lost: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Replay {
    /// Secondes déjà gardées, jusqu'à `Settings::clip_seconds`.
    pub seconds: f32,
    pub bytes: u64,
    /// Repères encore en mémoire, en secondes avant maintenant.
    pub marks: Vec<f32>,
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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamTest {
    pub running: bool,
    pub kbps: u32,
    pub dropped: u64,
    /// La connexion a suivi du début à la fin.
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub level: Level,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Warning,
    /// L'enregistrement ou le stream s'est arrêté.
    Error,
}

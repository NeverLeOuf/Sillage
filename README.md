# Sillage

Enregistrer, garder un clip et streamer ses jeux, sous Linux et Windows, en coûtant le moins de FPS possible.

> **Version d'essai, pour cartes AMD** (Intel sous Linux à titre expérimental)**.** Sillage n'a pas encore été confirmé sur une vraie carte dans cette version : il a été essayé sur des PC simulés. Vos retours comptent, voir [Signaler un problème](#signaler-un-problème).

## Ce qu'il fait

- **Aperçu en direct** de ce qui sera filmé : une fenêtre ou un écran.
- **Enregistrement** en AV1, HEVC ou H.264, encodé par la carte graphique, de 24 à 240 images/s, avec pause et repères.
- **Clips** : garde les 15 à 300 dernières secondes en mémoire et les écrit quand vous appuyez sur une touche.
- **Direct** vers Twitch, YouTube, Kick ou une adresse RTMP. Un essai Twitch vérifie la connexion sans passer en direct.
- **Son** : jeu, micro et Discord réglables et enregistrés sur des pistes séparées, réduction du bruit, appuyer pour parler.
- **Scènes** : caméra, image et texte par-dessus le jeu.
- **Vidéos** : lecteur intégré, coupe sans perte de qualité, version de moins de 10 Mo pour Discord, limite de place facultative.
- **Modes** Compétitif, Équilibré et Qualité, réglés d'après la carte et l'écran. Le stream a ses propres réglages et n'arrête jamais l'enregistrement s'il tombe.

Rien n'est injecté dans le jeu. Pas d'overlay, de compte ni de publicité.

## Installer

Prenez le fichier de votre système dans les [releases](https://github.com/NeverLeOuf/Sillage/releases).

**Linux.** Ouvrez `Sillage-v*-x86_64.AppImage` avec votre gestionnaire d'AppImage, ou rendez-la exécutable (clic droit, Propriétés) puis double-cliquez dessus. Il faut un système à jour avec PipeWire 1.4 ou plus récent et un bureau qui sait partager l'écran, comme KDE Plasma.

**Windows 10 ou 11.** Dézippez le fichier et lancez `sillage.exe`. Windows peut afficher un avertissement, car le programme n'est pas signé.

## Premiers pas

1. Choisissez une fenêtre ou un écran. L'image apparaît.
2. Cliquez sur **Enregistrer**. Les vidéos vont dans le dossier `Sillage` de vos Vidéos.
3. Activez **Derniers instants** pour pouvoir garder un clip après coup, avec Alt+F10.

Sous Windows, les touches se changent dans Sillage. Sous Linux, elles se changent dans les réglages de raccourcis du bureau. Si le bureau ne les gère pas, associez une touche à la commande `sillage clip` ; `enregistrer`, `pause`, `repere`, `photo`, `stream`, `scene` et `micro` existent aussi.

La compatibilité avec les anti-cheats n'a pas été vérifiée. Commencez par un jeu solo ou un mode d'entraînement.

## Bon à savoir

- Une scène avec plusieurs calques demande un peu plus de travail à la carte que le jeu seul.
- Une vidéo reste lisible même si le PC s'arrête pendant l'enregistrement.
- La limite de place efface définitivement les plus anciennes vidéos de Sillage. Elle est désactivée au départ.
- La clé de stream reste sur votre PC, dans un fichier de votre dossier personnel.

## Signaler un problème

Lancez le test du PC dans les réglages, puis copiez son résultat dans une [issue](https://github.com/NeverLeOuf/Sillage/issues). Vérifiez qu'il ne contient rien de personnel.

## Développer

| Dossier | Rôle |
| --- | --- |
| `src/ui/` | La fenêtre (egui) |
| `src/engine/api.rs` | Le contrat entre la fenêtre et le moteur |
| `src/engine/` | Moteur commun : enregistrement, clips, direct, mélange du son, scènes |
| `src/engine/core.rs` | Reçoit les ordres et tient l'état. Tout ce qui peut attendre passe dans un autre fil |
| `src/engine/play.rs`, `src/engine/share_video.rs` | Lecteur, version légère |
| `src/engine/linux/` | Portail du bureau, PipeWire, GStreamer et VA-API |
| `src/engine/windows/` | Windows Graphics Capture, AMD AMF, WASAPI, Direct2D |
| `src/mp4.rs`, `src/cut.rs`, `src/bits.rs` | Écriture et coupe des MP4, lecture des flux vidéo |

```sh
cargo clippy --all-targets -- -D warnings
tests/flux.sh && cargo test                                          # demande ffmpeg
dbus-run-session tests/moteur.sh tests/fenetre.sh        # vraie fenêtre sur un PC simulé
./release.sh sortie                                                  # AppImage et programme Windows
```

`tests/moteur.sh` simule le bureau, le son, la caméra et l'encodeur, sans carte AMD. `mock/mock.c` est un faux pilote AMF pour Wine. GitHub lance aussi l'AppImage sur un Arch à jour et essaie le programme sur Windows.

**Publier une version :** changez le numéro dans `Cargo.toml`, ajoutez `notes/vX.Y.Z.md`, puis envoyez sur `main`. GitHub publie alors les fichiers Linux et Windows ensemble.

`src/engine/windows/amf_sys.rs` est généré à partir des en-têtes AMF d'AMD, sous licence MIT (voir `LICENCE-AMF.txt`). Les licences des polices sont dans `assets/LICENCES-POLICES.txt`.

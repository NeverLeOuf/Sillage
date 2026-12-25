# Sillage

Un enregistreur de jeu léger pour Linux et Windows, pensé pour les joueurs qui ne veulent pas perdre de FPS.

> **Version d'essai.** Elle n'enregistre pas encore le son. Elle demande une carte AMD. Le premier essai réel, sous Linux et KDE, a réussi à 60 images/s ; la version Windows n'a pas encore été essayée sur une vraie carte. Les objectifs ci-dessous restent à prouver.

## Objectifs

- 3 % de FPS perdus au maximum pendant l'enregistrement.
- Des réglages simples : quatre niveaux de qualité, dont un recommandé.
- AV1, HEVC ou H.264, encodés par la carte graphique.
- Aucune injection dans le jeu, aucun overlay, ni compte, ni pub.

## Installer

Prenez le fichier de votre système dans les [releases](https://github.com/NeverLeOuf/Sillage/releases).

### Linux

1. Téléchargez `Sillage-v*-x86_64.AppImage` et ouvrez-le avec votre gestionnaire d'AppImage. Vous pouvez aussi le rendre exécutable (clic droit, Propriétés) puis double-cliquer dessus.
2. Cliquez sur **1. Tester mon PC** et choisissez l'écran du jeu dans la fenêtre qui s'ouvre.
3. Si le test réussit, cliquez sur **2. Enregistrer**. Les vidéos vont dans le dossier `Sillage` de vos Vidéos.

GStreamer est inclus. Il faut un bureau avec PipeWire 1.4 ou plus récent et le partage d'écran (KDE Plasma, GNOME, Hyprland...), ce que CachyOS à jour fournit. Seule la mesure des FPS demande un paquet en plus : `mangohud`.

### Windows

Dézippez le fichier, lancez `sillage.exe` et tapez `1` pour tester le PC. Windows peut afficher un avertissement, car le programme n'est pas signé. Pour mesurer les FPS, mettez [PresentMon](https://github.com/GameTechDev/PresentMon/releases) (version console x64) à côté de `sillage.exe`.

La compatibilité avec les anti-cheats n'a pas été vérifiée. Commencez par un jeu solo ou un mode d'entraînement.

## Suite prévue

1. **Essai et mesures** (en cours) : comparer la perte de FPS à celle d'OBS et des outils existants.
2. **Enregistreur** : son du jeu, micro et Discord sur des pistes séparées, clip en une touche, alerte si l'enregistrement s'arrête.
3. **Streaming** vers Twitch et YouTube.
4. **Finitions** : interface, cartes NVIDIA et Intel, installateur.

## Développer

| Fichier | Rôle |
| --- | --- |
| `src/ui.rs` | Fenêtre de la version Linux |
| `src/linux.rs` | Capture par le portail du bureau et PipeWire, encodage par GStreamer et VA-API |
| `src/capture.rs`, `src/amf.rs`, `src/app.rs` | Capture Windows Graphics Capture, encodage par AMD AMF, menu Windows |
| `src/bits.rs`, `src/mp4.rs` | Lecture des flux vidéo et écriture du MP4 sous Windows |
| `src/bench.rs`, `src/common.rs` | Calcul des FPS, réglages et résultats |

```sh
tests/flux.sh && cargo test   # demande ffmpeg
./release.sh sortie           # construit l'AppImage et le fichier Windows
```

`appimage/` compile les composants embarqués et assemble l'AppImage. `tests/faux_kwin.c` imite la négociation du format avec KDE. `tests/linux.sh` essaie toute la chaîne Linux sans carte AMD. `mock/mock.c` est un faux pilote AMF pour les tests Windows sous Wine.

**Publier une version :** changez le numéro dans `Cargo.toml`, ajoutez `notes/vX.Y.Z.md`, puis envoyez sur `main`. GitHub publie alors les fichiers Linux et Windows ensemble.

`src/amf_sys.rs` est généré à partir des en-têtes AMF d'AMD, sous licence MIT (voir `LICENCE-AMF.txt`).

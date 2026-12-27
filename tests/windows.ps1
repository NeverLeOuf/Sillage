# Lance le programme de la release sur un vrai Windows, sans carte AMD : il doit démarrer, le dire et s'arrêter seul.
param([string]$Exe)
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path

# Toutes ses bibliothèques doivent venir de Windows.
$p = Start-Process $Exe -ArgumentList 'moteur', 'sons', '2', 'ecran', '3' -PassThru
if (-not $p.WaitForExit(60000)) { $p.Kill(); throw 'le moteur ne s arrête pas' }
if ($p.ExitCode -ne 0) { throw "le moteur s est arrêté avec le code $($p.ExitCode)" }
'le moteur démarre et s arrête'

# Fenêtre avec le moteur simulé. Cette machine n'a pas de carte graphique : une fenêtre d'erreur claire est acceptée,
# une fermeture muette ne l'est pas.
$p = Start-Process $Exe -ArgumentList 'demo' -PassThru
Start-Sleep 12
$p.Refresh()
if ($p.HasExited) { throw "la fenêtre s est fermée avec le code $($p.ExitCode)" }
"fenêtre : « $($p.MainWindowTitle) »"
if (-not $p.MainWindowTitle) { $p.Kill(); throw 'aucune fenêtre' }
$p.Kill()

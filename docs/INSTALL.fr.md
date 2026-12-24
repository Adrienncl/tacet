# Guide d'installation de Tacet (Linux)

Ce guide explique comment installer Tacet sur une machine Linux depuis un dépôt Git : le script d'installation compile et installe les binaires, un service utilisateur systemd maintient le daemon en marche, et le panneau web local est prêt après le premier démarrage. Pour les détails d'exploitation d'un service de longue durée (utilisateur système dédié, logs, contrôles de santé, sauvegarde/restauration SQLite en ligne et dépannage), voir le [guide d'exploitation](OPERATIONS.md) (en anglais).

Les exemples utilisent des espaces réservés comme `example.com` et `your_api_key_here`. Ne commitez jamais de vraie clé, de jeton ni de chemin personnel.

## 1. Prérequis

- **Linux** avec un shell POSIX (`sh`), Git et coreutils (`mktemp`, `cp`, `mv`, `chmod`).
- **Toolchain Rust stable** avec Cargo. Le script d'installation ne compile que `tacet-cli` et `tacet-daemon` : les bibliothèques Tauri du tableau de bord ne sont donc pas nécessaires pour cette installation.
- **GitHub CLI (`gh`) facultatif** : nécessaire pour les fonctions GitHub (issues/PR) ; authentifiez-vous avec `gh auth login`.
- **Gestionnaire systemd utilisateur** pour le service en arrière-plan (facultatif si vous lancez le daemon au premier plan).
- Une **clé API compatible OpenAI** et, éventuellement, une URL de base ou un modèle personnalisés.

Vérifiez la toolchain avec `cargo --version` et `git --version`.

## 2. Installation avec le script

Depuis la racine du dépôt :

```bash
git clone https://github.com/Adrienncl/tacet.git
cd tacet
sh scripts/install.sh --check
sh scripts/install.sh --dry-run
sh scripts/install.sh
```

- `--check` vérifie que Cargo est disponible, que le dépôt contient bien les deux crates, et que le préfixe d'installation et `$HOME/.tacet` sont utilisables. Il ne compile rien et n'écrit rien.
- `--dry-run` affiche les actions prévues (compilation, installation, dossiers) puis s'arrête. Il n'écrit rien.
- Une installation réelle lance `cargo build --release -p tacet-cli -p tacet-daemon`, vérifie que les deux binaires release existent et sont exécutables, les copie dans un dossier temporaire du préfixe puis les déplace en place, ce qui évite une copie partielle en cas d'échec.
- Elle installe `tacet` et `tacet-daemon` (mode `0755`) dans `${TACET_INSTALL_PREFIX:-$HOME/.local/bin}` et crée `$HOME/.tacet` en mode `0700` s'il est absent.
- Elle ne lit, ne copie et n'affiche jamais `.env`, les clés API ou les jetons, et des exécutions répétées restent idempotentes.

Utilisez un préfixe personnalisé si besoin :

```bash
TACET_INSTALL_PREFIX="$HOME/bin" sh scripts/install.sh
```

Si le dossier d'installation n'est pas déjà dans votre `PATH`, ajoutez-le :

```bash
export PATH="$HOME/.local/bin:$PATH"
```

Vérifiez la CLI avec `tacet --help`, confirmez que les deux binaires sont installés et exécutables avec `test -x "$HOME/.local/bin/tacet" && test -x "$HOME/.local/bin/tacet-daemon"` (adaptez le chemin si vous avez utilisé un préfixe personnalisé), ou lancez `tacet init --check` dans un dépôt. Le daemon n'accepte pas d'option `--help` : il valide son environnement et démarre directement.

## 3. Configurer la clé API, GitHub CLI et `tacet init`

### CLI interactive et dépôts

Dans le dépôt, copiez le modèle d'environnement, réservez-le au propriétaire et remplacez la clé factice :

```bash
cp .env.example .env
chmod 600 .env
# modifiez .env et renseignez votre vraie clé dans TACET_API_KEY
```

Lancez le contrôle hors-ligne et l'initialisation locale :

```bash
tacet init --check
tacet init
```

`tacet init` crée `.tacet/config.json` avec `dry_run=true` par défaut et maintient `.gitignore` couvrant `.tacet/` et `.env`. `--json` produit le rapport lisible par machine. Tant que le dry-run est actif, `tacet task --push` et `tacet task --pr` sont refusés ; désactivez-le explicitement avec `tacet init --no-dry-run` dans le dépôt où vous autorisez les mutations distantes. Sur les dépôts non-Cargo, `.tacet/config.json` peut aussi contenir un tableau optionnel `checks` (`[{"name":"lint","program":"npm","args":["run","lint"]}]`) de vérifications directes sans shell utilisées par `tacet task` ; sans `Cargo.toml` ni vérifications configurées, les vérifications sont signalées comme ignorées avec une raison explicite.

Pour les fonctions GitHub, installez `gh` et lancez `gh auth login`. Un `gh` absent ou non authentifié n'est qu'un avertissement dans `tacet init`.

### Fichier d'environnement du daemon

Le service utilisateur systemd lit un fichier d'environnement réservé au propriétaire. Partez du modèle :

```bash
mkdir -p "$HOME/.config/tacet"
cp deploy/tacet.env.example "$HOME/.config/tacet/tacet.env"
chmod 600 "$HOME/.config/tacet/tacet.env"
# modifiez le fichier et remplacez TACET_API_KEY=your_api_key_here
```

Le modèle ne définit que `TACET_API_BASE_URL`, `TACET_API_KEY`, `TACET_MODEL` et `TACET_DAEMON_API_BIND`. Les chemins de données par défaut restent relatifs au dossier de travail du service (`%h`, votre dossier personnel) : la base, le jeton, la socket, l'instantané de santé et les planifications vivent donc dans `~/.tacet/`. La clé factice n'est pas une clé fonctionnelle. Ne commitez jamais ce fichier et ne collez pas sa clé dans des logs, des issues ou un chat.

## 4. Démarrer le daemon

### Essai au premier plan

Depuis votre dossier personnel (le même dossier de travail que le service utilisateur) :

```bash
cd "$HOME"
tacet-daemon
```

Arrêtez-le avec `Ctrl-C` (`SIGINT`) ou `SIGTERM`. Les logs sont des JSON structurés sur stderr.

### Service utilisateur systemd

L'unité d'exemple `deploy/tacet-daemon.service` suppose le préfixe d'installation par défaut `~/.local/bin`. Si vous avez utilisé un préfixe personnalisé, mettez à jour `ExecStart` avant de l'activer.

```bash
mkdir -p "$HOME/.config/systemd/user"
cp deploy/tacet-daemon.service "$HOME/.config/systemd/user/tacet-daemon.service"
systemctl --user daemon-reload
systemctl --user enable --now tacet-daemon
systemctl --user status tacet-daemon
```

L'unité définit `WorkingDirectory=%h`, charge `EnvironmentFile=%h/.config/tacet/tacet.env`, redémarre en cas d'échec (`Restart=on-failure`), s'arrête proprement avec `SIGTERM` et un délai de 20 secondes, applique `UMask=0077` et envoie stdout/stderr au journal systemd. Elle ne contient aucun secret ni chemin absolu personnel (`%h` se développe en votre dossier personnel).

Si le service utilisateur s'arrête à la déconnexion, activez le lingering pour qu'il continue sans session active (cela peut demander les droits administrateur) :

```bash
loginctl enable-linger "$USER"
```

Consultez les logs et gardez l'usage du journal borné via la configuration de journald :

```bash
journalctl --user -u tacet-daemon -f
journalctl --user -u tacet-daemon -n 100
journalctl --disk-usage
# facultatif : journalctl --vacuum-size=200M
```

Les tâches lancées par l'API héritent du dossier de travail du service (`%h`). Pour utiliser `POST /v1/tasks`, pointez `WorkingDirectory` de l'unité vers votre dépôt Git et lancez `tacet init --no-dry-run` dedans (uniquement si vous autorisez push/PR distants). Pour un service système sous un compte non-root dédié, suivez la section 2 du [guide d'exploitation](OPERATIONS.md).

## 5. Jeton d'API, appairage de session et panneau web local

Au premier démarrage, sauf si `TACET_DAEMON_API_TOKEN` est défini dans le fichier d'environnement, le daemon génère un jeton aléatoire dans `~/.tacet/api-token` en mode `0600`. Lisez-le localement pour générer un code d'appairage du panneau ou appeler l'API comme client CLI :

```bash
cat "$HOME/.tacet/api-token"
```

Ne collez jamais le jeton dans des logs, des URL ou des issues publiques. Ouvrez le panneau web local dans un navigateur sur la même machine :

```
http://127.0.0.1:7878/
```

Le panneau ne stocke jamais le jeton statique. Générez un code d'appairage à usage unique et à durée limitée avec le jeton Bearer local, puis saisissez le `code` renvoyé dans le dialogue « Session » du panneau et cliquez sur **S'appairer** :

```bash
TOKEN=$(cat "$HOME/.tacet/api-token")
curl -sS -X POST "http://127.0.0.1:7878/v1/auth/pairing-codes" \
  -H "Host: 127.0.0.1:7878" \
  -H "Origin: http://127.0.0.1:7878" \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{}'
```

L'échange pose un cookie de session `HttpOnly; SameSite=Strict` (`Secure` quand `TACET_DAEMON_API_PUBLIC_URL` est en HTTPS) ; les vues en lecture seule fonctionnent sans session. Le même dialogue liste les sessions actives avec des métadonnées bornées et permet de révoquer une session, toutes les sessions ou de se déconnecter. Les codes sont à usage unique, expirent après `TACET_DAEMON_API_PAIRING_TTL_SECS` (défaut 600 secondes) et les échecs d'appairage répétés sont verrouillés. L'API n'écoute que sur la boucle locale par défaut (`127.0.0.1:7878`). En cas d'exposition via un tunnel HTTPS comme Tailscale Serve, définissez `TACET_DAEMON_API_PUBLIC_URL` sur cette origine publique exacte dans le fichier d'environnement. Voir le README et le [guide d'exploitation](OPERATIONS.md) pour la liste complète des routes et des vues du panneau.

## 6. Mise à jour

Les données sous `~/.tacet/`, `~/.config/tacet/tacet.env` et un éventuel `~/.env` ne sont pas modifiées par les mises à jour. Sauvegardez d'abord la base SQLite si elle compte (voir [guide d'exploitation](OPERATIONS.md), section 4).

### Mise à jour vérifiée (`tacet update`)

Les tags de version publient une archive par cible Linux :

- `tacet-x86_64-unknown-linux-gnu.tar.gz`
- `tacet-aarch64-unknown-linux-gnu.tar.gz`

Chaque archive contient `tacet` et `tacet-daemon`, et un seul fichier `SHA256SUMS` couvre les deux archives. Avec `tacet` déjà installé (depuis un dépôt via `scripts/install.sh` ou extrait d'une archive de version), mettez à jour les deux binaires en place :

```bash
tacet update --check    # contrôle en lecture seule d'une version plus récente
tacet update            # télécharge, vérifie SHA256SUMS, remplace les deux binaires
tacet update --rollback # restaure les binaires précédents tacet et tacet-daemon
systemctl --user restart tacet-daemon
systemctl --user status tacet-daemon
```

`tacet update` choisit l'archive correspondant à l'architecture courante (`x86_64` ou `aarch64` ; les autres architectures échouent avec un message clair), vérifie l'archive avec `SHA256SUMS` et installe `tacet-daemon` à côté du binaire `tacet` en cours d'exécution. Les binaires précédents sont conservés sous `tacet.bak` et `tacet-daemon.bak` ; `--rollback` restaure les deux ensemble. Redémarrez le daemon après une mise à jour ou un rollback pour qu'il charge les nouveaux binaires. Il n'y a pas de mise à jour automatique en arrière-plan : les mises à jour sont des commandes explicites. Pour installer une version manuellement, téléchargez l'archive et `SHA256SUMS` depuis la release GitHub, vérifiez avec `sha256sum -c SHA256SUMS --ignore-missing` dans le dossier de téléchargement, puis extrayez les deux binaires dans `~/.local/bin`.

### Depuis un dépôt Git

```bash
cd tacet
git pull --ff-only
sh scripts/install.sh --check
sh scripts/install.sh
systemctl --user restart tacet-daemon
systemctl --user status tacet-daemon
```

## 7. Windows via WSL

Windows est pris en charge via WSL2 avec une distribution Linux (Ubuntu sert de référence). La cible Linux reste la seule plateforme prise en charge : les releases sont des binaires Linux (`x86_64` ou `aarch64`) et il n'existe pas de build natif Windows.

1. Depuis PowerShell élevé sous Windows, installez WSL2 avec Ubuntu puis ouvrez le shell Ubuntu :

   ```powershell
   wsl --install -d Ubuntu
   ```

2. Activez systemd dans WSL. Ajoutez ceci à `/etc/wsl.conf` dans le shell Ubuntu :

   ```ini
   [boot]
   systemd=true
   ```

   Lancez ensuite `wsl --shutdown` depuis PowerShell, rouvrez Ubuntu et vérifiez le gestionnaire utilisateur avec `systemctl --user is-system-running`. Si le service utilisateur s'arrête à la fermeture du terminal, lancez `loginctl enable-linger "$USER"`.

3. Compilez et installez dans WSL sur le système de fichiers Linux (par exemple dans le dossier personnel WSL, pas sous `/mnt/c`, pour des permissions fiables et de bonnes performances Cargo). Suivez les sections 2 à 5 dans le shell WSL : clonez le dépôt, lancez `sh scripts/install.sh`, créez `~/.config/tacet/tacet.env`, installez `deploy/tacet-daemon.service` et démarrez le service utilisateur. Les archives Linux `x86_64`/`aarch64` publiées peuvent aussi être extraites ou mises à jour sur place avec `tacet update`.

4. Ouvrez le panneau local depuis le navigateur Windows à `http://127.0.0.1:7878/` ; WSL2 relaie les ports de la boucle locale vers Windows par défaut, tandis que le daemon n'écoute toujours que sur la boucle locale. Les ressources du panneau sont compilées dans `tacet-daemon`, sans dépendance Node/npm.

5. Pour un accès téléphone ou distant, faites tourner Tailscale dans l'environnement WSL/Linux et exposez l'écouteur local avec `Tailscale Serve` (tailnet HTTPS privé), en définissant `TACET_DAEMON_API_PUBLIC_URL` sur cette origine HTTPS exacte dans `~/.config/tacet/tacet.env` comme à la section 5. Gardez `TACET_DAEMON_API_BIND` sur la boucle locale.

6. `tacet update` choisit l'archive Linux correspondant à l'architecture WSL (`x86_64` ou `aarch64`), vérifie `SHA256SUMS`, remplace les deux binaires et accepte `--rollback` comme à la section 6. Redémarrez ensuite le service utilisateur.

## 8. Application desktop (Windows, macOS, Linux)

Chaque release GitHub taguée publie également des installateurs desktop Tauri natifs aux côtés des archives Linux CLI/daemon et du fichier `SHA256SUMS` :

- **Linux** : paquets `.AppImage` et `.deb`.
- **macOS** : image disque `.dmg`.
- **Windows** : installateurs `.msi` et `.exe` (NSIS).

Téléchargez l'installateur correspondant à votre système depuis la page GitHub Releases, vérifiez son empreinte dans `SHA256SUMS`, puis installez-le normalement. Les installateurs desktop embarquent `tacet-daemon` comme binaire sidecar à côté de l'application : le mode local fonctionne dès le premier lancement sans installation CLI séparée.

### Connexion à un daemon local

Par défaut, l'application desktop se connecte au daemon local sur la boucle locale `http://127.0.0.1:7878` (modifiable via `TACET_DASHBOARD_API_URL` vers une autre adresse locale). Quand l'adresse configurée est locale, le lancement de l'application démarre automatiquement le daemon embarqué (sans dupliquer un daemon déjà actif) et s'authentifie en local. Si le daemon s'arrête ou redémarre, l'application réessaie la vérification de santé avec un backoff borné et se reconnecte automatiquement ; vous pouvez aussi cliquer sur le badge hors ligne pour réessayer ou utiliser **Démarrer le serveur local** dans les Réglages (ou **Démarrer Tacet** dans l'assistant de bienvenue). Si vous avez installé `tacet-daemon` manuellement (ou dans WSL2 sous Windows, qui relaie `127.0.0.1:7878`), l'application le trouve aussi dans `~/.local/bin` ou dans le `PATH` ; vous pouvez alors appairer la session avec un code d'appairage à usage unique généré via `/v1/auth/pairing-codes` (voir section 5).

### Connexion à un daemon distant sur VPS via Tailscale Serve

Pour piloter un `tacet-daemon` hébergé sur un VPS Linux sans ouvrir aucun port public :

1. Sur le VPS, conservez `TACET_DAEMON_API_BIND=127.0.0.1:7878` et exposez-le en HTTPS privé avec `Tailscale Serve` (`tailscale serve --bg http://127.0.0.1:7878`).
2. Définissez `TACET_DAEMON_API_PUBLIC_URL` dans `~/.config/tacet/tacet.env` sur le VPS avec cette origine HTTPS exacte (par exemple `https://tacet.example.com`) puis redémarrez `tacet-daemon`.
3. Sur votre ordinateur (connecté au même Tailnet), ouvrez l'application desktop Tacet, saisissez l'URL `https://` du daemon distant dans les paramètres de connexion (le schéma `http://` en clair est refusé hors boucle locale), puis appairez la session avec un code d'appairage à usage unique généré sur le VPS.

## 9. Désinstallation et sauvegarde

Arrêtez et retirez le service utilisateur, les binaires et éventuellement les données locales :

```bash
systemctl --user disable --now tacet-daemon
rm -f "$HOME/.config/systemd/user/tacet-daemon.service"
systemctl --user daemon-reload
rm -f "$HOME/.local/bin/tacet" "$HOME/.local/bin/tacet-daemon"
```

Uniquement après avoir sauvegardé ce qui vous est utile, supprimez les dossiers de configuration et de données :

```bash
rm -rf "$HOME/.tacet" "$HOME/.config/tacet"
```

Pour la sauvegarde SQLite en ligne, la restauration guidée (`tacet restore`), les limites de rétention et le dépannage logs/santé, utilisez le [guide d'exploitation](OPERATIONS.md).

## 10. Limites connues

- **Cible du daemon et client desktop** : le script d'installation, l'unité utilisateur systemd et les archives précompilées `tacet`/`tacet-daemon` ciblent Linux (et Windows via WSL2, section 7). L'application desktop Tauri est packagée nativement pour Linux (`.AppImage`/`.deb`), macOS (`.dmg`) et Windows (`.msi`/`.exe`) et se connecte à un daemon local ou distant (section 8).
- **API limitée à la boucle locale** : l'API HTTP et le panneau web écoutent sur la boucle locale (`127.0.0.1`) et refusent les binds ou origines non locaux. Un accès distant demande votre propre tunnel ou proxy, comme `Tailscale Serve`.
- **Risque de l'outil shell local** : l'outil `run_shell` exécute des commandes sur la machine avec délais et garde-fous. Utilisez un compte non-root dédié, relisez les prompts avant de lancer des tâches non surveillées, et n'exposez pas l'agent à des entrées non fiables sans supervision.
- **Pas d'application mobile native** : le panneau web est une PWA installable servie par le daemon dans un navigateur ; il n'existe pas d'application native séparée.
- **Mises à jour explicites uniquement** : `tacet update` est manuelle (pas de mise à jour automatique en arrière-plan) ; les binaires de version et `SHA256SUMS` sont publiés à chaque tag de version, et la décision de release v1.0 reste distincte.
- **Droits du service utilisateur** : le service systemd utilisateur tourne avec votre compte. Pour un utilisateur de service dédié avec un isolement plus strict, suivez le [guide d'exploitation](OPERATIONS.md).

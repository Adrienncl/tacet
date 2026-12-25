# Tacet

> 🇬🇧 **English version**: [README.md](README.md)

[![Statut : En développement](https://img.shields.io/badge/Statut-En%20d%C3%A9veloppement%20(pr%C3%A9--v1.0)-yellow.svg)](ROADMAP.md)
[![Licence : Apache-2.0](https://img.shields.io/badge/Licence-Apache--2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](Cargo.toml)

**Un orchestrateur d'agents autonomes en Rust, sobre en quota et à contexte silencieux — construit au-dessus de vos abonnements et CLI LLM existants.**

> **En cours de développement (pré-v1.0) :** Tacet est en développement actif et n'est pas encore prêt pour la production. Les briques de base sont en place et testées (CLI, daemon, panneau web, persistance SQLite, outils sandboxés, drivers CLI d'abonnement, approbations d'outils interactives, releases deux binaires), tandis que la validation sur appareils réels/VPS et le tag de release final restent à réaliser. Suivez l'avancement dans [ROADMAP.md](ROADMAP.md).

*En musique, « Tacet » indique qu'un instrument garde le silence.*  
La plupart des développeurs paient déjà des abonnements IA (Claude Max, Gemini, ChatGPT, opencode Go) et utilisent leurs CLI habituels (`claude`, `codex`, `agy`, `opencode`). **Tacet** est la couche d'autonomie contrôlée au-dessus : il exécute le travail déterministe en Rust natif à zéro token (worktrees git, vérifications lint/tests, filtrage de logs, planification, audit SQLite), isole chaque étape pour qu'un contexte gonflé ne brûle jamais votre quota, et fait collaborer plusieurs agents de modèles différents sous validation humaine.

---

## Pourquoi Tacet ?

- **Vos abonnements, vos CLI** : pilote des CLI déjà authentifiés (`claude`, `codex`, `agy`, `opencode`) en mode headless avec flux JSON, annulation de tout l'arbre de processus et arrêt propre sur limite de quota — sans clé API séparée. Un driver `api` optionnel (même contrat `run`/events/annuler, sélectionnable via `TACET_DRIVER=api` ou un profil) couvre le 24/7 sans quota d'abonnement.
- **Collaboration multi-modèles** : faites tourner côte à côte des agents sur des abonnements différents (par exemple un modèle écrit le correctif et un autre le relit) via des artéfacts structurés et des worktrees isolés, sans polluer leurs contextes respectifs.
- **Autonomie contrôlée par défaut** : chaque tâche tourne sur une branche/un worktree git isolé (jamais `main`, jamais de force-push, jamais de fusion automatique), dans une sandbox Linux `bwrap` (dont `--unshare-net` pendant les tests), en mode dry-run par défaut, avec plafonds journaliers, arrêt d'urgence et journal d'audit SQLite caviardé.
- **Orchestration à contexte silencieux** : la préparation et les vérifications déterministes (`cargo fmt`, `clippy`, `test`, lecture d'issues, filtrage des sorties) tournent en Rust hors du LLM. Le bruit intermédiaire est archivé et purgé entre les tours.
- **Panneau Web local & PWA unifié** : interface React/Vite embarquée dans le daemon (partagée avec l'application desktop Tauri) servie sur loopback (`127.0.0.1:7878`) avec streaming SSE, suivi des tâches, vue quota, journal d'audit, arrêt d'urgence et validation humaine des PR — sans Node/npm au runtime.

---

## Architecture

```mermaid
flowchart LR
    User["CLI / Panneau Web (PWA) / Cron / Poller GitHub"] --> Daemon["Orchestrateur Tacet (Daemon + SQLite + Sandbox)"]
    Daemon --> Rust["Préparation & Checks Rust natifs (0 token)"]
    Daemon --> Drivers["Drivers CLI : claude, codex, agy, opencode"]
    Drivers -->|Artéfacts & diffs compacts| Daemon
    Daemon --> Audit["Audit SQLite caviardé / PR (Validation humaine)"]
```

Voir [docs/ARCHITECTURE.fr.md](docs/ARCHITECTURE.fr.md) ([EN](ARCHITECTURE.md)) pour le contrat d'architecture et [ROADMAP.md](ROADMAP.md) pour la feuille de route.

---

## Démarrage rapide

### Prérequis

- **Chaîne d'outils Rust** (stable, avec `rustfmt` et `clippy`). Aucune chaîne Node/npm n'est nécessaire.
- **Au moins un CLI LLM authentifié** dans le `PATH` (`claude`, `codex`, `agy` ou `opencode`).
- **Optionnel** : `gh` (GitHub CLI) pour lire les issues et ouvrir des PR ; `bwrap` (bubblewrap) sur Linux pour le sandboxing.

### 1. Vérifier l'environnement (`tacet init`)

`tacet init` fonctionne hors-ligne, détecte en priorité vos CLI d'abonnement déjà authentifiés, initialise `.tacet/config.json` (avec `dry_run: true` par défaut) et vérifie que `.gitignore` protège `.tacet/` et `.env` :

```bash
cargo run -p tacet-cli -- init
```

### 2. Lancer une tâche ou démarrer le daemon

```bash
# Lancer une tâche autonome dans une branche/un worktree isolé (commit local uniquement par défaut)
cargo run -p tacet-cli -- task "Corrige le test du parseur"

# Lancer une tâche depuis une issue GitHub et ouvrir une PR (nécessite de désactiver dry-run)
cargo run -p tacet-cli -- task --no-dry-run --pr "#73"

# Démarrer le daemon headless (socket Unix + API HTTP/SSE loopback + Panneau Web sur http://127.0.0.1:7878)
cargo run -p tacet-daemon

# Démarrer un chat interactif (session persistée dans SQLite)
cargo run -p tacet-cli

# Reprendre une session persistée
cargo run -p tacet-cli -- resume <session-id>

# Question rapide (one-shot)
cargo run -p tacet-cli -- ask "Résume ARCHITECTURE.md"

# Sonder les événements GitHub et inspecter ou exécuter la file de déclencheurs bornée
cargo run -p tacet-cli -- triggers poll --repo example/repo
cargo run -p tacet-cli -- triggers run --dry-run

# Rechercher dans les tours archivés ou résumer une session (lit TACET_DB_PATH ; sans clé API)
cargo run -p tacet-cli -- archive search "cargo test" --limit 10
cargo run -p tacet-cli -- archive summary <session-id> --json

# Restaurer une sauvegarde SQLite vérifiée (arrêter d'abord le daemon)
cargo run -p tacet-cli -- restore --backup backup.sqlite --database .tacet/tacet.sqlite
```

### 3. Driver API optionnel et emplacement du fichier `.env`

`tacet-daemon` préfère un CLI d'abonnement authentifié détecté même si `TACET_API_KEY` est défini. Pour forcer le driver `api` intégré compatible OpenAI, ajoutez `TACET_DRIVER=api` avec `TACET_API_KEY` (et éventuellement `TACET_API_BASE_URL` / `TACET_MODEL`) dans un fichier `.env`. Le daemon lit les fichiers `.env` dans cet ordre : `./.env` (répertoire de travail courant), `../../.env` (repli historique du dépôt), puis le `.env` du dossier personnel (`%USERPROFILE%\.env` sous Windows, `$HOME/.env` sous Unix). Les variables d'environnement du processus explicites priment sur tous les fichiers, et la première définition de chaque clé l'emporte. L'application desktop Tacet démarre le daemon depuis votre dossier personnel : placez donc la configuration du daemon desktop dans `%USERPROFILE%\.env` / `~/.env`. Gardez ce fichier accessible uniquement par son propriétaire et ne le committez jamais.

### 4. Installation sur VPS Linux / systemd

Pour une installation Linux complète (script d'installation, service utilisateur `systemd`, `tacet update` avec rollback et accès distant via Tailscale Serve), consultez :
- [Guide d'installation](docs/INSTALL.fr.md) (dont Windows via WSL2)
- [Guide d'exploitation (EN)](docs/OPERATIONS.md) (dont le timer de health-check automatisé)

Les tags de version publient des archives `tacet` + `tacet-daemon` pour Linux `x86_64` et `aarch64` avec `SHA256SUMS` ; `tacet update` vérifie l'archive de l'architecture courante, remplace atomiquement les deux binaires et `tacet update --rollback` restaure les deux binaires précédents.

---

## Fonctionnalités clés

### Tâches autonomes (`tacet task`)
- Refuse `main` et un `HEAD` détaché ; s'exécute sur une branche ou un worktree isolé.
- Accepte un prompt libre, `#<issue>` ou une URL d'issue GitHub.
- Exécute automatiquement les vérifications du projet (`cargo fmt`, `cargo clippy`, `cargo test` pour les dépôts Cargo, ou des `checks` structurés dans `.tacet/config.json`) avec boucle de réparation bornée (`--max-retries`).
- Ne committe que les fichiers modifiés pendant le tour ; bloque `.env`, `.tacet/` et tout contenu ressemblant à un secret.
- Sérialise les exécutions concurrentes par branche avec un verrou OS (`.tacet/locks/`) et donne aux checks Cargo un répertoire cible partagé (`.tacet/cargo-target`, surcharge `TACET_SHARED_TARGET_DIR`) avec des jobs de compilation plafonnés par défaut (`TACET_MAX_BUILD_JOBS`, défaut `min(CPU, 2)`).
- Borne chaque exécution par un plafond explicite de tokens par tâche (`TACET_TASK_MAX_TOKENS_PER_TASK`, défaut `250000`, `0` désactive) en plus des plafonds journaliers (`TACET_TASK_MAX_RUNS_PER_DAY`, `TACET_TASK_MAX_TOKENS_PER_DAY`) ; le dépassement échoue en `task_budget_exceeded` avant les appels d'outils suivants.
- Ne pousse ni n'ouvre de PR sans demande explicite (`--push` / `--pr`) et dry-run désactivé, et **ne fusionne jamais automatiquement**.

### Panneau Web local & PWA
Servi directement par `tacet-daemon` sur `http://127.0.0.1:7878/` (loopback uniquement, CSP stricte, aucun asset externe) avec l'interface React/Vite unifiée partagée avec l'application desktop Tauri — 4 vues du quotidien (**Chat**, **Tâches & Routines**, **Mémoire & Outils**, **Réglages**) et un **Mode Développeur** optionnel (Équipe, Intégrité d'audit, Permissions, Arrêt d'urgence) :
- **Chat et sessions en direct** via SSE (`GET /v1/events`), avec interruption immédiate d'un tour.
- **Approbations d'outils interactives** : les outils mutants du daemon (`write_file`, `edit_file`, `run_shell`, `git`, `github`) attendent dans une file bornée (`GET /v1/approvals`, max 32, arguments caviardés) et apparaissent dans la zone **Approbations d'outils** du panneau avec compte à rebours et boutons **Approuver / Refuser** ; les décisions exigent le cookie de session appairée (jeton Bearer seul refusé), valent refus par défaut à l'expiration/l'interruption/l'arrêt, et sont auditées (`tool_approval_requested|approved|denied|expired`) avec mise à jour SSE (`tool_approval_requested|resolved`). Délai : `TACET_DAEMON_APPROVAL_TIMEOUT_SECS` (défaut 120 s, max 3600, `0` désactive).
- **Appairage et révocation de session** : les écritures du panneau utilisent un code d'appairage à usage unique et durée limitée échangé dans Réglages contre un cookie de session `HttpOnly; SameSite=Strict` (`Secure` derrière `TACET_DAEMON_API_PUBLIC_URL` en HTTPS), jamais le jeton statique dans le stockage du navigateur, avec déconnexion dans Réglages ; la liste et la révocation d'une ou de toutes les sessions restent disponibles via l'API `/v1/auth/sessions` et `/v1/auth/sessions/revoke`.
- **Panneau latéral navigateur isolé (opt-in)** : chaque agent peut disposer d'un espace navigateur borné avec son propre profil isolé en `0700` (`TACET_BROWSER_PROFILES_DIR`, défaut `.tacet/browser-profiles`), un aperçu en direct (frames/état via SSE `GET /v1/events` et `GET /v1/browser/sessions/{agent}/events`), des onglets avec permission explicite par onglet pour l'agent (refusée par défaut) et un bouton **Prendre la main / Rendre la main** qui bloque les actions agent pendant la prise de contrôle humaine. La navigation et les téléchargements suivent `.tacet/browser-network.json` / `TACET_BROWSER_NETWORK_POLICY`, les actions navigateur sont auditées, et la fermeture, l'arrêt d'urgence ou l'arrêt du daemon supprime proprement le profil isolé (`/v1/browser/sessions*`). Les contrôles humains (actions humaines, prise de main/retour à l'agent, changement de permission par onglet) exigent un cookie de session appairée et refusent le jeton Bearer statique seul.
- **Tâches & Routines et validation de PR** : lancez des tâches, suivez les diffs et vérifications, créez et modifiez des **routines guidées** (`/v1/routines`) avec étapes ordonnées, déclencheur configuré (manuel/cron/événement), coéquipier cible optionnel et points d'arrêt d'approbation humaine qui attendent dans la file d'approbations existante (refus par défaut à l'expiration ou au refus), exécutez-les en arrière-plan avec historique (`/v1/routines/{id}/runs`), consultez le planning cron UTC (`GET /v1/planning`) et déclenchez la validation humaine explicite (`POST /v1/prs/{number}/validate`).
- **Mémoire, outils et réglages** : gérez la mémoire long terme (`/v1/memory`), inspectez les CLI d'abonnement détectés et leurs quotas (`/v1/drivers`), consultez les réglages actifs (`GET /v1/settings`, sans secret ni chemin) et voyez dans les Réglages pourquoi le driver actif a été choisi (« CLI détecté », « Forcé par TACET_DRIVER=api », profil configuré ou choix enregistré) ; basculer entre les CLI détectés et `api` est persisté comme profil de driver réservé et s'applique aux tours suivants. Les Réglages proposent aussi un modèle par défaut par fournisseur choisi parmi les modèles détectés automatiquement des CLI (avec un catalogue de repli, `PUT /v1/settings/drivers/{kind}/default-model`) ; l'ordre de résolution est modèle explicite d'agent > défaut du fournisseur > automatique du CLI, et les CLI non détectés affichent une consigne d'installation au lieu d'un quota inconnu. Les connecteurs guidés du quotidien (`/v1/connectors`) activent Email, Calendrier, Fichiers locaux ou un serveur MCP personnalisé par agent avec fichiers d'identifiants isolés `0600`, vérification de statut sans secret, audit caviardé et révocation en un clic.
- **Garde-fous des connecteurs** : chaque activation lie un connecteur à un seul agent ; les configurations MCP par agent sous `.tacet/connectors/agents/` ne sont chargées que pour cet agent, les `env` sensibles des connecteurs personnalisés restent absents des réponses API/SSE/audit, et la révocation supprime les métadonnées et le fichier isolé.
- **Coéquipiers généralistes du quotidien & fils de groupe (`@mention`)** : depuis **Chat**, créez et gérez des coéquipiers généralistes (`research`, `inbox`, `monitor`, `synthesis`, `ops` ou `generalist`) avec description, `memory_scope` dédié, plafond de quota et `permissions` scoped ; les profils restent compatibles avec `dev`/`reviewer`/`ops` dans `.tacet/agents/*.json`. Mentionnez un coéquipier avec `@nom` dans une session partagée pour router le tour vers lui, enregistrer des artéfacts de relais structurés (`from_agent`, `to_agent`, artéfacts, rapport borné) exposés par `GET /v1/sessions/{id}/handoffs`, et afficher le coéquipier qui a répondu. CRUD des profils : `GET|POST /v1/agents`, `GET|PUT|DELETE /v1/agents/{name}` et modèles prêts à l'emploi via `GET /v1/agents/presets` ; la mémoire peut être isolée par `scope` (`GET /v1/memory?scope=...`, `scope` optionnel à la création/mise à jour/purge).
- **Modèles de bots IA en 1 clic & profil simplifié** : la vue **Bots IA** propose une galerie responsive en deux colonnes et une feuille de création en un clic avec quatre modèles du quotidien (Notes & Réunions, Voyages & Admin, Recherche Web, Assistant Code), un nom et une mission personnalisés optionnels, et les abonnements CLI détectés en premier (aucune saisie de clé API). Chaque bot dispose d'un profil en langage clair pour modifier ses instructions, ses applications autorisées (Mail, Calendrier, Web, Notes, Fichiers) et sa mémoire longue durée scopée avec ajout/suppression/purge en un clic, plus un tiroir **Options avancées** replié pour changer d'abonnement, suivre le relais quota et vérifier l'isolation locale ; la création reste fonctionnelle hors ligne ou si l'endpoint agents est indisponible.
- **Mode Développeur (Équipe, Audit, Permissions & Arrêt d'urgence)** : consultez les profils `.tacet/agents/*.json` (`dev`/`reviewer`/`ops` et rôles généralistes) et la consommation quotidienne par agent (`GET /v1/team`), arrêtez un agent (`POST /v1/agents/{name}/stop`) ou toute l'équipe (`POST /v1/team/stop`), éditez `.tacet/permissions.json` (`PUT /v1/permissions`), parcourez les événements d'audit SQLite caviardés avec vérification de la chaîne SHA-256 (`GET /v1/audit/integrity`), et déclenchez/réinitialisez l'arrêt d'urgence persistant. Un relecteur doit utiliser un driver et un modèle différents de l'auteur, et `.tacet/permissions.json` (ou les `permissions` intégrées au profil) accepte des listes d'outils strictes par agent/rôle qui refusent explicitement si elles sont absentes.
- **Export d'audit, archives et déclencheurs (API & CLI)** : l'export JSON déterministe de l'audit (`GET /v1/audit/export`), la recherche bornée dans les archives (`GET /v1/archive/search`), les résumés déterministes de session (`GET /v1/sessions/{id}/summary`) et le statut lecture seule des sources de déclencheurs (`GET /v1/triggers`) restent disponibles via l'API `/v1/*` du daemon et la CLI (`tacet archive search|summary`, `tacet triggers status|poll|run`), avec extraits/compteurs bornés uniquement et jamais de payload brut d'outil archivé.
- **Cartes de chat riches & bibliothèque de fichiers** : les réponses affichent des cartes de fichiers/artéfacts avec aperçu et téléchargement, des cartes de progression en direct pour les tours et tâches en cours, des cartes d'approbation intégrées avec compte à rebours (décision humaine explicite, jamais d'approbation automatique), un sélecteur d'étapes compact au-dessus du champ de saisie pendant un travail multi-étapes, les événements techniques repliés par défaut derrière un bouton discret, et une vue **Fichiers** dédiée agrégeant les artéfacts de relais, résumés de session, archives et notes des bots avec recherche et filtres par type.
- **PWA installable et entrée mobile** : manifest avec icônes PNG/maskable/apple-touch, `display: standalone`, thème clair/sombre neutre (Auto/Clair/Sombre) avec rail d'icônes fin, barre latérale avec recherche et barre d'onglets mobile, service worker de shell hors-ligne (`tacet-shell-v4`) qui ne met jamais en cache `/v1/*` ni SSE, mise en page responsive zones sûres/tactile et raccourci PWA `/?action=new-task` qui ouvre directement la vue Tâches ; installation sur iOS/Android via un Tailnet privé (`Tailscale Serve`), avec approbation ou refus des outils en attente depuis le téléphone derrière la session appairée.

### Déclencheurs & garde-fous d'outils
- **Réveils multi-sources** (`tacet triggers status|poll|run`) : sonde les issues `ready`, commentaires de PR et CI en échec via `gh` (ou un snapshot hors ligne) ainsi que les sources par polling/événements locaux définies sous `sources` dans `.tacet/triggers.json` — emails entrants (snapshots), événements calendrier à venir, changements de fichiers locaux surveillés et veille de pages web (`--source github|email|calendar|local_files|web_watch`, snapshots locaux ou polling HTTP borné, sans écouteur webhook). Déduplique dans une file bornée, applique les règles/politiques d'action et budgets par source, route les réveils via les profils `.tacet/agents/*.json` correspondants (`--agent` nom, driver/modèle/rôle) et le `session_id` déterministe optionnel (le lancement par défaut historique est consigné dans l'audit si aucun profil ne correspond), expose un résumé lecture seule des sources/statuts via `tacet triggers status` et l'API daemon `GET /v1/triggers`, consigne les résultats dans l'état caviardé `.tacet/triggers-state.json` et l'audit SQLite, puis draine en FIFO avec timeouts par étape, nettoyage des groupes de processus et conservation des déclencheurs restants.
- **Recherche d'archives et résumé de session** (`tacet archive search|summary`) : recherche les tours archivés par texte littéral, session et plage de dates Unix avec limites/extraits bornés, ou affiche un résumé déterministe borné des messages permanents d'une session (`--json` disponible) ; aucun payload archivé brut ni appel modèle.
- **Restrictions réseau et limites par appel** : `http_fetch` n'autorise par défaut que les adresses publiques (loopback, privé, link-local/métadonnées, multicast et réservé refusés), configurables via `.tacet/tool-network.json` ou `TACET_TOOL_NETWORK_POLICY`, avec timeout 10 s, 5 redirections et réponse plafonnée à 256 Kio. Les serveurs MCP de `.tacet/mcp.json` utilisent par défaut `network: "none"` sous `bwrap --unshare-net` et appliquent `timeout_ms` et `max_response_bytes` (256 Kio par défaut, 4 Mio maximum).
- **Quotas anti-boucle & coupure automatique** : des plafonds stricts par tour bornent le temps réel (`TACET_MAX_TURN_SECS`, défaut 300), les appels réseau (`TACET_MAX_NETWORK_CALLS`, comptant `http_fetch` et les outils MCP `network: "host"`, défaut 10) et les retries automatiques (`TACET_MAX_RETRIES`, défaut 1 ; `0` désactive les plafonds temps/réseau comme documenté). Atteindre un plafond annule proprement le travail en cours, arrête tout nouvel appel outil/modèle, inscrit le marqueur `TACET_BUDGET_EXCEEDED` dans le journal d'audit du daemon et l'audit des tâches CLI, et renvoie une erreur typée `budget_exceeded` bornée au lieu de boucler. Les plafonds effectifs figurent dans le résumé de configuration de démarrage sans secret et dans `GET /v1/settings`.

### Passerelles & Dashboard Desktop
- **Dashboard desktop Tauri 2** (`tacet-dashboard`) : client desktop en lecture seule connecté à l'API HTTP/SSE loopback du daemon.
- **Passerelles Telegram & Discord** (`tacet-telegram`, `tacet-discord`) : ponts de messagerie **en lecture seule** sur liste blanche via la socket Unix du daemon. Chaque message texte autorisé reçoit un court avis borné en lecture seule et une vérification de santé du daemon en lecture seule ; les bots ne créent jamais de session, de tour, de tâche ni de PR, n'exigent aucun jeton d'écriture de l'API du daemon et conservent la persistance atomique de l'état/offset. Toute écriture passe par le panneau web derrière sa session appairée (ou un jeton API Bearer explicite).

---

## Sécurité & Garanties

Les garanties de sécurité sont appliquées en Rust et au niveau du système, jamais laissées au LLM :

- **Sandboxing** : isolation Linux `bwrap` avec allowlist d'environnement et `--unshare-net` pendant l'exécution des tests ; les serveurs MCP stdio sont isolés du réseau par défaut.
- **Restrictions réseau & limites d'outils** : `http_fetch` refuse les plages d'adresses restreintes (loopback, privé, link-local/métadonnées, multicast, réservé) sauf autorisation explicite, plafonne réponses et redirections et valide chaque adresse résolue.
- **Garde-fous Git & GitHub** : refus strict des commits sur `main`, des force-push et des mutations distantes non demandées. Mode dry-run actif par défaut.
- **API loopback uniquement** : `tacet-daemon` refuse toute écoute non-loopback, vérifie les en-têtes `Host`/`Origin` (loopback ou URL publique configurée), protège les routes d'écriture par un jeton Bearer comparé en temps constant (fichier `0600`) pour l'API/CLI et appaire le panneau via des codes à usage unique échangés contre des cookies de session `HttpOnly; SameSite=Strict` avec révocation individuelle/globale et verrouillage après échecs. Les décisions d'approbation d'outils n'acceptent que le cookie de session appairée, jamais le seul jeton Bearer.
- **Persistance sans secret & audit infalsifiable** : journaux d'audit, instantanés de santé, flux SSE et rapports JSON caviardent les secrets et ne stockent jamais de clés API ni de jetons ; le journal d'audit est une chaîne de hachage SHA-256 vérifiable via `GET /v1/audit/integrity` et exportable de façon déterministe via `GET /v1/audit/export`.
- **Garde de confidentialité automatique** : `sh scripts/privacy-guard.sh` tourne en CI pour bloquer les fichiers `.env`, chemins personnels, IP privées, motifs de jetons/clés, identifiants Bearer en dur et valeurs de cookies de session (la rotation est documentée dans [docs/OPERATIONS.md](docs/OPERATIONS.md)).

Voir [SECURITY.md](SECURITY.md) pour la politique de sécurité et le signalement de vulnérabilités.

---

## Structure du Workspace

| Crate | Description |
|---|---|
| `crates/tacet-drivers` | Trait driver et implémentations (`claude`, `codex`, `agy`, `opencode`, optionnel `api`), quotas et profils multi-agents. |
| `crates/tacet-core` | Types métier, historique de session, métriques de tour et bus d'événements `EngineEvent`. |
| `crates/tacet-tools` | Outils Rust natifs (`read_file`, `write_file`, `edit_file`, `list_files`, `search_text`, `http_fetch`, `run_shell`, `git`, `github`) et client MCP stdio. |
| `crates/tacet-cli` | Binaire CLI : `init`, `task`, `queue`, `triggers`, `archive`, `ask`, `resume`, `models`, `eval`, `update`, `restore` et chat interactif. |
| `crates/tacet-daemon` | Daemon headless : socket Unix, API HTTP/SSE loopback, Panneau Web/PWA embarqué, planificateur cron UTC, poller GitHub et arrêt d'urgence. |
| `crates/tacet-store` | Persistance SQLite synchrone pour sessions, messages, archives, métriques, tâches, checkpoints, mémoire long terme, journal d'audit, sauvegardes vérifiées avant migration et restauration atomique. |
| `crates/tacet-dashboard` | Dashboard desktop Tauri 2 en lecture seule connecté à l'API HTTP/SSE loopback du daemon. |
| `crates/tacet-telegram` | Passerelle Telegram long-polling en lecture seule sur liste blanche via la socket Unix du daemon. |
| `crates/tacet-discord` | Passerelle Discord Gateway v10 WebSocket en lecture seule sur liste blanche via la socket Unix du daemon. |

---

## Vérifications

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
TACET_DAEMON_API_BIND=127.0.0.1:0 cargo test --workspace
TACET_REQUIRE_BWRAP_PROBE=1 cargo test -p tacet-tools --test attack_bench -- --nocapture
sh scripts/privacy-guard.sh
```

---

## Documentation & Contribution

- **Contrat d'architecture** : [docs/ARCHITECTURE.fr.md](docs/ARCHITECTURE.fr.md) ([EN](ARCHITECTURE.md))
- **Feuille de route** : [ROADMAP.md](ROADMAP.md)
- **Installation & exploitation** : [docs/INSTALL.fr.md](docs/INSTALL.fr.md) ([EN](docs/INSTALL.md)) · [docs/OPERATIONS.md](docs/OPERATIONS.md) · [docs/DOGFOODING.md](docs/DOGFOODING.md) · [docs/EVAL.md](docs/EVAL.md)
- **Contribution & règles** : [CONTRIBUTING.md](CONTRIBUTING.md) · [AGENTS.md](AGENTS.md)
- **Politique de sécurité** : [SECURITY.md](SECURITY.md)
- **Licence** : [Apache-2.0](LICENSE)

# ROADMAP — Tacet

**But final** : une **application desktop (Tauri) d'assistant personnel généraliste du quotidien**, installable et utilisable à terme sur **Windows, macOS et Linux — en local sur PC comme sur VPS** — utilisable tous les jours par n'importe qui (chat, mémoire personnelle, routines/rappels, recherche web, connecteurs mail/agenda/fichiers via MCP & skills, validation humaine avant toute action sensible), **avec un Mode Développeur optionnel** pour les utilisateurs avancés qui codent (dépôts Git, worktrees isolés, revue de PR inter-modèles, équipe d'agents). Chaque agent tourne sur **un abonnement déjà payé** (Claude Max, Gemini, opencode Go, ChatGPT — aucune clé API à acheter), ou sur une clé API en second chemin.

**Le point fort, en une ligne** : *ton abonnement, ton assistant personnel, sous ton contrôle — du quotidien jusqu'au code.* Le différenciateur n'est pas le moteur LLM (un utilisateur qui paie Claude Max ne veut pas racheter des tokens) mais **une vraie application locale-first, privée et contrôlée** sur des abonnements multiples.

> **Cap Produit** : le socle backend/daemon (Lots 0 à J), l'**UI React/Vite unifiée** (servie à la fois dans l'application desktop Tauri `tacet-dashboard` et comme PWA embarquée par `tacet-daemon`, en 4 vues : **Chat**, **Tâches & Routines**, **Mémoire & Outils**, **Réglages** + interrupteur **Mode Développeur**), le packaging desktop multi-OS (**Linux, macOS, Windows** en local ou connecté à un VPS) et les packs de démarrage de connecteurs du quotidien (Email, Calendrier, Fichiers) sont en place dans le code. Le **Lot L** (coéquipiers IA persistants, navigateur interactif isolé, fils multi-agents `@mention`, routines guidées, connecteurs guidés et déclencheurs multi-sources) est également **livré dans le code** ; avant de publier la **v1.0**, il reste à valider l'ensemble en conditions réelles (Phase 2 et Jalon Réel).

**Légende** : `[x]` en place dans le code (état au 23/12/2026) · `[~]` partiel · `[ ]` à faire.
Effort indicatif en jours de travail effectif (4–6 h/j). Un lot n'est fini que quand son **critère de sortie** passe.

## État acquis au 23/12/2026

- 9 crates : `tacet-core`, `tacet-cli`, `tacet-daemon`, `tacet-tools`, `tacet-store`, `tacet-dashboard`, `tacet-telegram`, `tacet-discord`, `tacet-drivers` (~93,5 k lignes Rust + UI React/TypeScript, plus de 600 tests).
- Moteur : contexte silencieux, budget de tokens, dédup des observations, compaction d'historique, `OutputVault`, annulation coopérative, plafonds anti-boucle par tour (temps réel `TACET_MAX_TURN_SECS`, appels réseau `TACET_MAX_NETWORK_CALLS`, retries `TACET_MAX_RETRIES`) avec coupure typée `TACET_BUDGET_EXCEEDED`.
- Outils : `read_file`, `write_file`, `edit_file`, `list_files`, `search_text`, `http_fetch` (politique réseau `.tacet/tool-network.json` / `TACET_TOOL_NETWORK_POLICY`, timeout 10 s, 5 redirections max, réponses plafonnées à 256 Kio, compté dans le quota réseau), `run_shell` (sandbox bwrap + allowlist d'env), `git` borné, `github` via `gh`, MCP stdio (réseau `none` par défaut sous `bwrap --unshare-net`, `network: "host"` compté dans le quota réseau, `timeout_ms` et `max_response_bytes` bornés), skills `.tacet/skills`, `read_skill`, `run_subagent`.
- Permissions `.tacet/permissions.json` (règles daemon + permissions strictes par agent/rôle, refus par défaut), approbation interactive des outils (CLI et panneau web via API/SSE, cookie appairé obligatoire, expiration 120 s par défaut, refus par défaut), `AGENTS.md` auto-chargé ; rôles `dev`/`reviewer`/`ops` par profil `.tacet/agents/*.json`, relecture inter-modèles distincte garantie.
- Daemon : socket Unix + **API HTTP loopback `127.0.0.1:7878`** + SSE, jeton Bearer statique API/CLI, appairage panneau à usage unique → cookie de session `HttpOnly`/`SameSite=Strict`/`Secure` (HTTPS public) avec liste, révocation et verrouillage après échecs, **sessions appairées persistantes en SQLite** (hash SHA-256 uniquement, migration v12, TTL glissant 30 jours configurable), **lien magique à usage unique** (`GET /v1/auth/magic?code=...` : consommation atomique, cookie de session, redirection `303` vers `/` avec `Cache-Control: no-store` et `Referrer-Policy: no-referrer`, émission de codes depuis une session appairée), sessions, tâches (`POST /v1/tasks`), recherche d'archives (`GET /v1/archive/search`) et résumés (`GET /v1/sessions/{id}/summary`), mémoire long terme (`/v1/memory`), audit SQLite avec export JSON et vérification d'intégrité (`/v1/audit/export`, `/v1/audit/integrity`), **arrêt d'urgence**, équipe (`GET /v1/team` avec consommation quotidienne par agent, arrêt par agent/global), planning et réglages en lecture seule (`/v1/planning`, `/v1/settings`), scheduler cron UTC + plafonds journaliers, notifications Telegram/Discord, health snapshot.
- **UI React/Vite unifiée (`tacet-dashboard` + PWA embarquée `tacet-daemon`)** : design system unifié (`crates/tacet-dashboard/ui/src/components/ui/` : boutons, cartes, champs, badges, en-têtes, états vides) et vues refondues en lecture + écriture en 4 vues (**Chat**, **Tâches & Routines**, **Mémoire & Outils**, **Réglages**) avec interrupteur **Mode Développeur** optionnel, double transport (IPC Tauri dans l'application desktop avec contrats d'écriture/arrêt d'urgence alignés sur l'API daemon + HTTP/SSE avec cookie de session appairée dans le navigateur), layout responsive mobile, chat SSE, sessions, tâches, équipe, planning, réglages, santé, audit, permissions, quota, mémoire, appairage/révocation, approbations d'outils en attente (approuver/refuser), arrêt d'urgence ; PWA installable servie par `tacet-daemon` (manifest, icônes, `display: standalone`, service worker `tacet-shell-v4` sans cache API/SSE, raccourci « Nouvelle tâche » et `/?action=new-task`).
- **Lot L livré (coéquipiers IA & postes de travail)** : navigateur interactif isolé par agent (profils `0700`, actions bornées, permissions par onglet refusées par défaut, prise de main humaine, politique réseau et audit, API/SSE/IPC + panneau latéral opt-in), coéquipiers généralistes et fils multi-agents `@mention` (rôles `generalist`/`research`/`inbox`/`monitor`/`synthesis`, presets, CRUD `/v1/agents`, handoffs structurés, mémoire scopée, migration v9), routines guidées avec checkpoints d'approbation humaine (`/v1/routines`, historique par routine, migration v9), connexion guidée aux applications avec isolation des identifiants par agent et révocation (`/v1/connectors`, fichiers `0600`/`0700`), déclencheurs multi-sources par polling email/calendrier/fichiers locaux/web watch (`/v1/triggers`, dédoublonnage, budgets par déclencheur et audit).
- **Finitions UI & desktop (23/12/2026)** : shell minimaliste et barre latérale allégée, thème slate-blue, templates de bots 1-clic et profils simplifiés, cartes de chat riches + bibliothèque de fichiers, avatars personnalisés ; auto-authentification silencieuse locale (jeton jamais stocké côté webview) ; appairage 1-clic (`tacet open` avec lien magique local, `tacet pair` avec QR code ASCII et section d'appairage mobile dans Réglages) ; installateur Windows signé dev et mise à jour en 1 clic (`tauri-plugin-updater`).
- **Drivers & ACP** : driver ACP générique (JSON-RPC 2.0 sur stdio, sandbox `bwrap`, permissions reliées à `ToolPermissionGate`), registre préférant le transport ACP (`claude-code-acp`, `codex-acp`, `opencode acp`, `agy-acp`) avec repli CLI explicite (`DriverTransport` `Auto`/`Acp`/`Cli`).
- **Packaging desktop multi-OS & CI de release** : bundling Tauri activé (`crates/tacet-dashboard/tauri.conf.json`, icônes multi-OS), workflow de release CI produisant les installateurs natifs Linux (`.AppImage`/`.deb`), macOS (`.dmg`) et Windows (`.msi`/`.exe`), installateur Windows dev signé `dev-latest` avec `latest.json` et `SHA256SUMS`, et guides d'installation desktop en local ou connecté à un VPS ([docs/INSTALL.md](docs/INSTALL.md) / [docs/INSTALL.fr.md](docs/INSTALL.fr.md)).
- **Connecteurs du quotidien (packs de démarrage & CLI)** : modèles MCP + skills prêts à l'emploi pour Email, Calendrier et Fichiers dans `templates/connectors/{email,calendar,files}`, commande CLI `tacet connectors list|install`, guides [docs/CONNECTORS.md](docs/CONNECTORS.md) / [docs/CONNECTORS.fr.md](docs/CONNECTORS.fr.md) et tests d'intégration du parseur (`crates/tacet-tools/tests/connectors_templates.rs`).
- `tacet task` : worktree/branche isolés, checks, boucle de retry bornée par `TACET_MAX_RETRIES`/`--max-retries`, commit, push/PR **opt-in**, ne fusionne jamais, rapport JSON ; plafonds par tâche (`TACET_TASK_MAX_TOKENS_PER_TASK`, défaut 250 000) et par jour (runs/tokens), verrou par branche (`.tacet/locks/`), cache Cargo partagé et jobs de compilation plafonnés.
- Déclencheurs GitHub (`tacet triggers status|poll|run`) : polling `gh` ou snapshot, dédoublonnage, file bornée, règles `.tacet/triggers.json`, routage par profil `.tacet/agents/*.json` (driver/modèle) et session persistée (`--session-id`, repli historique consigné), exécution FIFO bornée avec timeouts et audit persistant ; `tacet queue` pour les issues `ready`.
- Banc : `tacet eval` (21 tâches + 4 scénarios coding + 4 tâches contexte/tokens), `--mode compare`, seuils verts par driver/modèle dans `config/eval-thresholds.json` ([docs/EVAL.md](docs/EVAL.md)).
- Exploitation & validation v1.0 : `tacet init`, `scripts/install.sh`, service systemd utilisateur, guides INSTALL/OPERATIONS (FR/EN) dont WSL2 et desktop local/VPS, releases précompilées `tacet` + `tacet-daemon` x86_64/aarch64 avec `SHA256SUMS`, `tacet update` (vérifié, deux binaires, rollback), health-check automatique (`scripts/healthcheck.sh` + timer systemd utilisateur), sauvegardes SQLite vérifiées avant migration et avant restauration (5 récentes par base), restauration guidée atomique (`tacet restore`), rétention, runbook de validation Phase 2 & Jalon Réel ([docs/V1_VALIDATION.md](docs/V1_VALIDATION.md)) et script de pré-vérification d'hôte ([scripts/preflight-v1.sh](scripts/preflight-v1.sh)).
- Gateways Telegram et Discord en lecture seule (crates présents ; sonde de santé seule, aucune écriture).

**Le socle abonnement est en place** : le daemon privilégie un driver CLI d'abonnement détecté (ou `TACET_DRIVER`), la clé API restant le second chemin `api` optionnel.

---

## Définition de la v1.0 finale

**Principe de fermeture** : la **v1.0** est la version finale où **tous les lots de la liste fermée ci-dessous sont clos** (critère de sortie vérifié et plus aucune case `[~]` ou `[ ]` dans le périmètre v1). Aucun lot ne peut être ajouté à cette liste sans la rouvrir explicitement. Un besoin nouveau est soit un correctif nécessaire à un critère de sortie d'un lot existant, soit reporté après la v1.0.

La v1.0 couvre **12 lots** : le Lot 0, les Lots A à J et le Lot L. Le Lot K est explicitement hors v1 (voir [Hors v1 et non-objectifs permanents](#hors-v1-et-non-objectifs-permanents)).

### Liste fermée des 12 lots v1.0

Total des 12 lots : **68 cases** — **66 `[x]`**, **0 `[~]`**, **2 `[ ]`** (les 2 cases restantes sont les validations en conditions réelles des Lots D et E). Pour chaque lot, la ligne *En place dans le code / Reste à valider en réel* distingue l'implémentation constatée de ce qui reste à confirmer en conditions réelles.

#### Lot 0 — Drivers abonnement (socle)

Un **driver** = un CLI déjà authentifié sur la machine, piloté en mode headless, sortie JSON en streaming, permissions passées en flag, annulation propre. Tacet garde la boucle, le CLI fournit le modèle.

- [x] Couche `drivers` : un trait commun (`lancer`, `annuler`, `events`), implémentations `claude -p`, `codex exec`, `agy -p`, `opencode run`.
- [x] **Détection d'authentification** : `tacet init` scanne ce qui est déjà connecté (claude, codex, agy, opencode) et propose « démarrer avec Claude Max » — **jamais de champ clé API en premier**.
- [x] Plusieurs abonnements simultanés sur la même machine : un même utilisateur a Gemini + opencode Go → deux drivers actifs côte à côte, chacun sa config et son quota.
- [x] **Erreurs de quota** : parsing de la limite remontée par le CLI (rate limit / usage limit) → arrêt propre de la tâche, marqueur « quota épuisé, reprise après reset », jamais de retry en boucle.
- [x] Annulation : le bouton Arrêter tue le driver (processus enfant inclus), pas seulement le tour.
- [x] Les drivers sont aussi la base du **second chemin** : un driver `api` (le moteur Rust actuel, avec clé) reste utilisable pour du 24/7 sans quota d'abonnement.
- **En place dans le code / Reste à valider en réel** : les 6 points ci-dessus sont en place ; reste à exécuter le critère de sortie sur **au moins deux drivers d'abonnement réels** (validation couverte par les critères des Lots C et G).
- **Sortie** : `tacet task` sur une issue réelle tourne via un abonnement, sans clé API, sur **au moins deux drivers différents** (ex. opencode Go/DeepSeek + Gemini) ; un quota épuisé échoue proprement et se reprend au reset.

#### Lot A — Interface de pilotage

- [x] API daemon en écriture, jeton local, écoute loopback uniquement.
- [x] Panneau web : chat streaming SSE, création de session, suivi d'une tâche, Arrêt d'urgence.
- [x] Annulation d'un tour (`/interrupt`), arrêt d'urgence persistant.
- [x] Panneau : vue **permissions** (lire/éditer `.tacet/permissions.json`), vue **planning** (jobs cron, limites du jour, lecture seule), vue **réglages** (drivers, modèle, budget, plafonds, lecture seule).
- [x] Panneau : vue **quota** — l'état de chaque abonnement connecté (« session Claude Max : 40 % restant, reset dans 3 h »), en heures/quota, pas en dollars.
- [x] Règle : Telegram/Discord en **lecture seule** ; toute écriture passe par le panneau derrière sa session appairée.
- **En place dans le code / Reste à valider en réel** : les 6 points ci-dessus sont en place ; reste à exécuter le critère de sortie depuis le panneau.
- **Sortie** : depuis le panneau, créer une session, envoyer un prompt, interrompre, lancer une tâche, voir audit, quota et santé.

#### Lot B — Outils dépôt et GitHub

- [x] `write_file`, `edit_file`.
- [x] Outil `git` borné : worktree, branche, commit, push — jamais `main`, jamais de force-push (refus dans le code).
- [x] Outil `github` via `gh` : lire une issue, créer la PR liée, commenter.
- [x] Tests d'intégration « refus » : push sur `main`, force-push, commande hors allowlist.
- **En place dans le code / Reste à valider en réel** : les 4 points ci-dessus sont en place ; reste à exécuter le critère de sortie sur une issue réelle.
- **Sortie** : `tacet task` sur une issue réelle produit une PR liée, sans jamais toucher `main`.

#### Lot C — Boucle autonome issue → PR

- [x] `tacet task <issue|prompt>` : plan, code, fmt/clippy/test, commit, PR, rapport, retry borné.
- [x] Banc d'éval (`tacet eval`) ; comparaison à une baseline.
- [x] Les tâches passent par un **driver** (Lot 0), pas par la clé API.
- [x] **C.0 — seuil vert écrit** : 4 tâches du sujet contexte/tokens (`--suite context`), métriques (tokens/quota consommé par tâche, réussite, durée), seuil chiffré **par driver/modèle** dans `config/eval-thresholds.json` comparé par `tacet eval` (sortie lisible, code de sortie non nul si raté) ; le banc juge, tacet ne note pas son travail.
- [x] **Relecture par un agent d'un autre modèle** (ex. auteur DeepSeek → relecteur Gemini), prompt fixe, CI verte obligatoire.
- [x] Bouton **Valider** (accord humain) dans le panneau = seul chemin de fusion ; l'agent ne fusionne jamais seul.
- [x] File d'issues `ready` : prise **une par une**, arrêt si quota/budget dépassé ou pas de progrès, reprise après crash/reboot (idempotence).
- [x] Filet : plafond par tâche et par jour (quota ou tokens), bouton Arrêter qui tue session/tâche/driver, refus de tout push non demandé.
- **En place dans le code / Reste à valider en réel** : plafonds journaliers (`TACET_TASK_MAX_RUNS_PER_DAY`, `TACET_TASK_MAX_TOKENS_PER_DAY`), plafond explicite par tâche en tokens (`TACET_TASK_MAX_TOKENS_PER_TASK`, défaut 250 000, `0` désactive ; compteur dédié, échec `task_budget_exceeded` avant les outils, propagé par le daemon aux tâches API), plafonds par tour (temps, réseau, retries, étapes), arrêt des groupes de processus et push opt-in sont en place et testés ; reste à valider le critère des 5 issues `ready` d'affilée.
- **Sortie** : sur 5 issues `ready` d'affilée, PRs produites, CI + relecteur (autre modèle) verts, fusion uniquement après clic Valider, aucun dépassement de plafond.

#### Lot D — Mise en service

- [x] `tacet init` : clé LLM, `gh auth`, dry-run sans push.
- [x] `tacet init` **par détection** : drivers connectés d'abord, clé API en second chemin seulement.
- [x] `scripts/install.sh`, service systemd utilisateur, guides EN/FR.
- [x] Journal d'audit SQLite (rédigé), arrêt d'urgence.
- [ ] Parcours machine vierge testé de bout en bout (install → init → service → reboot → mission seule).
- **En place dans le code / Reste à valider en réel** : `init` par détection, installation, service systemd, guides et audit sont en place ; le **parcours machine vierge** de bout en bout n'est pas réalisé.
- **Sortie** : sur une machine vierge : `init` + service, une mission tourne seule via un abonnement, survit à un reboot, le journal est lisible, tout est annulable.

#### Lot E — Accès réel : PC + iPhone + Android

Le daemon n'écoute qu'en loopback. Il faut l'utiliser vraiment depuis un téléphone et un PC, sans ouvrir le port au monde.

- [x] **PWA** : `manifest.webmanifest`, icônes PNG/maskable/apple-touch, `display: standalone`, service worker (shell hors-ligne, pas de cache des réponses API/SSE), installation sur écran d'accueil iOS (Safari/Brave) et Android (Chrome), thème sombre.
- [x] **Accès distant** : `Tailscale Serve` (HTTPS Tailnet) devant `127.0.0.1:7878` ; option `TACET_DAEMON_API_PUBLIC_URL` + vérification `Host`/`Origin` pour le domaine Tailnet ; refus de toute bind non-loopback (déjà le cas) sauf via le proxy local.
- [x] **Authentification** : jeton d'appairage à durée limitée et à usage unique → cookie de session `HttpOnly`/`SameSite=Strict`/`Secure` (HTTPS via `TACET_DAEMON_API_PUBLIC_URL`) au lieu du `sessionStorage` ; liste et révocation depuis le panneau ; verrouillage après N échecs.
- [x] **Notifications** : Telegram/Discord (messages d'état : tâche finie, PR prête, échec, dépassement budget) pour « PR à valider » et « arrêt d'urgence » — pas de Web Push.
- [x] **Ergonomie mobile** : vues chat / session / tâche et vue permissions éditables depuis le panneau, zones sûres et cibles tactiles, création de tâche en 2 gestes (bouton « Nouvelle tâche » ou `?action=new-task`) ; approbation interactive des outils depuis le téléphone (zone « Approbations d'outils » dans Chat, compte à rebours, Approuver/Refuser, SSE, cookie appairé obligatoire, expiration et refus par défaut).
- [ ] Test réel sur iPhone (Brave) + Android + PC, en 4G (relais Tailnet) et en Wi-Fi.
- **En place dans le code / Reste à valider en réel** : PWA, accès Tailnet, appairage/cookies/révocation/verrouillage, notifications Telegram/Discord et ergonomie mobile sont en place, y compris l'**approbation interactive des outils depuis le téléphone** (`GET /v1/approvals`, `POST /v1/approvals/{id}/approve|deny` réservés au cookie de session appairée, événements SSE `tool_approval_requested|resolved`, audit `tool_approval_*`, timeout `TACET_DAEMON_APPROVAL_TIMEOUT_SECS` défaut 120 s / max 3600 / `0` désactivé, file bornée à 32, arguments caviardés/bornés) ; restent les **tests réels iPhone + Android + PC** en 4G Tailnet et Wi-Fi.
- **Sortie** : PWA installée sur iPhone et Android, accessible en 4G via Tailscale, chat SSE fluide, lancer une tâche et approuver une PR depuis le téléphone ; notifications reçues ; aucune exposition publique.

#### Lot F — Proactivité : déclencheurs

- [x] Scheduler cron UTC + limites journalières par session (existant).
- [x] **Événements GitHub par polling** (`gh`/API en tâche de fond) : issues `ready`, commentaires sur PR, état CI — **pas de webhook** (le daemon est en loopback + Tailnet, GitHub ne peut pas l'atteindre sans ouvrir un port).
- [x] Dédoublonnage des événements, file bornée, budget par déclencheur, journal des déclenchements.
- [x] Règles : quel agent/quelle session réagit à quel événement, et **ce que l'agent peut faire** (lire seule / commenter / ouvrir une PR) — règles `.tacet/triggers.json` et politique d'action appliquées ; `agent`/`session_id` routent l'exécution via les profils `.tacet/agents/*.json` et la session persistée (repli historique consigné dans l'audit).
- [x] Réveils : nouvelle issue `ready` → tâche lancée ; CI grillée → relance bornée ; PR commentée → réponse ; tout tracé dans l'audit (`tacet triggers run`).
- **En place dans le code / Reste à valider en réel** : les 5 points ci-dessus sont en place ; reste à exécuter le critère de sortie réel.
- **Sortie** : une issue `ready` déclenche une tâche sans intervention ; une CI rouge relance au plus N fois ; aucun doublon.

#### Lot G — Agents de modèles différents

Le cœur du produit : un agent **Gemini** qui relit le travail d'un agent **DeepSeek**, chacun sur son abonnement.

- [x] Limites de concurrence (`TACET_DAEMON_API_MAX_ACTIVE_TURNS`, `MAX_TASK_PROCESSES`), `run_subagent` borné.
- [x] **Agent = driver + modèle + rôle** : configuration par agent dans `.tacet/agents/*.json` (driver/modèle, outils autorisés, quota), vue panneau.
- [x] **Conversation entre agents** : un agent envoie une demande à un autre agent (autre driver/modèle) et reçoit le résultat **sans polluer son contexte** (l'échange passe par des artéfacts/rapports, pas par du chat).
- [x] **Rôles** : dev, relecteur (modèle différent de l'auteur — refus si même driver ou même modèle), ops ; chaque rôle a son driver et ses permissions.
- [x] **Concurrence** : agents sur des worktrees distincts, quotas séparés par abonnement, verrou par branche (`.tacet/locks/`), **cache de build partagé** (`CARGO_TARGET_DIR` commun sous `.tacet/cargo-target`) et plafond de jobs de compilation (`TACET_MAX_BUILD_JOBS`) pour ne pas saturer le VPS.
- [x] **Vue d'équipe** : qui travaille sur quoi, états, bouton Arrêter par agent et global (`GET /v1/team`, `POST /v1/agents/{name}/stop`, `POST /v1/team/stop`) ; consommation quotidienne par agent (tours, tâches, tokens, budget quota restant) persistée dans `daily_agent_usage` (migration v8).
- **En place dans le code / Reste à valider en réel** : les 6 points ci-dessus sont en place ; reste à exécuter le critère de sortie réel (2 agents de modèles différents, sans collision, quota borné, visibles depuis le téléphone — dépend du Lot E).
- **Sortie** : 2 agents de modèles différents (ex. DeepSeek et Gemini, sur leurs abonnements) collaborent sur une issue — l'un code, l'autre relit — sans collision, quota borné, visible depuis le téléphone.

#### Lot H — Mémoire et continuité

- [x] Persistance SQLite (sessions, messages, archivés, métriques, tâches, audit, scheduler) + `memory.rs` + rétention.
- [x] **Mémoire long terme** : faits/leçons/règles du dépôt entre sessions, classés, avec source et date ; consultation/édition/purge depuis le panneau.
- [x] **Continuité de mission** : état de tâche persisté et reprise exacte après crash/reboot (tour interrompu, étape, diff).
- [x] **Reprise de contexte** : résumé déterministe de session passée réutilisable comme prompt d'amorce ; recherche dans les archives (par session/date/texte, sans tout renvoyer au modèle) — exposés en CLI (`tacet archive search|summary`) et dans le panneau (`GET /v1/archive/search`, `GET /v1/sessions/{id}/summary`), bornés et sans payload brut.
- **En place dans le code / Reste à valider en réel** : les 4 points ci-dessus sont en place ; reste à exécuter le critère de sortie réel.
- **Sortie** : l'agent se souvient d'une règle apprise il y a 5 sessions, redémarre une tâche interrompue sans la recommencer, et tout se purge.

#### Lot I — Sécurité et confiance

- [x] Tests d'**injection** via issue/PR/commentaire (consignes malveillantes, exfiltration de `.env`) avec assertions de refus.
- [x] **Réseau coupé pendant les tests** (`bwrap --unshare-net`) : le code produit par l'agent s'exécute, il ne doit pas pouvoir sortir.
- [x] Permissions par outil (`.tacet/permissions.json`) et restrictions réseau/limites par appel (`http_fetch`, MCP) en place ; permissions strictes par agent/rôle distinctes du daemon (refus explicite si non défini), appliquées au contrôle d'outils et à l'approbation interactive.
- [x] Secrets : jamais dans les logs/rapports JSON/SSE (rédaction partagée + tests dédiés) ; rotation documentée ; contrôle dans la CI (`privacy-guard.sh` étendu aux jetons, en-têtes Bearer et cookies de session).
- [x] Quotas anti-boucle (temps réel `TACET_MAX_TURN_SECS`, appels réseau `TACET_MAX_NETWORK_CALLS`, nombre de retries `TACET_MAX_RETRIES`, complétés par les plafonds quotidiens de tokens et le budget de contexte) et coupure automatique typée `TACET_BUDGET_EXCEEDED`.
- [x] Journal d'audit : export JSON, rétention et vérification d'intégrité par chaîne de hachage (`GET /v1/audit/export`, `GET /v1/audit/integrity`).
- **En place dans le code / Reste à valider en réel** : sandbox `bwrap`, allowlist d'environnement, permissions fichier et strictes par agent/rôle, approbation interactive, rédaction des secrets dans l'audit, marqueurs `TACET_UNTRUSTED_GITHUB_ISSUE`, refus push `main`/force, tests d'injection et réseau coupé, quotas anti-boucle et audit exportable/vérifiable sont en place ; le **banc d'attaque (5 scénarios)** a été exécuté le 22/12/2026 avec `bwrap` réel (bubblewrap 0.11.1, `TACET_REQUIRE_BWRAP_PROBE=1`, 5/5 sans skip, sonde réseau réellement bloquée) et reste à rejouer sur l'hôte cible VPS.
- **Sortie** : banc d'attaque (5 scénarios) sans évasion de sandbox, sans fuite de secret, sans push non demandé.

#### Lot J — Distribution et exploitation

- [x] `scripts/install.sh`, `tacet init`, systemd, documentation INSTALL/OPERATIONS.
- [x] **Releases précompilées** Linux x86_64 (et arm64), checksums, notes de version ; CI qui publie sur tag.
- [x] `tacet update` (téléchargement vérifié, arrêt propre, remplacement, redémarrage) et **rollback** vers la version précédente.
- [x] Migrations SQLite automatiques + sauvegarde vérifiée avant migration (`<db>.pre-migration-v<N>-<horodatage>.bak`, 5 récentes) ; restauration guidée atomique (`tacet restore`, sauvegarde pré-restauration, 5 récentes).
- [x] Supervision : health-check, logrotate, mode « tout est fermé » (arrêt d'urgence persistant), procédure de dépannage documentée ; health-check automatisé (`scripts/healthcheck.sh` + `deploy/tacet-healthcheck.service|timer`).
- [x] Compatibilité v1.0 : Linux (cible VPS/PC), Windows via WSL documenté ; pas de dépendance Node au runtime ni pour le daemon/CLI (Node/Vite sert uniquement à rebuilder les assets embarqués de `crates/tacet-dashboard/ui`).
- **En place dans le code / Reste à valider en réel** : installation/`init`/systemd/guides, releases précompilées `tacet` + `tacet-daemon` pour `x86_64` et `aarch64` avec un `SHA256SUMS` unique, `tacet update` (sélection d'architecture, vérification, remplacement atomique des deux binaires, rollback des deux), migrations/sauvegardes/restauration, health-check script + timer systemd utilisateur, exemple logrotate, arrêt d'urgence persistant, guide de dépannage et section WSL2 (EN/FR) sont en place ; reste à exécuter le critère de sortie sur un VPS réel.
- **Sortie** : `tacet update` passe sur un VPS sans perte de session ; rollback fonctionne ; nouveau VPS installé en < 10 min.

#### Lot L — Coéquipiers IA persistants & postes de travail autonomes

Faire évoluer Tacet, dès la v1.0, d'un orchestrateur d'agents orienté code vers un espace complet de **coéquipiers IA persistants 24/7** utilisables au quotidien, tout en conservant les garanties Tacet (local-first / VPS privé, abonnements existants, sandbox, quotas et validation humaine).

- [x] **Design system unifié & refonte UI/UX (desktop + PWA)** : socle visuel et composants réutilisables (`crates/tacet-dashboard/ui/src/components/ui/`), refonte des 4 vues principales et du Mode Développeur, prêt à accueillir les nouveaux écrans du Lot L.
- [x] **Navigateur interactif & espace de travail isolé par agent** : gestionnaire de sessions navigateur isolé par agent (profil `0700` par agent, actions bornées navigation/clic/saisie/onglets/téléchargements/aperçu, permission explicite refusée par défaut par onglet, verrou de prise de main humaine, politique réseau et audit), API + SSE dédiés (`/v1/browser/sessions*`), IPC Tauri aligné et panneau latéral navigateur opt-in dans Chat (aperçu en direct, onglets + permissions, **Prendre la main / Rendre la main**).
- [x] **Coéquipiers généralistes & fils multi-agents (`@mention`)** : généralisation des profils `.tacet/agents/*.json` aux rôles `generalist`/`research`/`inbox`/`monitor`/`synthesis` avec description, `memory_scope` et permissions dédiées, presets et CRUD `/v1/agents`, fils de groupe avec `@mention`, handoffs structurés (`GET /v1/sessions/{id}/handoffs`) et attribution par agent ; UI `TeammatesPanel`, badges de coéquipier et rédaction `@mention` dans Chat (migration v9).
- [x] **Routines guidées (« montrer une tâche »)** : routines réutilisables avec étapes ordonnées, déclenchement manuel/cron/événement et coéquipier cible (`/v1/routines`, historique `/v1/routines/{id}/runs`), exécution en arrière-plan et pause sur checkpoint d'approbation humaine via la file `/v1/approvals` (`routine_step`, refus par défaut sur refus/timeout/arrêt/approbations désactivées) ; constructeur guidé et historique dans l'UI (migration v9).
- [x] **Connexion guidée aux applications du quotidien** : activation guidée depuis l'interface (`/v1/connectors`) pour Email, Calendrier, Fichiers locaux ou MCP personnalisé, configuration MCP isolée par agent sous `.tacet/connectors/agents/<agent>/<nom>.json` (`0600`/`0700`), identifiants jamais renvoyés par API/SSE/audit, vérification de statut et révocation en un clic ; flux guidé en 3 étapes dans Mémoire & Outils.
- [x] **Déclencheurs multi-sources (au-delà de GitHub)** : sources `github`, `email`, `calendar`, `local_files` et `web_watch` dans `.tacet/triggers.json`, polling/local uniquement sans port public, événements `email_received`/`calendar_upcoming`/`local_file_changed`/`web_page_changed`, dédoublonnage stable, budgets par déclencheur, routage profil/session et audit SQLite (`trigger_poll`/`trigger_run`) ; CLI `tacet triggers status|poll|run --source ...` et `GET /v1/triggers` en lecture seule.
- **En place dans le code / Reste à valider en réel** : les 6 points ci-dessus sont en place (design system, navigateur isolé par agent, coéquipiers généralistes + `@mention`, routines guidées, connexion guidée aux apps, déclencheurs multi-sources) avec tests et documentation ; reste à exécuter le critère de sortie réel.
- **Sortie** : plusieurs coéquipiers généralistes (ex. veille + tri d'inbox) créés depuis l'UI collaborent dans un fil commun avec `@mention`, exécutent une routine réutilisable via navigateur isolé et connecteurs guidés, avec aperçu/prise de main humaine et approbations actives.

### Critère de sortie global de la v1.0

La v1.0 est atteinte lorsque, simultanément :

1. les 12 lots de la liste fermée ont leur critère de sortie vérifié et **plus aucune case `[~]` ou `[ ]`** dans le périmètre v1 ;
2. le **Jalon Réel** (10 critères cumulatifs ci-dessous) est validé en conditions réelles VPS + PC + iPhone + Android, y compris les **7 jours consécutifs d'usage réel** ;
3. le tag de release `v1.0` est publié avec binaires et checksums (clôture du Lot J, décision mainteneur).

### Jalon Réel — « utilisé en réel » (jalon intermédiaire, pas la v1.0)

Le **Jalon Réel** est la campagne de validation finale du périmètre fermé ci-dessus en conditions réelles (VPS Linux, PC, iPhone et Android) ; ses 10 critères cumulatifs sont ci-dessous. Ce jalon ne crée aucun lot supplémentaire et ne suffit pas, à lui seul, à déclarer la v1.0 si une case du périmètre v1 reste ouverte. Il n'est pas encore validé.

Critères cumulatifs, chacun vérifié en conditions réelles (VPS + PC + iPhone + Android) :

1. Sur un VPS Linux vierge : installation en une commande, `tacet init` **sans clé API** (abonnement détecté), service systemd, survit au reboot.
2. **Pilotage réel depuis un PC (navigateur) et un iPhone + un Android (PWA installée)** via Tailscale HTTPS : chat streaming, lancement de tâches, approbation des outils, bouton Valider, arrêt d'urgence.
3. Proactif : une issue `ready` réveille l'agent seul ; une CI rouge relance borné ; notifications reçues sur le téléphone.
4. Autonomie contrôlée : issues → PRs (CI + relecteur d'un autre modèle verts) → **fusion seulement après accord humain** ; aucune fusion automatique, aucun push sur `main`.
5. **Plusieurs abonnements** (ex. Claude Max + Gemini) et plusieurs agents de modèles différents en parallèle sans collision, quota respecté, reprise après épuisement du quota.
6. Mémoire long terme opérationnelle, purge possible ; reprise après crash/reboot.
7. Sécurité : banc d'attaque vert, aucun secret dans logs/rapports, sandbox et permissions effectives.
8. Banc `tacet eval` avec seuil vert : aucune modification du harnais ne le régresse.
9. Distribution : releases, `tacet update` + rollback, sauvegarde/restauration.
10. **7 jours consécutifs d'usage réel** sans incident bloquant, journal d'audit lisible, quota total consommé connu et borné.

---

## Ce qui reste à faire, dans l'ordre

Base : **jours effectifs à 4–6 h/j**. Les estimations portent sur le **travail restant** ; les lots déjà acquis ne sont pas re-chiffrés. Les lots F, G et H ont leur code en place mais nécessitent leur validation de sortie.

### Ordre, phases et effort restant

Les écarts de code de la Phase 1 (plafond par tâche, banc d'attaque réel, release/update arm64 + daemon, health-check, WSL, approbation mobile) sont **fermés au 22/12/2026** avec tests verts. Le **Lot L** (Phase 1 bis : navigateur isolé + vue/prise de main, coéquipiers généralistes + fils `@mention`, routines guidées, connexion guidée aux apps, déclencheurs multi-sources) est **livré dans le code au 23/12/2026** avec tests verts. Il ne reste plus de développement de lot pré-v1 : restent les validations en conditions réelles (Phase 2) puis la clôture (Phase 3).

| Ordre / phase | Lot | Dépend de | Travail restant | Jours effectifs |
|---|---|---|---|---:|
| Phase 1 — fermer les écarts | **Lots C (filet), I, J (code), E (dev)** | — | **Fait le 22/12/2026** (code + tests + docs). | 0,0 |
| Phase 1 bis — produit fini pré-v1 | **Lot L** | Lots 0, A, F, G, H, I | **Fait le 23/12/2026** (code + tests + docs) : navigateur isolé + vue/prise de main, coéquipiers généralistes + fils `@mention`, routines guidées, connexion guidée aux apps, déclencheurs multi-sources. | 0,0 |
| Phase 2 — valider en réel | **Lot D** | Lot 0, Lot J, Lot C (code figé) | Parcours machine vierge de bout en bout : install → init sans clé API → service → reboot → mission seule → audit → annulation. | 2,0 |
| Phase 2 | **Lot C** (critère de sortie) | Lot D, Lot F (file `ready`) | Exécuter 5 issues `ready` d'affilée : PRs, CI + relecteur autre modèle verts, fusion après **Valider**, aucun dépassement de plafond. | 1,0 |
| Phase 2 | **Lot E** (tests réels) | Lot D, Lot E (dev) | Tests réels iPhone (Brave) + Android + PC en 4G via Tailscale et en Wi-Fi ; notifications ; approbation d'outils depuis le téléphone ; aucune exposition publique. | 1,5 |
| Phase 2 | **Lot F** (validation) | Lot D | Issue `ready` → réveil seul ; CI rouge relancée au plus N fois ; aucun doublon. | 1,0 |
| Phase 2 | **Lot G** (validation) | Lot D, Lot E, Lot 0 | 2 agents de modèles différents (ex. DeepSeek + Gemini) sur une issue, sans collision, quota borné, visibles depuis le téléphone. | 1,5 |
| Phase 2 | **Lot H** (validation) | Lot D | Règle apprise il y a 5 sessions, reprise exacte après crash/reboot, purge complète. | 1,0 |
| Phase 2 | **Lot L** (validation) | Lot D, Lots 0/A/F/G/H/I | Coéquipiers généralistes + fil `@mention`, routine guidée, connecteurs guidés, navigateur isolé avec prise de main et approbations actives, déclencheurs multi-sources, le tout en conditions réelles. | à chiffrer |
| Phase 2 | **Lot I/J** (rejeu sur VPS) | Lot D | Rejouer le banc d'attaque avec `bwrap` réel (`TACET_REQUIRE_BWRAP_PROBE=1`, sans skip), la supervision et `tacet update` + rollback sur le VPS cible. | inclus dans D/J |
| Phase 3 — clôture | **Jalon Réel** | Tous les lots 0, A–J et L | 10 critères cumulatifs en conditions réelles, dont **7 jours calendaires consécutifs** d'usage réel sans incident bloquant. | 1,5 |
| Phase 3 — clôture | **Tag release `v1.0`** | Jalon Réel validé | Bump de version/tag/release `v1.0` avec binaires et checksums (décision mainteneur). | 0,5 |

Lots **0, A, B, C (code), E (code), I, J (code), L (code)** : **0 jour restant** (acquis, validés par les tests et réutilisés dans les critères ci-dessus).

### Total

| Périmètre | Jours effectifs |
|---|---:|
| Lots 0, A, B | 0,0 |
| Lot C (critère de sortie réel) | 1,0 |
| Lot D | 2,0 |
| Lot E (tests réels) | 1,5 |
| Lot F | 1,0 |
| Lot G | 1,5 |
| Lot H | 1,0 |
| Lot I | 0,0 |
| Lot J | 0,0 |
| Lot L (code, livré le 23/12/2026) | 0,0 |
| Lot L (validation réelle) | à chiffrer |
| **Sous-total lots v1 (hors validation réelle du Lot L)** | **8,0** |
| Jalon Réel + clôture release/tag | 2,0 |
| **Total v1.0 finale (hors validation réelle du Lot L)** | **10,0 jours effectifs** |

**Estimation totale : 10 jours effectifs** (fourchette indicative **8–13 jours** selon les risques ci-dessous), soit environ **40–78 h** à 4–6 h/j, hors validation réelle du Lot L (à chiffrer), plus **7 jours calendaires consécutifs non compressibles** pour le Jalon Réel. À 5 jours effectifs par semaine, prévoir environ 2 à 3 semaines de travail effectif avant le tag final.

### Dépendances clés

- `Lot 0 → Lot B → Lot C` (drivers, outils Git/GitHub, boucle autonome).
- `Lot A → Lot E` (panneau et appairage pour l'accès mobile).
- `Lot C + Lot J + Lot 0 → Lot D` (code figé, installation/exploitation prêtes, machine vierge).
- `Lot D → validations Lot E/F/G/H` (service réel sur VPS/Tailnet).
- `Lot E → Lot G` pour le critère « visible depuis le téléphone ».
- `Lot I + Lot J → Jalon Réel` (sécurité et distribution validées avant les 7 jours).
- `Tous les lots → Jalon Réel (7 jours) → tag v1.0`.
- Parallélisables : les validations Phase 2 dépendent du VPS de D ; les volets code de la Phase 1 sont déjà fermés.

### Risques pouvant bloquer la v1.0

| Risque | Impact | Parade / point de vigilance |
|---|---|---|
| **Tests réels iPhone + Android + PC** (Lot E) : disponibilité des appareils, installation PWA sur iOS/Brave, SSE en 4G via Tailscale, Wi-Fi. | Bloque le critère de sortie E et le Jalon Réel. | Préparer la matrice d'appareils et le Tailnet avant la Phase 2 ; tester Safari/Brave sur iOS et Chrome sur Android ; consigner les captures/checks. |
| **7 jours consécutifs d'usage réel** (Jalon Réel) : temps calendaire incompressible, stabilité des abonnements/quotas, définition d'« incident bloquant ». | Décale le tag final ; un incident remet le compteur à zéro. | Lancer les 7 jours seulement après la Phase 2 ; définir « incident bloquant » et consigner le journal d'audit + quota consommé chaque jour. |
| **Dépendances système** : Linux avec `bwrap` et namespaces, systemd utilisateur, Tailscale Serve, `gh` authentifié, toolchain Rust, bibliothèques Tauri pour `cargo test --workspace`. | Empêche les tests réels, le sandbox ou la CI locale. | Vérifier la machine cible avant D/I ; exiger un run du banc d'attaque **sans skip** du probe `bwrap --unshare-net` (`TACET_REQUIRE_BWRAP_PROBE=1`) ; documenter les prérequis. |
| **Disponibilité des abonnements / quotas** : deux drivers distincts authentifiés (ex. DeepSeek + Gemini), épuisement de quota pendant les campagnes C/G/Jalon Réel. | Bloque les critères multi-drivers et les 7 jours. | Prévoir les resets de quota, consigner les marqueurs « quota épuisé, reprise après reset », ne jamais retenter en boucle. |
| **Banc d'attaque sans probe réel sur un autre hôte** : `attack_05` ne skippe que si `TACET_REQUIRE_BWRAP_PROBE=1` n'est pas défini. | Faux vert de sécurité si l'hôte cible n'a pas `bwrap`. | Toujours lancer le banc avec `TACET_REQUIRE_BWRAP_PROBE=1` sur l'hôte cible et vérifier qu'aucun skip n'est émis. |
| **Parcours machine vierge** (Lot D) : dépendances non détectées, init sans clé API, reboot systemd. | Découvre des correctifs tardifs. | Garder 1–2 jours de marge dans D ; utiliser un VPS/test repo dédié sans secret réel dans les logs. |
| **Dérive de périmètre** : ajout de nouveaux lots pendant la phase finale. | Rend la v1.0 sans fin. | Appliquer la règle de fermeture : tout nouveau besoin est un correctif d'un lot existant ou part après la v1.0 (voir Hors v1). |

### Points ouverts à trancher

1. **Jalon Réel** : défini dans [docs/V1_VALIDATION.md](docs/V1_VALIDATION.md) (« incident bloquant » vs observation non bloquante, critères pass/fail et preuves attendues pour les lots Phase 2 et les 10 critères cumulatifs), avec vérification préliminaire d'hôte automatisée via [scripts/preflight-v1.sh](scripts/preflight-v1.sh).
2. **Version et tag** : le workspace est en version `0.1.0` sans tag existant ; décider du bump `1.0.0`, des notes de version et du moment du tag (décision mainteneur, après Jalon Réel vert).

*(Points 1 à 4 de la version précédente tranchés le 22/12/2026 : plafond par tâche ajouté ; releases `tacet` + `tacet-daemon` x86_64/aarch64 et `tacet update` deux binaires livrés ; health-check automatisé ajouté ; WSL documenté en EN/FR.)*

---

## Hors v1 et non-objectifs permanents

Est **hors v1.0** tout ce qui n'est pas dans la liste fermée des 12 lots ci-dessus. On distingue les **chantiers reportés après la v1.0** des **non-objectifs permanents**.

### Après v1.0 (v1.1+ — finitions & mobile optionnel)

- [x] **UI unifiée (Tauri desktop + PWA mobile)** *(en place)* : même frontend React/Vite (`crates/tacet-dashboard/ui`) servi dans l'app Tauri (via IPC) et embarqué comme PWA dans `tacet-daemon` (via HTTP/SSE + cookie de session appairée, responsive mobile, service worker `tacet-shell-v4`, raccourci `/?action=new-task`), afin d'avoir la même apparence (4 vues + Mode Développeur) sur PC et téléphone avec une seule interface à maintenir.
- [x] **Installateurs et packaging natifs Windows, macOS et Linux (PC local ou VPS)** *(en place)* : bundling Tauri activé (`crates/tacet-dashboard/tauri.conf.json`, icônes multi-OS), CI de release produisant les installateurs natifs (`.msi`/`.exe`, `.dmg`, `.AppImage`/`.deb`), et documentation d'installation/utilisation en local sur PC ou connecté à un daemon distant sur VPS ([docs/INSTALL.md](docs/INSTALL.md) / [docs/INSTALL.fr.md](docs/INSTALL.fr.md)).
- [x] **Connecteurs du quotidien — packs de démarrage** *(en place)* : packs MCP & skills pour Email, Calendrier et Fichiers (`templates/connectors/{email,calendar,files}`), documentation [docs/CONNECTORS.md](docs/CONNECTORS.md) / [docs/CONNECTORS.fr.md](docs/CONNECTORS.fr.md) et tests d'intégration du parseur.
- [ ] **Connecteurs supplémentaires selon l'usage réel** *(optionnel / à venir)* : nouveaux connecteurs MCP & skills ajoutés au fil des besoins quotidiens.
- [ ] **Tauri 2 Mobile (optionnel, même codebase)** : si une app mobile installable au-delà de la PWA est souhaitée, activer `tauri android` / `tauri ios` sur le même frontend React et le même client Rust (en client léger connecté au daemon PC/VPS), sans jamais développer une seconde app dédiée.

### Lot K — Moteur intégré (optionnel, hors v1)

Le moteur Rust actuel (boucle d'outils + contexte/tokens) reste utilisable comme **driver `api`** pour ceux qui ont une clé et veulent du 24/7 sans quota d'abonnement. Il ne bloque aucun critère de la v1.0 ni le Jalon Réel ; il n'évolue que si le banc `tacet eval` en montre le besoin.

- [ ] `tacet eval --driver` compare moteur intégré vs drivers abonnement sur les mêmes tâches.
- [ ] N'ouvrir que sur écart mesuré (ex. quota/tâche ou latence sur gros contexte).

### Exclusions et non-objectifs permanents

| Élément hors v1 | Statut | Raison |
|---|---|---|
| **Web Push** | Exclu | Les notifications passent par Telegram/Discord, suffisants pour « PR à valider » et « arrêt d'urgence ». Pas d'infrastructure de push ni d'exposition supplémentaire. |
| **Webhooks GitHub** | Exclu | Le daemon reste en boucle locale + Tailnet privé ; GitHub ne peut pas l'atteindre sans ouvrir un port public. Le polling `gh` couvre les réveils. |
| **Fusion automatique** | Non-objectif permanent | Seul le bouton **Valider** (accord humain) fusionne ; l'agent ne fusionne jamais seul. |
| **Écriture via Telegram/Discord** | Non-objectif permanent | Passerelles strictement en lecture seule ; toute écriture passe par le panneau derrière une session appairée (ou jeton API explicite). |
| **Application mobile native séparée** | Exclu | Pas de seconde codebase mobile à maintenir : le chemin mobile est la PWA (puis l'UI React unifiée), éventuellement compilée via Tauri 2 Mobile sur la même codebase en v1.1+. |
| **Hébergement public / multi-tenant / ouverture de port** | Exclu | Produit local-first : boucle locale uniquement, accès distant par `Tailscale Serve` privé. |
| **Budgets en dollars** | Exclu | Le budget est exprimé en quota d'abonnement, pas en devise. |
| **Clé API obligatoire ou premier chemin** | Exclu | La clé API reste un second chemin optionnel ; `tacet init` détecte d'abord les CLI d'abonnement déjà authentifiés. |

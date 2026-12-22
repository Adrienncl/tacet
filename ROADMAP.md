# ROADMAP — Tacet

**But final** : un harnais d'agents autonomes en Rust, installé sur un VPS Linux, **utilisable au quotidien depuis un PC et un iPhone/Android** : chaque agent tourne sur **un abonnement déjà payé** (Claude Max, Gemini, opencode Go, ChatGPT — aucune clé API à acheter), ou sur une clé API en second chemin ; **plusieurs agents de modèles différents collaborent** (un agent Gemini relit le travail d'un agent DeepSeek) ; l'agent prend des issues, produit des PR relues, ne fusionne que sur accord humain ; il se réveille seul sur des événements, travaille à plusieurs agents sans se marcher dessus, garde une mémoire, reste borné et audité, et s'installe / se met à jour en une commande.

**Le point fort, en une ligne** : *ton abonnement, ton harnais, ton téléphone.* Le différenciateur n'est pas le moteur LLM (un utilisateur qui paie Claude Max ne veut pas racheter des tokens) mais **l'autonomie contrôlée sur des abonnements multiples**. Si un utilisateur a Gemini et opencode Go, il fait tourner un agent sur chacun et **ils travaillent ensemble**.

**Légende** : `[x]` en place et vérifié dans le code (état au 22/12/2026) · `[~]` partiel · `[ ]` à faire.
Effort indicatif en jours de travail effectif (4–6 h/j). Un lot n'est fini que quand son **critère de sortie** passe.

## État acquis au 22/12/2026

- 9 crates : `tacet-core`, `tacet-cli`, `tacet-daemon`, `tacet-tools`, `tacet-store`, `tacet-dashboard`, `tacet-telegram`, `tacet-discord`, `tacet-drivers` (~85 k lignes Rust, plus de 630 tests).
- Moteur : contexte silencieux, budget de tokens, dédup des observations, compaction d'historique, `OutputVault`, annulation coopérative, plafonds anti-boucle par tour (temps réel `TACET_MAX_TURN_SECS`, appels réseau `TACET_MAX_NETWORK_CALLS`, retries `TACET_MAX_RETRIES`) avec coupure typée `TACET_BUDGET_EXCEEDED`.
- Outils : `read_file`, `write_file`, `edit_file`, `list_files`, `search_text`, `http_fetch` (politique réseau `.tacet/tool-network.json` / `TACET_TOOL_NETWORK_POLICY`, timeout 10 s, 5 redirections max, réponses plafonnées à 256 Kio, compté dans le quota réseau), `run_shell` (sandbox bwrap + allowlist d'env), `git` borné, `github` via `gh`, MCP stdio (réseau `none` par défaut sous `bwrap --unshare-net`, `network: "host"` compté dans le quota réseau, `timeout_ms` et `max_response_bytes` bornés), skills `.tacet/skills`, `read_skill`, `run_subagent`.
- Permissions `.tacet/permissions.json` (règles daemon + permissions strictes par agent/rôle, refus par défaut), approbation interactive, `AGENTS.md` auto-chargé ; rôles `dev`/`reviewer`/`ops` par profil `.tacet/agents/*.json`, relecture inter-modèles distincte garantie.
- Daemon : socket Unix + **API HTTP loopback `127.0.0.1:7878`** + SSE, jeton Bearer statique API/CLI, appairage panneau à usage unique → cookie de session `HttpOnly`/`SameSite=Strict`/`Secure` (HTTPS public) avec liste, révocation et verrouillage après échecs, sessions, tâches (`POST /v1/tasks`), recherche d'archives (`GET /v1/archive/search`) et résumés (`GET /v1/sessions/{id}/summary`), mémoire long terme (`/v1/memory`), audit SQLite avec export JSON et vérification d'intégrité (`/v1/audit/export`, `/v1/audit/integrity`), **arrêt d'urgence**, équipe (`GET /v1/team` avec consommation quotidienne par agent, arrêt par agent/global), planning et réglages en lecture seule (`/v1/planning`, `/v1/settings`), scheduler cron UTC + plafonds journaliers, notifications Telegram/Discord, health snapshot.
- **Panneau web embarqué** (HTML/CSS/JS sans build) : chat SSE, sessions, tâches, équipe, planning, réglages, santé, audit (export/intégrité), permissions, quota, mémoire, archives & résumés, appairage/révocation de sessions, arrêt d'urgence ; PWA installable (manifest, icônes, `display: standalone`, shell hors-ligne sans cache API/SSE, raccourci « Nouvelle tâche » et `?action=new-task`). Dashboard Tauri lecture seule séparé.
- `tacet task` : worktree/branche isolés, checks, boucle de retry bornée par `TACET_MAX_RETRIES`/`--max-retries`, commit, push/PR **opt-in**, ne fusionne jamais, rapport JSON ; verrou par branche (`.tacet/locks/`), cache Cargo partagé et jobs de compilation plafonnés.
- Déclencheurs GitHub (`tacet triggers status|poll|run`) : polling `gh` ou snapshot, dédoublonnage, file bornée, règles `.tacet/triggers.json`, routage par profil `.tacet/agents/*.json` (driver/modèle) et session persistée (`--session-id`, repli historique consigné), exécution FIFO bornée avec timeouts et audit persistant ; `tacet queue` pour les issues `ready`.
- Banc : `tacet eval` (21 tâches + 4 scénarios coding + 4 tâches contexte/tokens), `--mode compare`, seuils verts par driver/modèle dans `config/eval-thresholds.json` ([docs/EVAL.md](docs/EVAL.md)).
- Exploitation : `tacet init`, `scripts/install.sh`, service systemd utilisateur, guides INSTALL/OPERATIONS (FR/EN), sauvegardes SQLite vérifiées avant migration et avant restauration (5 récentes par base), restauration guidée atomique (`tacet restore`), rétention.
- Gateways Telegram et Discord en lecture seule (crates présents ; sonde de santé seule, aucune écriture).

**Le socle abonnement est en place** : le daemon privilégie un driver CLI d'abonnement détecté (ou `TACET_DRIVER`), la clé API restant le second chemin `api` optionnel.

---

## Lot 0 — Drivers abonnement (socle, v0.9)

Un **driver** = un CLI déjà authentifié sur la machine, piloté en mode headless, sortie JSON en streaming, permissions passées en flag, annulation propre. Tacet garde la boucle, le CLI fournit le modèle.

- [x] Couche `drivers` : un trait commun (`lancer`, `annuler`, `events`), implémentations `claude -p`, `codex exec`, `agy -p`, `opencode run`.
- [x] **Détection d'authentification** : `tacet init` scanne ce qui est déjà connecté (claude, codex, agy, opencode) et propose « démarrer avec Claude Max » — **jamais de champ clé API en premier**.
- [x] Plusieurs abonnements simultanés sur la même machine : un même utilisateur a Gemini + opencode Go → deux drivers actifs côte à côte, chacun sa config et son quota.
- [x] **Erreurs de quota** : parsing de la limite remontée par le CLI (rate limit / usage limit) → arrêt propre de la tâche, marqueur « quota épuisé, reprise après reset », jamais de retry en boucle.
- [x] Annulation : le bouton Arrêter tue le driver (processus enfant inclus), pas seulement le tour.
- [x] Les drivers sont aussi la base du **second chemin** : un driver `api` (le moteur Rust actuel, avec clé) reste utilisable pour du 24/7 sans quota d'abonnement.
- **Sortie** : `tacet task` sur une issue réelle tourne via un abonnement, sans clé API, sur **au moins deux drivers différents** (ex. opencode Go/DeepSeek + Gemini) ; un quota épuisé échoue proprement et se reprend au reset.

---

## Jalon 6 — v0.12 « Tacet autonome sur son dépôt » (en cours)

Objectif : `tacet` prend une issue, produit une PR, ne fusionne que sous contrôle.

### Lot A — Interface de pilotage (v0.9)

- [x] API daemon en écriture, jeton local, écoute loopback uniquement.
- [x] Panneau web : chat streaming SSE, création de session, suivi d'une tâche, Arrêt d'urgence.
- [x] Annulation d'un tour (`/interrupt`), arrêt d'urgence persistant.
- [x] Panneau : vue **permissions** (lire/éditer `.tacet/permissions.json`), vue **planning** (jobs cron, limites du jour, lecture seule), vue **réglages** (drivers, modèle, budget, plafonds, lecture seule).
- [x] Panneau : vue **quota** — l'état de chaque abonnement connecté (« session Claude Max : 40 % restant, reset dans 3 h »), en heures/quota, pas en dollars.
- [x] Règle : Telegram/Discord en **lecture seule** ; toute écriture passe par le panneau derrière sa session appairée.
- **Sortie** : depuis le panneau, créer une session, envoyer un prompt, interrompre, lancer une tâche, voir audit, quota et santé.

### Lot B — Outils dépôt et GitHub (v0.10)

- [x] `write_file`, `edit_file`.
- [x] Outil `git` borné : worktree, branche, commit, push — jamais `main`, jamais de force-push (refus dans le code).
- [x] Outil `github` via `gh` : lire une issue, créer la PR liée, commenter.
- [x] Tests d'intégration « refus » : push sur `main`, force-push, commande hors allowlist.
- **Sortie** : `tacet task` sur une issue réelle produit une PR liée, sans jamais toucher `main`.

### Lot C — Boucle autonome issue → PR (v0.11)

- [x] `tacet task <issue|prompt>` : plan, code, fmt/clippy/test, commit, PR, rapport, retry borné.
- [x] Banc d'éval (`tacet eval`) ; comparaison à une baseline.
- [x] Les tâches passent par un **driver** (Lot 0), pas par la clé API.
- [x] **C.0 — seuil vert écrit** : 4 tâches du sujet contexte/tokens (`--suite context`), métriques (tokens/quota consommé par tâche, réussite, durée), seuil chiffré **par driver/modèle** dans `config/eval-thresholds.json` comparé par `tacet eval` (sortie lisible, code de sortie non nul si raté) ; le banc juge, tacet ne note pas son travail.
- [x] **Relecture par un agent d'un autre modèle** (ex. auteur DeepSeek → relecteur Gemini), prompt fixe, CI verte obligatoire.
- [x] Bouton **Valider** (accord humain) dans le panneau = seul chemin de fusion ; l'agent ne fusionne jamais seul.
- [x] File d'issues `ready` : prise **une par une**, arrêt si quota/budget dépassé ou pas de progrès, reprise après crash/reboot (idempotence).
- [~] Filet : plafond par tâche et par jour (quota ou tokens), bouton Arrêter qui tue session/tâche/driver, refus de tout push non demandé.
- **Sortie** : sur 5 issues `ready` d'affilée, PRs produites, CI + relecteur (autre modèle) verts, fusion uniquement après clic Valider, aucun dépassement de plafond.

### Lot D — Mise en service (v0.12)

- [x] `tacet init` : clé LLM, `gh auth`, dry-run sans push.
- [x] `tacet init` **par détection** : drivers connectés d'abord, clé API en second chemin seulement.
- [x] `scripts/install.sh`, service systemd utilisateur, guides EN/FR.
- [x] Journal d'audit SQLite (rédigé), arrêt d'urgence.
- [ ] Parcours machine vierge testé de bout en bout (install → init → service → reboot → mission seule).
- **Sortie** : sur une machine vierge : `init` + service, une mission tourne seule via un abonnement, survit à un reboot, le journal est lisible, tout est annulable.

---

## Lot E — Accès réel : PC + iPhone + Android (v0.13)

Le daemon n'écoute qu'en loopback. Il faut l'utiliser vraiment depuis un téléphone et un PC, sans ouvrir le port au monde.

- [x] **PWA** : `manifest.webmanifest`, icônes PNG/maskable/apple-touch, `display: standalone`, service worker (shell hors-ligne, pas de cache des réponses API/SSE), installation sur écran d'accueil iOS (Safari/Brave) et Android (Chrome), thème sombre.
- [x] **Accès distant** : `Tailscale Serve` (HTTPS Tailnet) devant `127.0.0.1:7878` ; option `TACET_DAEMON_API_PUBLIC_URL` + vérification `Host`/`Origin` pour le domaine Tailnet ; refus de toute bind non-loopback (déjà le cas) sauf via le proxy local.
- [x] **Authentification** : jeton d'appairage à durée limitée et à usage unique → cookie de session `HttpOnly`/`SameSite=Strict`/`Secure` (HTTPS via `TACET_DAEMON_API_PUBLIC_URL`) au lieu du `sessionStorage` ; liste et révocation depuis le panneau ; verrouillage après N échecs.
- [x] **Notifications** : Telegram/Discord (messages d'état : tâche finie, PR prête, échec, dépassement budget) pour « PR à valider » et « arrêt d'urgence » — pas de Web Push.
- [~] **Ergonomie mobile** : vues chat / session / tâche et vue permissions éditables depuis le panneau, zones sûres et cibles tactiles, création de tâche en 2 gestes (bouton « Nouvelle tâche » ou `?action=new-task`) ; approbation interactive des outils depuis le téléphone encore absente.
- [ ] Test réel sur iPhone (Brave) + Android + PC, en 4G (relais Tailnet) et en Wi-Fi.
- **Sortie** : PWA installée sur iPhone et Android, accessible en 4G via Tailscale, chat SSE fluide, lancer une tâche et approuver une PR depuis le téléphone ; notifications reçues ; aucune exposition publique.

## Lot F — Proactivité : déclencheurs (v0.14)

- [x] Scheduler cron UTC + limites journalières par session (existant).
- [x] **Événements GitHub par polling** (`gh`/API en tâche de fond) : issues `ready`, commentaires sur PR, état CI — **pas de webhook** (le daemon est en loopback + Tailnet, GitHub ne peut pas l'atteindre sans ouvrir un port).
- [x] Dédoublonnage des événements, file bornée, budget par déclencheur, journal des déclenchements.
- [x] Règles : quel agent/quelle session réagit à quel événement, et **ce que l'agent peut faire** (lire seule / commenter / ouvrir une PR) — règles `.tacet/triggers.json` et politique d'action appliquées ; `agent`/`session_id` routent l'exécution via les profils `.tacet/agents/*.json` et la session persistée (repli historique consigné dans l'audit).
- [x] Réveils : nouvelle issue `ready` → tâche lancée ; CI grillée → relance bornée ; PR commentée → réponse ; tout tracé dans l'audit (`tacet triggers run`).
- **Sortie** : une issue `ready` déclenche une tâche sans intervention ; une CI rouge relance au plus N fois ; aucun doublon.

## Lot G — Agents de modèles différents (v0.15)

Le cœur du produit : un agent **Gemini** qui relit le travail d'un agent **DeepSeek**, chacun sur son abonnement.

- [x] Limites de concurrence (`TACET_DAEMON_API_MAX_ACTIVE_TURNS`, `MAX_TASK_PROCESSES`), `run_subagent` borné.
- [x] **Agent = driver + modèle + rôle** : configuration par agent dans `.tacet/agents/*.json` (driver/modèle, outils autorisés, quota), vue panneau.
- [x] **Conversation entre agents** : un agent envoie une demande à un autre agent (autre driver/modèle) et reçoit le résultat **sans polluer son contexte** (l'échange passe par des artéfacts/rapports, pas par du chat).
- [x] **Rôles** : dev, relecteur (modèle différent de l'auteur — refus si même driver ou même modèle), ops ; chaque rôle a son driver et ses permissions.
- [x] **Concurrence** : agents sur des worktrees distincts, quotas séparés par abonnement, verrou par branche (`.tacet/locks/`), **cache de build partagé** (`CARGO_TARGET_DIR` commun sous `.tacet/cargo-target`) et plafond de jobs de compilation (`TACET_MAX_BUILD_JOBS`) pour ne pas saturer le VPS.
- [x] **Vue d'équipe** : qui travaille sur quoi, états, bouton Arrêter par agent et global (`GET /v1/team`, `POST /v1/agents/{name}/stop`, `POST /v1/team/stop`) ; consommation quotidienne par agent (tours, tâches, tokens, budget quota restant) persistée dans `daily_agent_usage` (migration v8).
- **Sortie** : 2 agents de modèles différents (ex. DeepSeek et Gemini, sur leurs abonnements) collaborent sur une issue — l'un code, l'autre relit — sans collision, quota borné, visible depuis le téléphone.

## Lot H — Mémoire et continuité (v0.16)

- [x] Persistance SQLite (sessions, messages, archivés, métriques, tâches, audit, scheduler) + `memory.rs` + rétention.
- [x] **Mémoire long terme** : faits/leçons/règles du dépôt entre sessions, classés, avec source et date ; consultation/édition/purge depuis le panneau.
- [x] **Continuité de mission** : état de tâche persisté et reprise exacte après crash/reboot (tour interrompu, étape, diff).
- [x] **Reprise de contexte** : résumé déterministe de session passée réutilisable comme prompt d'amorce ; recherche dans les archives (par session/date/texte, sans tout renvoyer au modèle) — exposés en CLI (`tacet archive search|summary`) et dans le panneau (`GET /v1/archive/search`, `GET /v1/sessions/{id}/summary`), bornés et sans payload brut.
- **Sortie** : l'agent se souvient d'une règle apprise il y a 5 sessions, redémarre une tâche interrompue sans la recommencer, et tout se purge.

## Lot I — Sécurité et confiance (v0.17)

- [~] Déjà là : sandbox `bwrap`, allowlist d'env, permissions fichier, approbation interactive, rédaction des secrets dans l'audit, marqueurs `TACET_UNTRUSTED_GITHUB_ISSUE`, refus push `main`/force.
- [x] Tests d'**injection** via issue/PR/commentaire (consignes malveillantes, exfiltration de `.env`) avec assertions de refus.
- [x] **Réseau coupé pendant les tests** (`bwrap --unshare-net`) : le code produit par l'agent s'exécute, il ne doit pas pouvoir sortir.
- [x] Permissions par outil (`.tacet/permissions.json`) et restrictions réseau/limites par appel (`http_fetch`, MCP) en place ; permissions strictes par agent/rôle distinctes du daemon (refus explicite si non défini), appliquées au contrôle d'outils et à l'approbation interactive.
- [x] Secrets : jamais dans les logs/rapports JSON/SSE (rédaction partagée + tests dédiés) ; rotation documentée ; contrôle dans la CI (`privacy-guard.sh` étendu aux jetons, en-têtes Bearer et cookies de session).
- [x] Quotas anti-boucle (temps réel `TACET_MAX_TURN_SECS`, appels réseau `TACET_MAX_NETWORK_CALLS`, nombre de retries `TACET_MAX_RETRIES`, complétés par les plafonds quotidiens de tokens et le budget de contexte) et coupure automatique typée `TACET_BUDGET_EXCEEDED`.
- [x] Journal d'audit : export JSON, rétention et vérification d'intégrité par chaîne de hachage (`GET /v1/audit/export`, `GET /v1/audit/integrity`).
- **Sortie** : banc d'attaque (5 scénarios) sans évasion de sandbox, sans fuite de secret, sans push non demandé.

## Lot J — Distribution et exploitation (v0.18)

- [x] `scripts/install.sh`, `tacet init`, systemd, documentation INSTALL/OPERATIONS.
- [x] **Releases précompilées** Linux x86_64 (et arm64), checksums, notes de version ; CI qui publie sur tag.
- [x] `tacet update` (téléchargement vérifié, arrêt propre, remplacement, redémarrage) et **rollback** vers la version précédente.
- [x] Migrations SQLite automatiques + sauvegarde vérifiée avant migration (`<db>.pre-migration-v<N>-<horodatage>.bak`, 5 récentes) ; restauration guidée atomique (`tacet restore`, sauvegarde pré-restauration, 5 récentes).
- [ ] Supervision : health-check, logrotate, mode « tout est fermé » (arrêt d'urgence persistant), procédure de dépannage documentée.
- [ ] Compatibilité : Linux (cible), Windows via WSL documenté ; pas de dépendance Node.
- **Sortie** : `tacet update` passe sur un VPS sans perte de session ; rollback fonctionne ; nouveau VPS installé en < 10 min.

## Lot K — Moteur intégré (optionnel, hors v1)

Le moteur Rust actuel (boucle d'outils + contexte/tokens) reste utilisable comme **driver `api`** pour ceux qui ont une clé et veulent du 24/7 sans quota d'abonnement. Il ne bloque rien : il n'évolue que si le banc `tacet eval` en montre le besoin.

- [ ] `tacet eval --driver` compare moteur intégré vs drivers abonnement sur les mêmes tâches.
- [ ] N'ouvrir que sur écart mesuré (ex. quota/tâche ou latence sur gros contexte).

---

## Fin de la roadmap — v1.0 « utilisé en réel »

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

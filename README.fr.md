# Tacet

> 🇬🇧 **English version**: [README.md](README.md)

**Un orchestrateur d'agents autonomes en Rust, sobre en quota et à contexte silencieux — construit au-dessus de vos abonnements et CLI LLM existants.**

*En musique, « Tacet » indique qu'un instrument garde le silence.*
La plupart des utilisateurs paient déjà des abonnements IA (Claude Max, Gemini, ChatGPT, opencode Go) et utilisent leurs CLI habituels (`claude`, `codex`, `agy`, `opencode`) — ils n'ont pas besoin d'acheter des clés API séparées ni d'un énième moteur LLM. **Tacet** est la couche d'autonomie contrôlée au-dessus : il exécute tout le travail déterministe en Rust natif hors du LLM (worktrees git, checks, filtrage de logs, planification, audit SQLite), isole chaque étape dans des runs courts pour éviter qu'un historique gonflé ne brûle votre quota, et fait collaborer plusieurs agents de modèles différents sous contrôle humain.

> **Direction produit** : voir [ROADMAP.md](ROADMAP.md). Les drivers CLI sur abonnement (`claude -p`, `codex exec`, `agy -p`, `opencode run`) sont la direction principale (Lot 0, en cours). Le moteur Rust intégré (`tacet-core`) est fonctionnel dès aujourd'hui et reste disponible comme driver `api` optionnel pour du 24h/24 sur clé API.

---

## Architecture clé

```mermaid
flowchart LR
    User["Utilisateur / Panneau Web / Cron"] --> Orch["Orchestrateur Tacet (Daemon + Store + Sandbox)"]
    Orch --> Rust["Préparation & Checks Rust natifs (0 token)"]
    Orch --> Drivers["Drivers : CLI Abonnements (claude, codex, agy, opencode) | Moteur API intégré"]
    Drivers -->|Artéfacts & diffs compacts| Orch
    Orch --> Audit["Audit SQLite / PR (Validation humaine)"]
```

- **Ton abonnement, ton CLI** : pilote des CLI déjà authentifiés (`claude`, `codex`, `agy`, `opencode`) en mode headless avec flux JSON, annulation propre et arrêt propre sur limite de quota — ou utilise le driver `api` intégré avec une clé compatible OpenAI.
- **Orchestration à contexte silencieux (sobre en quota)** : les étapes déterministes (isolation de worktree, `cargo fmt`/`clippy`/`test`, filtrage d'erreurs, lecture d'issues GitHub) tournent en Rust natif à 0 token. Le bruit intermédiaire est archivé dans SQLite et purgé entre les étapes pour que chaque run ne reçoive que le strict nécessaire.
- **Autonomie contrôlée** : exécution bornée de `tacet task` sur branche/worktree isolés (jamais `main`, jamais de force-push, jamais de fusion automatique), sandbox `bwrap`, arrêt d'urgence, plafonds journaliers et panneau web local en loopback.
- **Collaboration multi-modèles** : fais tourner côte à côte des agents sur des abonnements différents (par exemple un modèle code le correctif et un autre le relit) sans collision de worktree ni pollution de contexte.

### Moteur `api` intégré (`tacet-core`)

Pour les usages sur clé API, Tacet embarque également un moteur Rust à contexte silencieux :

- **Zéro pollution par les outils** : `ConversationRole` n'autorise que `System | User | Assistant`. Le `TurnScratchpad` est consommé par valeur (`purge_into_archive(self)`) à la fin de chaque tâche.
- **Vitesse & filtrage Rust natif** : `list_files`, `read_file`, `write_file`, `edit_file`, `search_text` (avec contexte groupé), `http_fetch` (nettoyeur HTML -> texte pur en Rust), `run_shell` (timeout + garde-fou + allowlist env + sandbox Linux `bwrap` via `TACET_SHELL_SANDBOX=auto|strict|off`), `git` (worktree, commit, status bornés ; jamais sur `main`) et `github` (actions `gh` bornées issue/PR/commentaire, dépôt sur allowlist). `run_subagent` délègue une sous-tâche ciblée à un moteur enfant borné et non récursif doté de son propre scratchpad purgé et ne renvoie que son résumé final ; les serveurs MCP stdio déclarés dans `.tacet/mcp.json` exposent leurs outils comme `mcp__<server>__<tool>` via le même budget de sortie.
- **Contexte de travail budgété en tokens** : un budget local déterministe (`TACET_CONTEXT_TOKEN_BUDGET`, 8 192 tokens par défaut, ~4 caractères/token, sans réseau ni tokenizer) est réparti entre le prompt système (10 %), l'historique compacté (45 %), le contexte de travail du tour (35 %) et la marge de réponse (10 %). Un résultat d'outil est envoyé en entier à l'étape qui le consomme, puis devient une référence compacte (outil, call id, taille, vault) à toutes les étapes suivantes ; son texte complet est vaulté avant repli et reste lisible via `read_vault`. Les références ne sont jamais tronquées : si la part de travail est dépassée, les paires requête/résultat les plus anciennes sortent entières de la projection modèle tandis que l'archive garde toutes les entrées, et un résultat `read_vault` replié continue de pointer vers son vault d'origine sans créer de vault imbriqué. Les grosses sorties gardent début (45 %) + fin (55 %) sous un plafond de sécurité par résultat, et `read_vault` reste déclaré statiquement pour ne jamais casser le préfixe cache.
- **Déduplication des observations par tour** : dans un tour, les observations d'outil réussies sont indexées par version de fichier (chemin normalisé, hash de contenu, plage servie) ou par nom d'outil + arguments normalisés + empreinte de la sortie pour les autres sorties. Répéter une observation inchangée renvoie une courte référence au lieu du contenu sans la re-vaultér ; un `write_file` réussi invalide ce chemin pour que la nouvelle version soit servie en entier. Le registre est jeté à la fin du tour et n'entre jamais dans `SessionHistory`.
- **Historique borné** : entre deux tours, les plus anciens messages `User`/`Assistant` se replient dans un résumé déterministe dès que l'historique dépasse sa part du budget de contexte (ou `TACET_HISTORY_MAX_CHARS`, le plus petit des deux), pour qu'une session 24h/24 ne déborde jamais de la fenêtre de contexte du modèle.
- **Moteur Headless par événements** : `tacet-core` émet des `EngineEvent` consommés aujourd'hui par `tacet-cli`, `tacet-daemon` (avec son planificateur et ses passerelles Telegram/Discord) et le dashboard desktop Tauri en lecture seule.

---

## Sessions longues (compaction de l'historique)

Un harnais 24h/24 ne doit pas faire grossir son prompt sans fin. `SessionHistory` a donc un plafond en caractères, `TACET_HISTORY_MAX_CHARS` (40 000 par défaut), et reste borné par la part historique de 45 % de `TACET_CONTEXT_TOKEN_BUDGET` (~14 744 caractères au budget par défaut de 8 192 tokens) :

- **Entre deux tours uniquement** : la compaction tourne une fois la réponse finale du tour écrite, jamais au milieu d'un tour, pour que le préfixe du prompt reste stable.
- **Résumé déterministe** : le plus ancien bloc contigu de messages `User`/`Assistant` est remplacé par un seul message `Assistant`, construit en Rust à partir de courts extraits de ces messages. Aucun appel LLM supplémentaire n'est facturé.
- **Préfixe et queue protégés** : le prompt système et les `TACET_HISTORY_KEEP_RECENT_TURNS` derniers tours (2 par défaut) ne sont jamais modifiés. Un résumé antérieur est repris tel quel et ses messages ne sont comptés qu'une fois.
- **Observable** : chaque passe émet `EngineEvent::HistoryCompacted { removed, kept }` et alimente `history_compactions` / `history_compacted_chars` (avec une estimation de tokens) dans `TurnMetrics`.

Quand la queue protégée est à elle seule plus grosse que le budget, l'historique reste au-dessus par conception : le moteur préserve la justesse et arrête de compacter au lieu de boucler.

---

## Résultats du banc d'essai (`tacet eval --mode compare --runs 1 --temp 0` sur `deepseek-v4.1-flash`)

Évalué sur 15 tâches réalistes en workspace isolé (diagnostic de bug, audit de sécurité, log de 40 Ko avec débordement vault, agrégation d'un CSV de 250 lignes, récupération de fichier absent, sessions de 4 et 6 tours) face à une **Baseline Raw** (mêmes modèle et outils, sans troncature, sans vault, sans folding, sans purge inter-tours), une passe à température 0 (`9eba255`) :

| Métrique | Baseline Raw (15 tâches) | **Tacet (15 tâches)** | Delta |
|---|---:|---:|---:|
| **Taux de réussite** | 15/15 (100 %) | **15/15 (100 %)** | = |
| **Taux de KV-Cache hit** | 65,8 % | **71,3 %** | **+5,4 pt** |
| **Prompt équivalent (cache 0.1×)** | 137 621 | **40 835** | **-70,3 %** |
| **Tokens totaux** | 345 685 | **124 393** | **-64,0 %** |
| **Appels d'outils** | 39 | **57** | +18 |

Les deux bras réussissent toutes les tâches : le score ne les sépare pas, seul le coût le fait. L'agrégat est porté par la session de 6 tours, où la baseline raw renvoie le log de 40 Ko à chaque tour (193 971 tokens contre 20 648). C'est une passe unique, sans barre d'erreur ; le détail par tâche sort en `--json-out`. La régression de +305 % que ce tableau portait (`R13`) n'existe plus : la route est bornée et assertée depuis la v0.4 (paragraphe suivant).

Depuis la v0.4, le harnais annonce, impose et asserte la **route** et plus seulement la réponse : `R13` est plafonnée à 4 appels d'outils (`max_tool_calls`), et un budget épuisé clôt le tour par une synthèse de ce qui a été rassemblé au lieu d'une erreur ; `R08` doit réellement exercer l'`OutputVault` (bras Tacet uniquement). Le tableau ci-dessus est la base d'avant assertion. Mesuré à k=3 sur le moteur plafonné : `R13` tient 4 appels et 4 506 tokens médians, contre 25 977 dans le tableau (−82,7 %) et 6 412 pour la baseline raw (−29,7 %).

La borne s'applique aux **deux** bras : la baseline raw est assertée mais jamais plafonnée, les deux sont donc comparées sur le même critère. `R07` est plafonnée à 3 appels, le maximum observé du bras raw sur 9 passes. À 2, une réponse raw correcte était mise en échec (`3 appels > budget 2`) et un tour Tacet était forcé de synthétiser au plafond : raw affichait 35/36. À 3, le bras raw affiche 36/36 sur deux runs k=9 indépendants. Le bras Tacet perd encore une passe sur neuf à cause d'un défaut de synthèse forcée (le fournisseur renvoie du markup d'appel d'outil alors qu'aucun outil n'est proposé), suivi séparément ; le harnais le signale désormais comme une erreur au lieu de l'accepter. Une borne se calibre sur la route que le modèle prend réellement, pas sur la plus courte observée une fois.

Cinq tâches `context_loss` (`R16`–`R20`) rendent la perte de qualité observable, et plus seulement le coût : deux checkpoints d'audit à 25 % et 75 % d'un log de 45 Ko (tous deux uniquement accessibles via `read_vault`), un suivi en deux tours dont le détail est absent de la réponse du tour 1, un JSON de 34 Ko dont les lignes du milieu changent l'agrégat, un sceau de manifeste absent du preview, et une session longue qui dépasse la part historique par défaut de `SessionHistory` et doit retrouver une référence de sinistre précoce dans le résumé compacté en plus d'une anomalie récente. Elles sont exécutées et rapportées avec la route (appels `read_vault`, compactions d'historique et caractères compactés) à côté de `pass@1`, `pass^k`, des tokens par succès et de la latence p95 : `--filter context_loss`.

`R21_repeat_read_dedup` est un tour compact à forte lecture de 3 fichiers, chacun lu deux fois dans le même tour, pour comparer les appels répétés et les tokens (`--filter read_dedup`).

Mesures fraîches des changements de contexte de travail et de déduplication des observations (#88, #95, #97, #99) sur le commit `7c98a1b` (`deepseek-v4.1-flash`, mode Tacet, température 0, budget de contexte 8 192 tokens, 25 étapes max) :

- `cargo run -p tacet-cli -- eval --filter read_dedup` (1 tâche, 1 passe) : `R21_repeat_read_dedup` réussit avec **19 459** tokens totaux, 17 appels d'outils, 9 appels `read_vault`, 59 % de cache KV hit, ~8 473 tokens de prompt effectif, ~891 tokens bruts évités et aucune compaction d'historique. Une passe unique antérieure de la même commande sur le même commit a pris une route différente et consommé 32 519 tokens avec 19 appels d'outils : une passe R21 est donc une estimation ponctuelle, pas un score stable.
- `cargo run -p tacet-cli -- eval --filter vault --runs 3` sélectionne **5** tâches (`R05`–`R08` plus `R19_vault_only_seal`, le filtre correspondant à la catégorie comme à l'identifiant) : pass@1 **13/15 (86,7 %)**, pass^k **60,0 %**, médiane **82 012** tokens totaux par passe (p90 135 292 ; 292 647 sur les 15 exécutions de tâches), prompt effectif médian ~42 332 (p90 ~58 710, 53,8 % de cache hit moyen), 101 appels d'outils et 37 appels `read_vault` sur les 3 passes, médiane Rust 367 ms / LLM 53 159 ms. Médianes par tâche : `R05` 13 199, `R06` 39 802, `R07` 4 944, `R08` 9 536, `R19` 16 554 tokens. Deux passes échouent au plafond d'appels d'outils : `R06` passe 1 (27 appels, la synthèse forcée a manqué l'équipe responsable) et `R07` passe 3 (3 appels, la synthèse forcée n'a pas répondu). Aucun bras baseline raw n'a été lancé dans cette mesure : aucun delta actuel en pourcentage n'est cité.
- Aucune tâche eval n'isole le résumé des arguments `write_file` rejoués (#97) ; son comportement est couvert par les tests unitaires/intégration, sans chiffre de benchmark revendiqué.

Référence historique (9 décembre 2026, commit `84cb6e9`, avant le contexte de travail budgété en tokens et la déduplication des observations) : une passe est une estimation ponctuelle, pas une barre d'erreur, et même k=9 n'est pas un chiffre figé. Deux runs k=9 indépendants des quatre tâches vault alors sélectionnées par `--filter vault --runs 9 --temp 0` (borne à 3) plaçaient Tacet à **27 304** et **27 856** tokens médians par passe contre **61 889** et **73 532** pour la baseline raw (**−55,9 %** à **−62,1 %**), prompt effectif 10 395–11 142 contre 53 276–56 559 (**−80,3 %/−80,5 %**), cache KV 61–62 % contre 19–23 %. Aucune tâche ne s'inversait alors dans l'un ou l'autre run : `R05` −42,8 %/−68,0 %, `R06` −69,1 %/−70,1 %, `R07` −13,5 %/−14,4 %, `R08` −72,2 %/−72,4 %. Tacet le payait en appels d'outils (102–115 contre 80–88) ; la latence médiane était équivalente (23,3–26,8 s contre 20,5–27,0 s). Les inversions par tâche citées plus haut (`R05` +32,1 %, `R07` +29,5 %) étaient des artefacts de passe unique : le total du bras raw varie avec la chance au cache, et une passe k=3 antérieure sur ce même sous-ensemble affichait −60 %. Un total de sous-ensemble tiré d'une seule passe n'est pas une mesure.

---

## Démarrage rapide

### Prérequis

- **Chaîne d'outils Rust** : Rust stable avec Cargo (composants `rustfmt` et `clippy` pour les vérifications du dépôt, comme en CI). Aucune chaîne d'outils Node/npm n'est nécessaire : le frontend du dashboard est un ensemble statique HTML/CSS/JS committé.
- **Dashboard desktop Linux (et vérifications CI de tout le workspace)** : `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libsoup-3.0-dev`, `libjavascriptcoregtk-4.1-dev` et `librsvg2-dev`, les mêmes paquets que ceux installés par l'étape CI de vérification, par exemple `sudo apt-get install -y --no-install-recommends libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev librsvg2-dev`. La fenêtre nécessite une session graphique ; un environnement headless peut compiler la coquille et lancer les tests de bibliothèque/intégration sans serveur d'affichage.
- **Dashboard desktop macOS** : en amont, Tauri 2 liste les Xcode Command Line Tools (`xcode-select --install`). La CI de ce dépôt est uniquement Linux : les prérequis GUI macOS n'ont donc pas été vérifiés ici.
- **Dashboard desktop Windows** : en amont, Tauri 2 liste Microsoft C++ Build Tools et le runtime WebView2. La CI de ce dépôt est uniquement Linux : les prérequis GUI Windows n'ont donc pas été vérifiés ici.

Pour lancer le dashboard, démarrez d'abord le daemon puis lancez `cargo run -p tacet-dashboard` dans un terminal graphique, comme indiqué dans [Dashboard desktop Tacet](#dashboard-desktop-tacet).

### 1. Configurer `.env`
Copie `.env.example` vers `.env` et ajoute ta clé API compatible OpenAI (OpenCode Go, OpenRouter, Ollama, xAI...) :

```bash
cp .env.example .env
```

```env
TACET_API_BASE_URL=https://opencode.ai/zen/go/v1
TACET_API_KEY=ta_cle_api_ici
TACET_MODEL=deepseek-v4.1-flash
TACET_CONTEXT_TOKEN_BUDGET=8192
TACET_HISTORY_MAX_CHARS=40000
TACET_HISTORY_KEEP_RECENT_TURNS=2
TACET_DB_PATH=.tacet/tacet.sqlite
TACET_DAEMON_SOCKET=.tacet/daemon.sock
TACET_DAEMON_HEALTH=.tacet/daemon-health.json
TACET_DAEMON_API_BIND=127.0.0.1:7878
TACET_DAEMON_SHUTDOWN_GRACE_SECS=10
```

`TACET_DB_PATH` est optionnel et vaut par défaut `.tacet/tacet.sqlite`. Le chat interactif, `tacet resume` et le daemon ouvrent la base des sessions.

`TACET_CONTEXT_TOKEN_BUDGET` vaut 8 192 tokens estimés par défaut. L'estimateur est local et déterministe (~4 caractères par token, tokens partiels arrondis au supérieur ; aucun appel réseau ni tokenizer). Le budget est réparti en quatre parts : prompt système 10 % (~819 tokens), `SessionHistory` compacté 45 % (~3 686 tokens), contexte de travail du tour 35 % (~2 867 tokens) et marge de réponse 10 % (~819 tokens). La saisie utilisateur en cours est comptée dans la part de travail.

Au démarrage du chat interactif, de `tacet ask` ou de `tacet task` (depuis la racine du worktree de la tâche), Tacet charge automatiquement les instructions du dépôt depuis `AGENTS.md` (avec repli sur `.tacet/instructions.md` si `AGENTS.md` est absent). Les liens symboliques sont rejetés, et les instructions chargées sont tronquées de façon déterministe avec une mention `[truncated to system budget]` afin que le prompt système composé reste dans la part système de 10 % de `TACET_CONTEXT_TOKEN_BUDGET`. Les compétences d'espace de travail `.tacet/skills/*.md` sont découvertes avec leur nom et un résumé d'une ligne (depuis le frontmatter ou le premier titre/paragraphe), listés de façon compacte dans le prompt système ; leur markdown complet n'est chargé qu'à la demande via `read_skill(name)` et passe par le même plafond `OutputVault`, tandis que les dossiers ou fichiers de compétences symboliques sont ignorés.

Le chat interactif et `tacet resume` chargent les règles de permissions optionnelles du workspace depuis `.tacet/permissions.json` si le fichier existe. Chaque règle `allow` ou `deny` contient un nom `tool` exact et un `prefix` optionnel comparé aux valeurs d'arguments de type chaîne de premier niveau (par exemple `{"tool":"run_shell","prefix":"cargo test"}`). `deny` prime toujours sur `allow` ; les appels non concernés passent par la porte active (invite `--confirm-writes` ou tout-autoriser). Passer `--confirm-writes` à `tacet` ou `tacet resume` demande `[y/N/a]` avant `write_file`, `edit_file`, `run_shell` et `git_commit` (`a` autorise le reste de la session). Un fichier mal formé échoue par sécurité au démarrage.

Le chat interactif, `tacet ask` et `tacet resume` chargent aussi des serveurs MCP stdio optionnels depuis `.tacet/mcp.json` :

```json
{
  "mcpServers": {
    "example": {
      "command": "mcp-server-example",
      "args": [],
      "timeout_ms": 10000
    }
  }
}
```

Un fichier absent signifie aucun outil MCP. Chaque serveur est lancé sur stdio en JSON-RPC 2.0 (`initialize`, puis `tools/list`) et ses outils sont enregistrés sous `mcp__<server>__<tool>`, avec des résultats soumis au même budget `OutputVault`. `timeout_ms` vaut `10000` par défaut (`0` utilise la valeur par défaut). Une erreur de parsing de la config ou un serveur en échec est signalé par un avertissement `[mcp]` non bloquant sur stderr puis ignoré.

Le chat interactif et `tacet resume` gèrent des commandes slash locales sans consommer de tokens avant l'envoi au LLM : `/help` liste les commandes, `/cost` affiche la télémétrie cumulée de la session (tokens et temps), `/skills` liste les compétences découvertes dans `.tacet/skills/*.md`, `/permissions` montre le mode de permissions actif et les règles du workspace, et `/clear` démarre une nouvelle session avec le même prompt système et supprime la transcription précédente.

Au démarrage, `tacet` (bannière interactive, `ask`, `task`) et `tacet-daemon` (ligne de log JSON `effective_config` sur stderr) affichent un résumé compact de la configuration effective (`model`, `context_token_budget`, `history_max_chars`, `history_keep_recent_turns`, `max_steps`, `max_tool_calls`, indiqué `unset` sans plafond d'appels), chaque valeur marquée `(default)` ou avec le nom de la variable d'environnement qui la remplace. Les surcharges Tacet reconnues chargées depuis `.env` et différentes des valeurs par défaut sont aussi listées par leur nom, jamais les valeurs ni les secrets ; `tacet task --json` garde son rapport JSON sur stdout et écrit le résumé sur stderr. Le pied de budget des résultats d'outils affiche toujours les étapes restantes, n'ajoute les appels d'outils restants que si `TACET_MAX_TOOL_CALLS` est défini, et utilise les libellés explicites `last step` / `last call` quand l'enveloppe atteint zéro.

Pendant un tour, un résultat d'outil est envoyé en entier à l'étape qui le consomme, puis remplacé dans le scratchpad exposé au modèle par une référence compacte donnant l'outil, le call id, la taille et l'entrée de vault ; le tour archivé garde les entrées complètes. Les requêtes `write_file` exécutées sont résumées dans le contexte exposé au modèle après exécution : l'appel d'outil rejoué garde son id et son nom mais ne porte plus qu'un résumé JSON compact et valide (`{"path":"...","summary":"wrote N bytes to ..."}`, ou un résumé d'erreur borné en cas d'échec) ; les arguments complets restent dans le tour archivé pour l'audit/UI et ne sont jamais rejoués au modèle. Avant repli, un résultat non vaulté est stocké dans l'`OutputVault`, si bien que `read_vault` reste le seul moyen de récupérer le texte complet. Les références ne sont jamais tronquées : si la part de travail est dépassée, les paires requête/résultat les plus anciennes sortent entières de la projection modèle tandis que l'archive garde toutes les entrées, et un résultat `read_vault` replié continue de pointer vers son vault d'origine sans créer de vault imbriqué. Un plafond de sécurité par résultat s'applique via `enforce_output_budget` dans la part de contexte de travail : les sorties plus grosses gardent début (45 %) + fin (55 %) et sont vaultées, sans vault imbriqué. Un registre d'observations propre au tour enregistre les observations réussies par version de fichier (chemin normalisé, hash de contenu, plage servie) ou par nom d'outil + arguments normalisés + empreinte de sortie pour les autres sorties ; une répétition exacte renvoie une courte référence `unchanged since observation N (call M, sha256 ...)` dans le budget sans re-vaultér, un `write_file` réussi invalide ce chemin, et une sortie modifiée ou un nouveau tour est toujours servi en entier. `TACET_HISTORY_MAX_CHARS` (40 000 par défaut) reste un plafond secondaire en caractères pour la compaction de l'historique, en plus de la part de 45 % en tokens (~14 744 caractères au budget par défaut).

### 2. Compiler & Lancer

```bash
# Lancer les tests unitaires
cargo test --workspace

# Lister les modèles disponibles sur ton fournisseur
cargo run -p tacet-cli -- models

# Daemon headless sur une socket Unix locale (SIGTERM/SIGINT pour un arrêt propre)
cargo run -p tacet-daemon

# Chat interactif avec Ticket Télémétrie en direct (la session est persistée et son id affiché)
cargo run -p tacet-cli

# Reprendre une session persistée
cargo run -p tacet-cli -- resume <session-id>

# Question rapide (one-shot)
cargo run -p tacet-cli -- ask "Liste les crates du projet et résume ARCHITECTURE.md"

# Vérification de l'environnement et configuration locale (.tacet/config.json + .gitignore, hors-ligne)
cargo run -p tacet-cli -- init

# Contrôle en lecture seule pour CI/agents (n'écrit rien), ou rapport JSON
cargo run -p tacet-cli -- init --check --json

# Tâche non interactive dans une branche/worktree isolé (sans push ni PR par défaut)
cargo run -p tacet-cli -- task "Corrige le test du parseur"

# Rapport JSON, push opt-in et PR liée à une issue (ne fusionne jamais)
cargo run -p tacet-cli -- task --json --pr "#73"

# Lancer la suite réaliste de 21 tâches (workspace isolé OrbitPay) et sauvegarder une baseline
cargo run -p tacet-cli -- eval --runs 3 --temp 0 --json-out .tacet/baseline.json

# Comparer une modification du harnais contre la baseline (pass@1, pass^k, médiane/P90)
cargo run -p tacet-cli -- eval --runs 3 --temp 0 --baseline .tacet/baseline.json

# Comparer Tacet vs baseline Raw sans optimisation, ou filtrer par catégorie/ID
cargo run -p tacet-cli -- eval --mode compare --filter vault

# Lister toutes les tâches disponibles hors-ligne (sans clé API)
cargo run -p tacet-cli -- eval --list --suite all

# Lancer les 4 scénarios d'agent de code (édition chirurgicale, vault, subagent)
cargo run -p tacet-cli -- eval --suite coding --runs 1 --temp 0
```

Le chat interactif et `tacet ask` affichent les tokens de réponse en direct au fil des événements `EngineEvent::AnswerDelta` du flux SSE du fournisseur (avec repli sur la réponse finale si aucun delta n'arrive). Dans le chat interactif (y compris `tacet resume`), `Ctrl+C` pendant un tour demande son annulation via un `CancellationToken` : le tour s'arrête, rien n'est persisté pour lui et l'invite revient.

Les chats interactifs persistent uniquement les messages propres `system`/`user`/`assistant` dans `messages`, et stockent séparément les archives d'outils terminées dans `archived_turns` avec une rétention FIFO bornée. Les messages d'un tour et son archive éventuelle sont écrits dans une seule transaction ; une erreur de persistance arrête la session plutôt que de continuer avec un historique désynchronisé. La reprise recharge uniquement les messages stockés dans `SessionHistory`, réapplique le budget de compaction configuré avant le premier prompt et ne transmet jamais les traces d'outils archivées au LLM. L'`OutputVault` en mémoire n'est pas persisté : les sorties brutes archivées ne survivent pas à un redémarrage du processus.

### Vérification de l'environnement (`tacet init`)

`tacet init` est un contrôle de disponibilité hors-ligne et une initialisation de la configuration locale. Il n'appelle jamais le fournisseur LLM, n'affiche jamais de secret ni de valeur d'environnement complète et n'écrit que dans `.tacet/` et `.gitignore` :

- **CLI d'abonnement (prioritaire)** : sonde `PATH` pour `claude`, `codex`, `agy` et `opencode`, puis lance la commande de statut d'authentification non interactive de chaque CLI (sortie ignorée, seul le code de retour est lu) sans divulguer de secrets ni lire les fichiers SSH/GitHub. Les CLI authentifiés sont listés en premier ; si l'un est détecté, l'absence de `TACET_API_KEY` n'est qu'un avertissement car la clé API est le chemin secondaire.
- **Configuration LLM (secondaire)** : indique si `TACET_API_KEY` est présente (chargement `.env` inclus) et affiche l'URL de base et le modèle configurés sans imprimer la clé ; seuls le schéma, l'hôte et le chemin de l'URL sont affichés (userinfo, query et fragment sont retirés), et une clé absente ou factice n'est un échec que si aucun CLI d'abonnement authentifié n'est détecté.
- **GitHub CLI** : lance `gh auth status` si `gh` est disponible ; un `gh` absent ou non authentifié est un avertissement, pas un échec bloquant, car les tâches locales n'ont pas besoin de GitHub.
- **Configuration locale** : crée `.tacet/` et `.tacet/config.json` (`{"schema_version":1,"dry_run":true}` par défaut) et s'assure que `.gitignore` couvre `.tacet/` (y compris le fichier de jeton local `.tacet/api-token`), `.env` et tout chemin relatif de jeton personnalisé défini par `TACET_DAEMON_API_TOKEN_PATH` (un jeton situé hors du dépôt déclenche un avertissement). Les règles sont évaluées dans l'ordre, donc une négation ultérieure comme `!.env` est bien détectée comme non ignorée. Les entrées existantes de `.gitignore` et les valeurs existantes de la config (y compris un tableau optionnel `checks` pour les projets non-Cargo de `tacet task`, voir [Tâche non interactive](#tâche-non-interactive-tacet-task)) sont préservées et les mises à jour sont idempotentes ; une config non vide invalide n'est jamais écrasée sans `--force`.
- **Dépôt et chemins** : indique si le dossier courant est dans un dépôt git (avertissement sinon) et affiche les chemins résolus de la base locale sessions/tâches, de la config, du jeton, de la socket et de la santé.

Chaque contrôle affiche `OK`, `WARNING` ou `FAILURE` avec une correction actionnable en une ligne ; la commande sort avec un code non nul si un contrôle requis (comme la clé LLM) échoue. Options : `--check` lance les contrôles sans écrire aucun fichier ; `--json` affiche un rapport JSON stable (`schema_version`, `status`, `check_only`, `dry_run`, `writes`, `checks`, `paths`, `error`) sans aucune valeur secrète, y compris pour les erreurs d'options ou de dossier courant ; `--dry-run` / `--no-dry-run` persistent le réglage dry-run ; `--force` réinitialise explicitement une config existante non vide.

Le dry-run est activé par défaut (y compris si `.tacet/config.json` est absent, vide ou contient `dry_run: true`). Tant qu'il est actif, `tacet task --push` et `tacet task --pr` sont refusés au préflight avec un message clair avant tout appel LLM ou écriture dans la base de sessions. Désactivez-le explicitement avec `tacet init --no-dry-run` (persistant) ou `--no-dry-run` sur un appel `tacet task`. Un `.tacet/config.json` mal formé échoue par sécurité.

### Tâche non interactive (`tacet task`)

Exécute une tâche de code autonome sans prompt interactif depuis une branche ou un worktree isolé (la commande refuse `main` et un HEAD détaché). L'entrée peut être un prompt libre, `#<issue>` ou une URL d'issue GitHub (lecture seule via `gh`). L'agent utilise les outils bornés existants et les budgets `EngineConfig` (`TACET_MAX_STEPS`, `TACET_MAX_TOOL_CALLS`), puis la commande résout les vérifications du projet avant le tour et les signale au préflight :

- **Dépôts Cargo** (un `Cargo.toml` à la racine du dépôt/worktree) : les vérifications Rust intégrées `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` et `cargo test --workspace` restent inchangées.
- **Autres dépôts** : des vérifications structurées optionnelles se configurent dans `.tacet/config.json` sous `checks` (tableau d'objets `{"name":"...","program":"...","args":["..."]}`) ou via le drapeau répétable `--check '<JSON>'` (le drapeau remplace le fichier). Chaque programme s'exécute directement avec son tableau d'arguments, sans shell ; programmes vides, enveloppes/métacaractères shell, chemins dangereux et config invalide sont rejetés au préflight. Le délai par vérification et la capture bornée des sorties restent identiques.
- **Aucune vérification configurée sur un dépôt non-Cargo** : le préflight n'échoue pas. Les vérifications sont marquées `skipped` avec une raison explicite dans le rapport texte, le rapport JSON (`checks_skipped_reason` et le statut de l'étape `checks`) et la vue web des tâches ; le tour agent s'exécute quand même et le commit local est créé si des fichiers ont changé.

Ce n'est que si toutes les vérifications passent (ou sont explicitement ignorées) qu'elle crée un commit local contenant uniquement les fichiers modifiés pendant le tour ; `.env`, `.tacet/` et tout contenu ressemblant à un secret sont refusés, et les changements préexistants non liés restent intacts. L'ordre reste strict : après le tour et avant le commit ; toute vérification configurée en échec bloque le commit. En cas d'échec d'une vérification, `tacet task` peut lancer un tour de réparation borné sur le même moteur (par défaut `--max-retries 1`, configurable dans `0..=3`, avec `retries_used` et `max_retries` enregistrés dans le rapport).

Par défaut, rien ne touche au dépôt distant. Tant que le réglage dry-run de `.tacet/config.json` est actif (le défaut, voir [`tacet init`](#vérification-de-lenvironnement-tacet-init)), `--push` et `--pr` sont refusés avec une erreur de préflight claire ; désactivez-le avec `tacet init --no-dry-run` ou le drapeau ponctuel `--no-dry-run`. `--push` pousse la branche vers `origin` ; `--pr` ouvre en plus une PR vers `main` (implique `--push`) et ne fusionne jamais. `--json` n'affiche que le rapport JSON stable avec statut, étapes, tokens, durée, fichiers modifiés et résumé du diff, résultats des vérifications, références de commit/PR et l'étape/erreur en échec le cas échéant. Toute étape en échec sort avec un code non nul. L'état de la tâche (id de session, statut, étapes et vérifications) est stocké dans la table `task_runs` de la base SQLite des sessions ; `tacet resume <session-id>` permet de reprendre la conversation persistée.

`--json-report <path>` écrit en plus un fichier JSON de télémétrie compact (réussite/échec, tentatives, tokens prompt/complétion, durées Rust/LLM et caractères bruts/envoyés) sans secret, variable d'environnement ni chemin local ; ne committez jamais les rapports générés. Pour dogfooder Tacet sur son propre dépôt, `sh scripts/dogfood.sh "<prompt ou #issue>"` crée un worktree et une branche jetables depuis `HEAD`, lance `tacet task` avec `--max-retries 2`, une vérification `cargo test --workspace` et `--json-report` (chemin surchargeable via `TACET_DOGFOOD_REPORT`), affiche le chemin du rapport et supprime le worktree et la branche à la sortie ; voir [docs/DOGFOODING.md](docs/DOGFOODING.md).

### Daemon headless (socket Unix)

`tacet-daemon` expose le même moteur derrière une socket Unix locale avec des requêtes JSON délimitées par des sauts de ligne. La socket est réservée au propriétaire (`0600`), les sessions sont persistées dans SQLite avec la rétention bornée par défaut, et les traces d'outils archivées ne sont jamais rechargées dans l'historique LLM.

Variables d'environnement : les existantes `TACET_API_KEY`, `TACET_API_BASE_URL`, `TACET_MODEL`, `TACET_DB_PATH` et les budgets du moteur, plus `TACET_DAEMON_SOCKET` (défaut `.tacet/daemon.sock`), `TACET_DAEMON_HEALTH` (défaut `.tacet/daemon-health.json`), `TACET_DAEMON_API_BIND` (défaut `127.0.0.1:7878`), `TACET_DAEMON_SHUTDOWN_GRACE_SECS` (défaut `10`), `TACET_SCHEDULES_PATH` (défaut `.tacet/schedules.json`), `TACET_SESSION_MAX_TURNS_PER_DAY` (défaut `100`), `TACET_SESSION_MAX_TOKENS_PER_DAY` (défaut `1000000`), `TACET_TASK_MAX_RUNS_PER_DAY` (défaut `50`) et `TACET_TASK_MAX_TOKENS_PER_DAY` (défaut `2000000`).

```bash
# Lancer le daemon (logs JSON structurés sur stderr)
cargo run -p tacet-daemon

# Exemples de requêtes, un objet JSON par ligne, avec un client socket Unix comme socat
printf '%s\n' '{"op":"health"}' | socat - UNIX-CONNECT:.tacet/daemon.sock
printf '%s\n' '{"op":"turn","session_id":"demo","prompt":"Bonjour"}' | socat - UNIX-CONNECT:.tacet/daemon.sock
```

Pour une installation Linux pas à pas (script d'installation, service utilisateur systemd et panneau web local), voir le [guide d'installation](docs/INSTALL.fr.md). Pour le déploiement en service (unité systemd, logs, contrôles de santé, sauvegarde/restauration SQLite en ligne et dépannage), voir le [guide d'exploitation](docs/OPERATIONS.md) (en anglais).

### Jobs planifiés et limites quotidiennes

Le daemon charge `TACET_SCHEDULES_PATH` au démarrage (un fichier absent signifie aucun job planifié). Le document JSON est soit `{"schedules": [...]}` soit un tableau racine :

```json
{
  "schedules": [
    {
      "id": "weekday-summary",
      "schedule": "0 8 * * 1-5",
      "session_id": "summary",
      "prompt": "Résume l'état du projet.",
      "enabled": true
    }
  ]
}
```

Chaque job a un `id` unique, une `schedule` cron UTC à 5 champs (`minute heure jour-du-mois mois jour-de-semaine`, avec listes, plages, pas et noms `JAN`-`DEC` / `SUN`-`SAT` ; quand aucun des deux champs de jour ne commence par `*`, l'un ou l'autre suffit ; sinon les deux doivent correspondre), un `session_id`, un `prompt` et un `enabled` optionnel (défaut `true`). Un JSON invalide, une expression cron invalide, un champ requis vide ou un id dupliqué font échouer le démarrage avec une erreur claire dans les logs et un code de sortie non nul. Les jobs désactivés sont ignorés. Un job dû passe par le même pipeline de tour que les requêtes socket (reprise et compaction de l'historique, moteur, persistance atomique des messages, de l'archive et de l'usage), sans exécution concurrente pour un même job ou une même session.

Les plafonds quotidiens s'appliquent par session et par jour UTC aux tours socket comme aux tours planifiés avant leur démarrage. `TACET_SESSION_MAX_TURNS_PER_DAY` plafonne les tours terminés et `TACET_SESSION_MAX_TOKENS_PER_DAY` les tokens prompt + complétion terminés ; `0` désactive le plafond correspondant. Les compteurs sont persistés dans `daily_session_usage`, survivent aux redémarrages, ne comptent que les tours terminés, sont indépendants par session et repartent à minuit UTC. Un tour refusé renvoie une erreur structurée `session_limit_exceeded` (ou enregistre un run planifié en échec) en précisant le plafond de tours ou de tokens atteint.

Les tâches partagent aussi un budget quotidien UTC persisté entre les lancements CLI directs et ceux de l'API (`daily_task_usage`) : `TACET_TASK_MAX_RUNS_PER_DAY` plafonne les lancements et `TACET_TASK_MAX_TOKENS_PER_DAY` les tokens prompt + complétion consommés (`0` désactive un plafond). Les tokens de chaque réponse du modèle sont persistés avant l'exécution de ses appels d'outils, si bien qu'une tâche tuée par timeout, arrêt d'urgence ou crash compte quand même les tokens déjà consommés ; le compteur est contrôlé avant le lancement et avant chaque appel au modèle, ne repart jamais à zéro au redémarrage ni entre CLI et daemon, et renvoie une erreur structurée `task_budget_exceeded` (`429` sur l'API, `error_code: "task_budget_exceeded"` dans le rapport de tâche) au lieu de laisser filer une tâche. L'usage et les limites du jour UTC figurent dans `GET /v1/health` sous `task_budget` et dans le panneau web.

Chaque action sensible laisse une ligne d'audit bornée et caviardée dans SQLite (`audit_events`, migration v5 : création de session, soumission/fin/échec de tour, lancement/fin/échec/interruption de tâche, actions git commit/push/PR, arrêt d'urgence/réinitialisation, changements de config/dry-run). Les résumés sont tronqués à 200 caractères et les valeurs ressemblant à des secrets sont caviardées avant persistance ; clés API, jetons, prompts et sorties brutes d'outils ne sont jamais stockés. La rétention est FIFO avec 1 000 événements / 512 Kio par défaut.

L'état des jobs, l'historique borné des runs (FIFO plafonné à 256 entrées et 64 Kio) et l'usage quotidien vivent dans le schéma SQLite v2 additif, préservé par le schéma v3 actuel qui ajoute les `turn_metrics` persistées (décrites dans [API HTTP locale en lecture seule](#api-http-locale-en-lecture-seule)). Chaque job stocke sa prochaine échéance et son résultat. Au redémarrage, un job actif en retard rattrape au plus une fois, puis avance à l'occurrence suivante après l'heure courante ; les périodes manquées sont sautées et une période déjà terminée n'est jamais rejouée. Un job en échec enregistre son échec et avance comme un succès sans bloquer les autres jobs ; aucun message, archive ou usage partiel n'est écrit en cas d'échec. Les runs planifiés réussis et échoués sont journalisés en JSON structuré sur stderr avec id du job, id de session, résultat, tokens et code d'erreur, jamais de prompt ni de secret.

L'instantané de santé est écrit atomiquement (fichier temporaire puis renommage) avec `pid`, `started_at`, `state` (`starting`, `ready`, `busy`, `shutting_down`, `stopped`), `turns_completed`, `turns_failed`, `last_turn_at` et un résumé `scheduler` (`enabled_jobs`, `next_due_at`, `last_run_at`, `last_run_job_id`, `last_run_outcome`, `last_run_tokens`, `max_turns_per_day`, `max_tokens_per_day`), et renvoyé aussi par `{"op":"health"}`. Il ne contient jamais de prompt ni de clé API. `SIGTERM` et `SIGINT` arrêtent l'acceptation des connexions et la planification de nouveaux runs, attendent la fin et la persistance des tours en cours dans la limite du délai de grâce, écrivent `stopped`, suppriment la socket et sortent avec le code `0` ; un second signal ou un délai expiré force la sortie sans prétendre avoir persisté le tour. Un JSON invalide ou une opération inconnue renvoie une erreur structurée sans arrêter le daemon. Les lignes de requête sont limitées à 1 Mio ; une ligne trop grande renvoie une erreur structurée `request_too_large` et est ignorée sans affecter les autres requêtes. Le prompt système, le premier tour et l'archive d'une nouvelle session sont validés dans une seule transaction du store : un tour en échec n'évince donc jamais une session existante.

### API HTTP locale

`tacet-daemon` expose aussi une API JSON/SSE sur un écouteur TCP loopback, en parallèle de la socket Unix. `TACET_DAEMON_API_BIND` vaut par défaut `127.0.0.1:7878` ; toute adresse non loopback (autre que `127.0.0.0/8` ou `::1`) est refusée au démarrage avec une erreur structurée `non_loopback_api_bind`, une adresse invalide échoue avec `invalid_api_bind`, et un échec de bind sort en erreur (`api_bind_failed`) sans laisser la socket Unix derrière lui. L'API n'a ni TLS, ni accès distant : gardez-la sur loopback. Les requêtes doivent porter un seul en-tête `Host` désignant `localhost`, une adresse `127.0.0.0/8` ou `[::1]` ; tout autre `Host`, ou un `Host` absent, renvoie une erreur structurée `403` (`forbidden_host`). Les en-têtes HTTP/1 (ligne de requête et champs inclus) sont plafonnés à 32 Kio et 64 champs, avec un rejet en `431` ou une fermeture de connexion au-delà. Les routes de lecture (`GET`) restent en lecture seule et sans authentification, via une connexion SQLite en lecture seule ; les routes inconnues renvoient un JSON `404` structuré.

Les routes d'écriture (`POST`) exigent le jeton local `Authorization: Bearer <token>`, lu depuis `TACET_DAEMON_API_TOKEN` ou depuis un fichier de jeton (défaut `.tacet/api-token`, surchargeable avec `TACET_DAEMON_API_TOKEN_PATH`). Sans jeton d'environnement et si le fichier est absent, le daemon génère au démarrage un jeton aléatoire de 32 octets dans un fichier réservé au propriétaire (`0600`) ; un fichier existant lisible par le groupe ou les autres fait échouer le démarrage. Les jetons sont comparés en temps constant, jamais journalisés, et jamais acceptés dans une URL ou une query string (`400 query_not_allowed`). Un jeton absent ou incorrect renvoie `401 unauthorized` avant toute recherche de route ou de session, sans révéler si une session existe. Si un en-tête `Origin` est présent, il doit être une origine loopback `http://` ou `https://` (`403 forbidden_origin` sinon). Les écritures doivent déclarer `Content-Type: application/json` (`415` sinon) et un seul `Content-Length` (`411` s'il manque, `413` au-delà de 64 Kio) ; le corps doit être un objet JSON. Seules les routes `GET` et les routes `POST` ci-dessous sont acceptées ; toute autre méthode renvoie un `405` structuré sans toucher à l'état.

| Endpoint | Comportement | Bornes |
|---|---|---|
| `GET /v1/health` | `HealthSnapshot` existant, sans secret. | ≤ 16 Kio |
| `GET /v1/sessions?limit=&before=` | Résumés de sessions triés par `updated_at` décroissant (égalité par `id` croissant), avec `message_count` et `archived_count`, plus un champ additif optionnel `title` s'il est défini ; jamais de prompts ni de sorties d'outils. | défaut 50, max 200 ; `before` accepte le curseur `next_before` ou un timestamp Unix |
| `GET /v1/sessions/{id}` | Métadonnées de session (champ additif optionnel `title`) et `messages` permanents (`position`, `role`, `content`, `created_at`), uniquement `system`/`user`/`assistant` ; `404` structuré si inconnue. | 1 000 messages / 512 Kio de contenu / 4 Mio de réponse, sinon `413` structuré |
| `GET /v1/sessions/{id}/archive?limit=&before=` | Tours d'outils archivés (`turn_index`, `payload`, `created_at`) triés par `turn_index` décroissant, séparés de `messages` ; `before` est un `turn_index` exclusif. | défaut 20, max 100 ; 256 Kio par payload, 1 Mio par page |
| `GET /v1/sessions/{id}/metrics?limit=` | Résumés `TurnMetrics` sûrs persistés, `turn_index` décroissant (sous `summary`, mêmes champs que `metrics` d'un tour socket) ; liste vide structurée s'il n'y en a pas, `404` si session inconnue. | défaut 50, max 200 ; page 1 Mio |
| `GET /v1/events` | Flux SSE `text/event-stream` des tours socket/planifiés/API en direct, interruptions, créations de session, changements de statut de tâche, résultats du planificateur et événements `emergency_stop_changed` (enveloppe `session_id: "system"`), plus des commentaires `: keepalive` au repos. | file bornée par abonné (256 événements) ; un abonné lent reçoit `event: error` (`subscriber_lagged`) puis est déconnecté ; textes libres tronqués à 16 Kio ; JSON d'événement ≤ 64 Kio |
| `POST /v1/sessions` | Crée une session (optionnel `{"title":"..."}`), persiste son titre et son message système initial ; renvoie `201` avec `{"session":{"id","created_at","updated_at","title"?}}`. | titre ≤ 256 octets |
| `POST /v1/sessions/{id}/turns` | Envoie `{"prompt":"..."}` à une session existante ou nouvellement créée ; renvoie `200` avec `{"ok":true,"session_id","answer","metrics","events"}`. Mêmes budgets `EngineConfig`, limites quotidiennes, persistance et métriques que les tours socket. | prompt ≤ 32 Kio ; tours actifs plafonnés (défaut 4), excès `429 too_many_active_turns` ; un seul tour actif par session (`409 turn_in_progress`) ; `409 interrupted` si annulé |
| `POST /v1/sessions/{id}/interrupt` | Annule le tour actif de cette session (`{"ok":true,"session_id","interrupted":true}` ou `false`) ; interrompre une session inactive est un no-op sûr avec `interrupted:false` ; session inconnue `404 session_not_found`. | |
| `POST /v1/tasks` | Lance `tacet task --json` dans son propre groupe de processus avec `{"input":"#75", "push":false, "pr":false}` (l'entrée est une référence d'issue ou un prompt libre) ; renvoie `202` avec `{"task":{...}}`. Tous les descendants sont tués au délai dépassé, à l'arrêt du daemon, à l'arrêt d'urgence ou à la sortie. Aucun shell n'est impliqué, les règles de sécurité git restent appliquées (jamais de commit sur `main` ; push/PR uniquement avec les booléens explicites), et les métadonnées de tâche sont persistées dans SQLite. | input ≤ 32 Kio ; 2 processus concurrents max par défaut (`429 too_many_task_runs`) ; plafonds quotidiens de tâches (`429 task_budget_exceeded`) ; `409 emergency_stop_active` ; délai global 15 minutes par défaut, stdout plafonné à 512 Kio |
| `GET /v1/tasks?limit=` | Tâches persistées triées par `updated_at` décroissant avec `task_id`, `session_id`, `status`, horodatages et `report` ; survivent aux redémarrages du daemon. Les lignes `running` orphelines d'un redémarrage sont marquées en échec au démarrage ; les tâches arrêtées par l'arrêt d'urgence sont persistées en `interrupted`. | défaut 50, max 200 |
| `GET /v1/tasks/{id}` | Statut et rapport persistés d'une tâche ; `404 task_not_found` si inconnue. | |
| `GET /v1/audit?limit=&before=` | Événements d'audit append-only et caviardés, du plus récent au plus ancien (`id`, `timestamp`, `actor`, `action`, `session_id`, `task_id`, `outcome`, `summary`) ; `before` est un id d'événement exclusif. Ne stocke jamais clés, jetons, prompts ni sorties brutes d'outils ; résumés tronqués à 200 caractères. La rétention FIFO garde les 1 000 derniers événements dans 512 Kio. | défaut 50, max 200 ; page ≤ 1 Mio |
| `POST /v1/emergency-stop` | Écriture loopback authentifiée ; corps optionnel `{"source":"ui"}` (ou `api`/`cli`). Annule tous les tours actifs et tue tous les groupes de processus de tâches actifs (descendants compris), persiste l'état d'arrêt dans SQLite au redémarrage, marque les tâches arrêtées `interrupted`, émet `emergency_stop_changed` sur SSE et audite l'action. Tant que l'arrêt est actif, les nouveaux tours et tâches renvoient `409 emergency_stop_active` sans démarrer de travail. | jeton bearer + `Host`/`Origin` loopback requis (`401` sinon) ; corps borné à 64 Kio |
| `POST /v1/emergency-stop/reset` | Écriture loopback authentifiée ; ne lève l'arrêt d'urgence persisté que sur demande explicite, audite `emergency_stop_reset`, émet `emergency_stop_changed` avec `stopped: false` et réautorise tours et tâches. | jeton bearer + `Host`/`Origin` loopback requis (`401` sinon) |
| `POST /v1/prs/{number}/validate` | Porte de validation humaine explicite d'une PR (jamais automatique) : enregistre une entrée d'audit `pr_validate` (`actor: "ui"`) et, uniquement si `TACET_MERGE_CMD` est configuré, lance cet exécutable de fusion avec le numéro de PR comme seul argument ; renvoie `200` avec `ok`, `number`, `audited`, `merged` et `merge_status` (`success` ou `not_configured`), ou `502 merge_failed` / `504 merge_timeout` après audit. | jeton bearer + `Host`/`Origin` loopback requis (`401` sinon) ; numéro de PR numérique positif ; corps objet JSON ≤ 64 Kio |

Les limites d'écriture se règlent avec `TACET_DAEMON_API_MAX_ACTIVE_TURNS` (défaut `4`), `TACET_DAEMON_API_MAX_TASK_PROCESSES` (défaut `2`) et `TACET_DAEMON_TASK_TIMEOUT_SECS` (défaut `900`) ; `TACET_CLI_BIN` peut pointer vers le binaire `tacet` utilisé pour les tâches (défaut : `tacet` voisin de `tacet-daemon`, puis `PATH`), et `TACET_MERGE_CMD` désigne l'exécutable de fusion optionnel appelé uniquement sur validation humaine authentifiée. Les limites de tours actifs, les plafonds quotidiens de session, les budgets d'étapes/d'outils et les bornes de sortie/délai des tâches rejettent les excès par des erreurs structurées (`429` pour concurrence/quotas quotidiens, `413` pour payloads trop grands) et ne contournent jamais les transactions du store existant. Les tâches lancées par l'API héritent du dossier de travail du daemon : leurs demandes `--push`/`--pr` sont donc aussi refusées tant que le réglage dry-run de `.tacet/config.json` dans ce dossier est actif (le défaut) ; désactivez-le explicitement avec `tacet init --no-dry-run` dans le dossier de travail du daemon avant d'autoriser des mutations distantes.

Un `limit` au-dessus du maximum est plafonné (`limit` dans la réponse est la valeur appliquée) ; zéro, une valeur non numérique ou un encodage pourcent mal formé renvoient une erreur structurée `400`. Les réponses JSON portent `Cache-Control: no-store`, les flux SSE portent `Cache-Control: no-cache`, et les erreurs ont la forme `{"error":{"code":"...","message":"..."}}`. Les flux SSE ouverts se ferment proprement sur `SIGTERM`/`SIGINT` dans le délai de grâce.

Chaque tour socket, planifié ou HTTP réussi écrit ses messages `user`/`assistant`, son archive éventuelle, l'usage quotidien/l'état du planificateur et un résumé `TurnMetrics` sûr dans une seule transaction SQLite (migration v3 `turn_metrics`, avec cascade sur la session). Un tour en échec, interrompu ou non persisté n'écrit rien. La rétention des métriques est FIFO par session et bornée dans `RetentionPolicy` : 200 entrées et 1 Mio par défaut, toute limite nulle rejetée. Pour le déploiement en service, la configuration du jeton, les contrôles de santé, la sauvegarde/restauration SQLite en ligne et le détail de la rétention, voir le [guide d'exploitation](docs/OPERATIONS.md) (en anglais).

Chaque ligne SSE `data:` est une enveloppe JSON aux champs stables `schema_version` (`1`), `cursor` (strictement croissant), `timestamp` (secondes Unix), `session_id` et `type`, plus les champs d'événement assainis : `turn_started` (sans prompt), `tool_started` (`tool_name`, `arguments_json`), `tool_completed` (`tool_name`, `duration_ms`, `raw_chars`, `sent_chars`, `vault_id`), `scratchpad_purged` (`entries_cleared`), `history_compacted` (`removed`, `kept`), `tool_budget_exhausted` (`calls_used`), `turn_completed` (`final_answer`, `metrics` = `MetricsSummary`), `scheduler_run_finished` (`job_id`, `outcome`, `tokens`, `error_code`, `next_run_at`), `session_created` (optionnel `title`), `turn_interrupted` et `task_status_changed` (`task_id`, `status`, `error_code` optionnel). Les événements ne contiennent jamais de prompt système, de jeton ni de secret, et `turn_completed` n'est publié qu'après la persistance réussie.

```bash
curl -s http://127.0.0.1:7878/v1/health
curl -s 'http://127.0.0.1:7878/v1/sessions?limit=10'
curl -s http://127.0.0.1:7878/v1/sessions/demo
curl -s 'http://127.0.0.1:7878/v1/sessions/demo/archive?limit=5'
curl -s 'http://127.0.0.1:7878/v1/sessions/demo/metrics?limit=10'
curl -N -H 'Accept: text/event-stream' http://127.0.0.1:7878/v1/events
TOKEN=$(cat .tacet/api-token)
curl -s -X POST http://127.0.0.1:7878/v1/sessions \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"title":"Session démo"}'
curl -s -X POST http://127.0.0.1:7878/v1/sessions/demo/turns \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"prompt":"Résume le dépôt."}'
curl -s -X POST http://127.0.0.1:7878/v1/tasks \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"input":"#75"}'
curl -s 'http://127.0.0.1:7878/v1/tasks?limit=10'
```

### Panneau de contrôle web local

`tacet-daemon` sert aussi un panneau de contrôle local dans le navigateur sur le même écouteur loopback : ouvrez `http://127.0.0.1:7878/` (ou `/app/`, avec les ressources sous `/app/styles.css` et `/app/app.js` ; adaptez le port si `TACET_DAEMON_API_BIND` diffère). Le frontend est du HTML/CSS/JavaScript simple embarqué dans le binaire du daemon : pas de Node/npm, pas d'étape de build, pas de CDN, police, analytics ni chargement réseau externe. Il utilise l'API d'écriture loopback et le flux SSE de la section précédente ; le dashboard desktop Tauri reste disponible et inchangé.

- **Configuration du jeton** : le panneau demande une fois le jeton d'écriture local via son bouton « Jeton d'API ». Utilisez la valeur de `TACET_DAEMON_API_TOKEN` ou du fichier `.tacet/api-token` réservé au propriétaire (chemin par défaut, voir `TACET_DAEMON_API_TOKEN_PATH`). La page le garde uniquement dans `sessionStorage` pour l'onglet courant et ne l'envoie que dans `Authorization: Bearer` sur les requêtes `POST` ; il n'est jamais intégré au HTML/JS servi, journalisé ou accepté dans une URL. Les vues de lecture (sessions, messages, archives, métriques, santé, tâches) fonctionnent sans jeton. Un jeton absent ou refusé affiche un message clair et conserve l'écriture dans l'interface, sans masquer la cause `401 unauthorized`.
- **Chat et sessions** : lister et créer des sessions, ouvrir les messages permanents, envoyer un prompt avec `POST /v1/sessions/{id}/turns`, suivre les événements SSE en direct de `GET /v1/events` (statut du tour, appels d'outils, notes de scratchpad/compaction, réponse finale et métriques), et utiliser **Arrêter** pour appeler `POST /v1/sessions/{id}/interrupt` avec un retour immédiat dans l'interface. Chaque session dispose aussi d'onglets de lecture pour les tours archivés (`GET /v1/sessions/{id}/archive`) et les métriques persistées (`GET /v1/sessions/{id}/metrics`).
- **Tâches** : lancer `tacet task` depuis une référence d'issue ou un prompt libre via `POST /v1/tasks` avec des cases push/PR explicites, lister les runs persistés, suivre les événements `task_status_changed` et consulter les étapes, tests, résumé de diff, commit et liens de PR `http(s)` sûrs. Un run en échec affiche l'étape en cause et l'erreur ; les limites et erreurs de l'API (par exemple `429 too_many_task_runs`, `413`, `401`, `404`) sont affichées telles quelles plutôt que masquées.
- **PWA et validation humaine de PR** : le panneau sert `/manifest.webmanifest`, `/icon.svg` et `/sw.js` (cache du shell uniquement, thème sombre `display: standalone` ; les réponses API `/v1/*` et SSE ne sont jamais interceptées ni mises en cache) et enregistre le service worker depuis la coquille HTML. La vue Tâches propose un formulaire **Valider une PR** explicite (numéro de PR positif, confirmation, jeton Bearer) qui appelle `POST /v1/prs/{number}/validate` ; la fusion n'a lieu que par cette action utilisateur.
- **Santé et activité** : lire l'instantané de santé du daemon (y compris l'usage quotidien UTC du budget des tâches et l'état d'arrêt d'urgence) et les 100 derniers événements SSE.
- **Arrêt d'urgence et audit** : la vue Santé propose un bouton clairement libellé **Arrêt d'urgence (confirmation requise)** qui demande confirmation, envoie la requête authentifiée `POST /v1/emergency-stop` avec `source: "ui"`, affiche l'état arrêté et les compteurs interrompus, et refuse le nouveau travail jusqu'à ce que **Réinitialiser l'arrêt d'urgence** appelle la route de réinitialisation authentifiée. La section compacte **Journal d'audit** charge `GET /v1/audit?limit=50` et rend chaque champ comme texte inerte.

Les réponses statiques portent une Content Security Policy stricte limitée à la même origine, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `X-Frame-Options: DENY`, des en-têtes `Cache-Control` et des types MIME corrects. Les ressources inconnues renvoient un JSON structuré `404` ; les tentatives de traversée comme `/app/%2e%2e/...` renvoient `400 invalid_path` ; les méthodes autres que `GET` sur les ressources renvoient `405`. Tout contenu LLM, outil, session ou tâche est rendu via des nœuds texte du DOM (`textContent`), jamais comme du HTML, et les liens de PR ne sont cliquables que pour des URL `http`/`https`. Le panneau est responsive jusqu'à la largeur d'un téléphone, utilise des libellés sémantiques, la validation au clavier (Entrée dans le chat, Ctrl/Cmd+Entrée pour les tâches) et des contours de focus visibles.

Vérification navigateur manuelle effectuée pendant le développement : Chromium headless a chargé le panneau embarqué depuis un vrai daemon local (base temporaire de test, jeton local synthétique, sans réseau externe) et a vérifié le rendu, les vues de lecture, la création de session, le chat en streaming scénarisé et le flux Arrêter, le lancement de tâche avec une sortie factice de `tacet`, et que le balisage malveillant dans les sessions/réponses reste du texte inerte. La couverture automatisée se trouve dans `crates/tacet-daemon/tests/web.rs`. En production, gardez l'écouteur sur loopback ; il n'y a ni TLS ni accès distant.

### Dashboard desktop Tacet

`crates/tacet-dashboard` est une fenêtre desktop Tauri 2 en lecture seule branchée sur l'API HTTP/SSE loopback du daemon. C'est un pur client d'API : toutes les requêtes HTTP et SSE passent par le backend Rust via `reqwest`/`tokio` de l'espace de travail, et la fine coquille Tauri les expose par commandes/événements. Le frontend est un ensemble statique HTML/CSS/JS committé, en français, sans outil Node/npm requis. Le dashboard ne lit jamais `.env`, SQLite, les fichiers du moteur, les clés API ni les jetons des passerelles, n'écrit rien dans le daemon et ne le démarre ni ne l'arrête jamais.

Les prérequis sont listés dans [Prérequis](#prérequis). Dans l'environnement de vérification headless, la coquille compilée a seulement été démarrée en fumée sous un affichage X virtuel sans inspection visuelle ; le comportement est couvert par les tests headless et une sonde sur daemon réel.

`TACET_DASHBOARD_API_URL`, lue depuis l'environnement du processus, définit l'URL de base de l'API du daemon (défaut `http://127.0.0.1:7878`, cohérent avec `TACET_DAEMON_API_BIND`). Seules les origines `http://` loopback sont acceptées : `localhost`, `127.0.0.0/8` ou `[::1]`. Toute valeur non loopback ou mal formée est refusée avec un message clair en français ; les identifiants, chemins, requêtes et fragments sont rejetés.

```bash
# 1. Lancer le daemon (API loopback sur 127.0.0.1:7878 par défaut)
cargo run -p tacet-daemon

# 2. Dans un terminal graphique, ouvrir le dashboard (lit TACET_DASHBOARD_API_URL)
cargo run -p tacet-dashboard

# Tests headless de bibliothèque, client, SSE, sécurité et démo (sans affichage)
cargo test -p tacet-dashboard
```

Fonctionnalités :

- **Panneau santé** : état du daemon, tours terminés/en échec, heure du dernier tour et résumé du planificateur via `GET /v1/health`, avec actualisation manuelle et actualisation périodique bornée toutes les 15 secondes.
- **Navigateur de sessions** : liste paginée (`GET /v1/sessions`, défaut 50, plafond serveur 200) affichant uniquement ids, horodatages et compteurs sûrs. La sélection d'une session affiche les messages permanents `system`/`user`/`assistant` dans l'ordre des positions, avec badges de rôle, horodatages et repli/dépli du contenu long ; listes et pages restent bornées.
- **Archive et sorties vaultées** : tours archivés séparés et paginés (`GET /v1/sessions/{id}/archive`, défaut 20, plafond serveur 100) avec demandes d'outils (nom/arguments), aperçus bornés des résultats et références `vault_id`. Un encart explique clairement que les tours archivés sont des données d'audit hors contexte et que le payload brut complet du vault peut avoir expiré ou être indisponible : seule la réponse d'archive de l'API est affichée. Les payloads illisibles retombent sur un rendu texte borné, et chaque chaîne fournie par le daemon est rendue via `textContent`, jamais en HTML.
- **Métriques** : `TurnMetrics` persistées récentes par session (`GET /v1/sessions/{id}/metrics`, défaut 50, plafond serveur 200), les plus récentes d'abord, avec tokens prompt/complétion/cache/total, appels d'outils, caractères bruts/envoyés/économisés, durées Rust/LLM et champs de compaction de l'historique.
- **Télémétrie en direct** : le backend Rust s'abonne à `GET /v1/events`, analyse les trames SSE et émet les événements ordonnés avec id de session, horodatage/curseur, type d'événement et résumés de métriques. Pause/reprise continue de recevoir dans un tampon FIFO borné (500 événements max) puis rejoue dans l'ordre à la reprise. Les reconnexions utilisent un backoff exponentiel borné plafonné à 5 secondes et au plus 5 tentatives consécutives ; le flux se ferme proprement à l'arrêt ou à la fermeture de la fenêtre. Le frontend borne aussi son DOM aux 500 dernières lignes live.
- **Sécurité** : CSP stricte limitée aux ressources locales embarquées et à l'IPC Tauri ; capabilities réduites à `core:event:default` et `core:window:default` ; aucun plugin shell, fichiers, HTTP ou processus, aucun CDN/police/analytics, aucun appel sortant autre que le daemon loopback configuré. L'interface est en français et affiche des erreurs lisibles si le daemon est hors ligne, en cas de délai dépassé, `403 forbidden_host`, `404`, `405`, `5xx`, réponse trop volumineuse ou JSON invalide. Limites connues : lecture seule, sans authentification, sans TLS, loopback uniquement, payloads bruts du vault potentiellement expirés.

### Passerelle Telegram

`tacet-telegram` transmet les messages texte des utilisateurs Telegram autorisés au daemon en cours via sa socket Unix. Elle n'embarque ni moteur, ni base de données, ni SDK Telegram ; le daemon reste seul propriétaire des sessions, de la persistance SQLite, de la compaction et des limites quotidiennes.

Variables d'environnement : `TACET_TELEGRAM_BOT_TOKEN` (jeton de bot BotFather requis ; vide, factice ou mal formé fait échouer le démarrage), `TACET_TELEGRAM_ALLOWED_USER_IDS` (ids numériques d'expéditeurs séparés par des virgules, requis, refus par défaut si vide ou invalide), `TACET_DAEMON_SOCKET` (défaut `.tacet/daemon.sock`), `TACET_TELEGRAM_API_BASE_URL` (défaut `https://api.telegram.org`), `TACET_TELEGRAM_STATE_PATH` (défaut `.tacet/telegram-state.json`), `TACET_TELEGRAM_POLL_TIMEOUT_SECS` (défaut `30`), `TACET_TELEGRAM_RETRY_BACKOFF_MS` (défaut `500`, entre 1 et 30000 ms, exponentiel plafonné à 30 s) et `TACET_TELEGRAM_SHUTDOWN_GRACE_SECS` (défaut `10`). Les ids autorisés sont les valeurs numériques `from.id` renvoyées par Telegram pour les utilisateurs pouvant parler au bot.

```bash
# 1. Renseigner les variables TACET_TELEGRAM_* dans .env en remplaçant le jeton factice par votre jeton de bot
# 2. Lancer le daemon d'abord, puis la passerelle (les deux journalisent en JSON structuré sur stderr)
cargo run -p tacet-daemon
cargo run -p tacet-telegram
```

Seuls les messages texte des expéditeurs autorisés sont traités ; les éditions, commandes, photos, vocaux, fichiers et autres mises à jour non texte sont ignorés, et un expéditeur inconnu ne déclenche jamais de tour daemon ni de réponse. Chaque chat utilise la session déterministe `telegram-<chat_id>`. Les réponses sont envoyées en texte simple (sans mode Markdown), découpées en morceaux ordonnés de 4096 unités UTF-16 maximum (limite Telegram) sans casser les caractères ; une réponse vide n'envoie rien. Les erreurs structurées du daemon comme `session_limit_exceeded` deviennent de courts messages sûrs, et une réponse daemon invalide ou trop grande (plus de 1 Mio) ou une socket indisponible produit un message générique sans arrêter la boucle de sondage. Si Telegram rejette définitivement une réponse (4xx hors 429) ou après épuisement des tentatives bornées d'envoi, l'échec est journalisé, la mise à jour est marquée traitée sans rejouer le tour, et les messages suivants continuent. La passerelle persiste atomiquement uniquement le dernier `update_id` Telegram traité (fichier réservé au propriétaire, fichier temporaire puis renommage) et reprend le sondage après celui-ci au redémarrage, sans rejouer les messages terminés. Un crash entre le tour daemon et l'écriture de l'offset peut rejouer ce message (au moins une fois) ; les sessions et archives du daemon restent dans SQLite. `SIGTERM` et `SIGINT` arrêtent le sondage, laissent le tour et la réponse en cours finir dans le délai de grâce, vident l'état et sortent avec le code `0` ; un second signal force la sortie rapidement. Les logs ne contiennent jamais le jeton du bot, les URL d'API, les prompts ni les réponses.

### Passerelle Discord

`tacet-discord` se connecte au Gateway Discord (WebSocket v10) et transmet les messages texte des utilisateurs autorisés au daemon en cours via sa socket Unix. Elle n'embarque ni moteur, ni base de données, ni SDK Discord ; le daemon reste seul propriétaire des sessions, de la persistance SQLite, de la compaction et des limites quotidiennes.

Variables d'environnement : `TACET_DISCORD_BOT_TOKEN` (jeton de bot requis du Discord Developer Portal ; vide, factice ou mal formé fait échouer le démarrage), `TACET_DISCORD_ALLOWED_USER_IDS` (ids numériques Discord d'utilisateurs séparés par des virgules, requis, refus par défaut si vide ou invalide), `TACET_DAEMON_SOCKET` (défaut `.tacet/daemon.sock`), `TACET_DISCORD_API_BASE_URL` (défaut `https://discord.com/api/v10`), `TACET_DISCORD_GATEWAY_URL` (URL WebSocket `ws://` ou `wss://` explicite optionnelle ; découverte par défaut via `GET /gateway/bot`), `TACET_DISCORD_STATE_PATH` (défaut `.tacet/discord-state.json`), `TACET_DISCORD_RETRY_BACKOFF_MS` (défaut `500`, entre 1 et 30000 ms, exponentiel plafonné à 30 s) et `TACET_DISCORD_SHUTDOWN_GRACE_SECS` (défaut `10`). Les ids autorisés sont les ids numériques Discord des utilisateurs : activez le mode développeur dans Discord, puis faites un clic droit sur un utilisateur et choisissez Copier l'identifiant.

Dans le Discord Developer Portal, créez un bot, activez **Message Content Intent** dans ses réglages Bot (nécessaire pour lire le texte des messages), puis invitez-le avec les permissions View Channels, Read Message History et Send Messages. La passerelle demande uniquement les intents `GUILD_MESSAGES`, `DIRECT_MESSAGES` et `MESSAGE_CONTENT`.

```bash
# 1. Renseigner les variables TACET_DISCORD_* dans .env en remplaçant le jeton factice par votre jeton de bot
# 2. Lancer le daemon d'abord, puis la passerelle (les deux journalisent en JSON structuré sur stderr)
cargo run -p tacet-daemon
cargo run -p tacet-discord
```

Seuls les événements `MESSAGE_CREATE` en texte simple d'expéditeurs autorisés sont traités ; les éditions, réactions, pièces jointes seules, embeds seuls, messages système et contenus vides sont ignorés, et les autres utilisateurs, bots, webhooks et le bot lui-même ne déclenchent jamais de tour daemon ni de réponse. Chaque salon utilise la session déterministe `discord-<channel_id>`, et les événements sont traités séquentiellement. Les réponses sont publiées dans le même salon en texte simple avec `allowed_mentions` fixé à `{"parse": []}` pour ne jamais mentionner utilisateurs ou rôles, découpées en morceaux ordonnés de 2000 unités UTF-16 maximum (limite Discord) sans casser les caractères ; une réponse vide n'envoie rien. Les erreurs structurées du daemon comme `session_limit_exceeded` deviennent de courts messages sûrs, et une réponse daemon invalide ou trop grande (plus de 1 Mio) ou une socket indisponible produit un message générique sans arrêter la passerelle. Les réponses REST Discord `429` respectent `retry_after` avec des tentatives bornées, les erreurs transitoires `5xx` ou réseau sont réessayées avec un backoff borné, et les réponses `4xx` hors 429 sont définitives et jamais réessayées. Après épuisement des tentatives ou en cas d'échec définitif d'envoi ou du daemon, l'échec est journalisé et l'état des messages traités avance (lettre morte) sans rejouer le tour daemon ; les messages suivants continuent. Le WebSocket Gateway gère `HELLO`/heartbeat avec suivi de `HEARTBEAT_ACK`, `IDENTIFY`/`READY`, `RESUME` avec l'id de session, la séquence et l'URL de reprise stockés, et retombe sur un nouvel `IDENTIFY` en cas de session invalide ou de code de fermeture non reprisable, avec un backoff exponentiel borné plafonné à 30 s. Les événements sont traités séquentiellement depuis une file bornée ; si la file se remplit pendant un tour lent, la passerelle se reconnecte avec `RESUME` sans avancer la séquence afin que Discord rejoue les événements non traités au lieu de les perdre. La passerelle persiste uniquement les ids de messages traités par salon dans une structure bornée (fichier réservé au propriétaire, écriture atomique fichier temporaire puis renommage) après un résultat terminal, afin qu'une reconnexion ou un redémarrage de la passerelle ne déclenche pas un second tour pour le même message ; un crash entre le tour daemon et l'écriture de l'état peut rejouer ce message (au moins une fois), tandis que les sessions et archives restent dans SQLite et qu'un message suivant reprend la même session daemon après un redémarrage de la passerelle ou du daemon. `SIGTERM` et `SIGINT` arrêtent l'acceptation de nouveaux événements, vident les événements déjà en file et laissent le tour et la réponse en cours finir dans le délai de grâce, vident l'état, envoient une fermeture WebSocket propre si possible et sortent avec le code `0` ; un second signal force la sortie rapidement. Les logs ne contiennent jamais le jeton du bot, les en-têtes d'autorisation, les URL du Gateway, les prompts ni les réponses.

---

## Arborescence du workspace

- `crates/tacet-core` — Boucle du moteur, `SessionHistory`, `TurnScratchpad`, `OutputVault`, `TurnMetrics`, `EngineEvent`, client compatible OpenAI.
- `crates/tacet-tools` — Outils natifs Rust asynchrones (`list_files`, `read_file`, `write_file`, `edit_file`, `search_text`, `http_fetch`, `run_shell`, `git`, `github`) et client MCP JSON-RPC stdio ; `read_vault` et `run_subagent` (délégation bornée et non récursive vers un sous-agent au scratchpad purgé) sont déclarés par `tacet-core`.
- `crates/tacet-cli` — Interface de chat terminal avec sessions persistées/reprises, contrôle d'environnement `tacet init` et config dry-run, lanceur de tâches non interactif `tacet task` et lanceur de benchmark `tacet eval`.
- `crates/tacet-daemon` — Daemon local headless sur socket Unix et API HTTP/SSE locale avec routes de lecture et écritures authentifiées bornées, sessions et tâches durables, instantanés de santé atomiques et arrêt propre SIGTERM/SIGINT.
- `crates/tacet-telegram` — Passerelle Telegram en long polling pour les chats autorisés via la socket Unix du daemon, avec offset atomique et arrêt propre.
- `crates/tacet-discord` — Passerelle Discord Gateway v10 WebSocket pour les utilisateurs autorisés via la socket Unix du daemon, avec réponses REST, état atomique des messages traités et arrêt propre.
- `crates/tacet-dashboard` — Dashboard desktop Tauri 2 en lecture seule avec bibliothèque Rust pure (client HTTP/SSE loopback, view-model, tampon d'événements borné) et frontend statique français committé, sans Node/npm requis.
- `crates/tacet-store` — Couche de persistance SQLite synchrone pour sessions, messages, tours archivés, métriques de tours sûres, états de tâches et réglages non secrets, avec rétention FIFO bornée en nombre d'entrées et en octets et migrations ordonnées et transactionnelles (la v3 ajoute `turn_metrics`, la v4 ajoute `task_runs` ; utilisée par la CLI interactive, `tacet task` et le daemon, pas par `tacet-core`).

---

## Limites connues

- **Dashboard en lecture seule** : la fenêtre Tauri ne fait que lire l'API du daemon ; elle ne peut ni envoyer de prompt, ni modifier des sessions, ni vider les archives, ni démarrer ou arrêter le daemon.
- **API loopback sans TLS** : `tacet-daemon` refuse les binds non loopback et vérifie `Host` (ainsi qu'`Origin` en écriture), et les routes d'écriture exigent le jeton bearer local, mais les routes de lecture restent sans authentification et tout client local pouvant joindre le port loopback et lire le fichier de jeton peut écrire ; ne l'exposez pas via un proxy ou un tunnel.
- **Payloads vaultés expirés ou absents** : l'`OutputVault` est borné et uniquement en mémoire, donc les payloads bruts complets peuvent expirer ou disparaître au redémarrage ; la vue archive n'affiche que ce que l'API en lecture seule renvoie encore.
- **Prérequis GUI par plateforme non entièrement vérifiés** : les paquets Linux sont installés en CI et la coquille a été démarrée en fumée sans affichage sous un X virtuel ; les prérequis Tauri macOS et Windows sont ceux attendus en amont et la fenêtre desktop n'y a pas été vérifiée.

---

## Documentation & Gouvernance

- Constitution architecturale : [docs/ARCHITECTURE.fr.md](docs/ARCHITECTURE.fr.md) ([EN](ARCHITECTURE.md))
- Règles pour agents de code : [AGENTS.md](AGENTS.md)
- Workflow (**1 Issue = 1 PR**, PR focalisées, revue indépendante obligatoire pour les gros diffs, `tacet eval` obligatoire pour tout changement de contexte/prompt/mémoire, jamais de merge sans CI verte) : [CONTRIBUTING.md](CONTRIBUTING.md)
- Politique de sécurité et signalement privé des vulnérabilités : [SECURITY.md](SECURITY.md) (en anglais)
- Licence : [Apache-2.0](LICENSE)

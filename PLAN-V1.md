# PLAN-V1 — Périmètre et séquencement de la v1.0 finale

Date de référence : 22/12/2026. Sources : `ROADMAP.md`, `ARCHITECTURE.md`, `AGENTS.md`, `README.md`, `README.fr.md`, `docs/`, et constat du dépôt à cette date.

Ce document définit une **liste fermée** pour la v1.0 finale. Il ne modifie pas `ROADMAP.md` : le diff de renommage à appliquer plus tard est proposé en section 3.

## 1. Définition de la v1.0 finale

**Principe de fermeture** : la v1.0 finale est la version où **tous les lots de la liste ci-dessous sont clos**. Aucun lot ne peut être ajouté à cette liste sans rouvrir explicitement ce document. Un besoin nouveau est soit un correctif nécessaire à un critère de sortie d'un lot existant, soit reporté après la v1.0 (section 2).

### Liste fermée des lots v1.0

La v1.0 finale couvre **11 lots** : le Lot 0 et les Lots A à J. Le Lot K est explicitement hors v1 (section 2).

| Lot | Périmètre | Critère de sortie vérifiable |
|---|---|---|
| **Lot 0 — Drivers abonnement (socle, v0.9)** | Couche `drivers` (trait commun + `claude -p`, `codex exec`, `agy -p`, `opencode run`), détection d'authentification dans `tacet init`, multi-abonnements simultanés, erreurs de quota sans retry en boucle, annulation de l'arbre de processus, driver `api` en second chemin optionnel. | `tacet task` sur une issue réelle tourne via un abonnement, sans clé API, sur **au moins deux drivers différents** (ex. opencode Go/DeepSeek + Gemini) ; un quota épuisé échoue proprement et se reprend au reset. |
| **Lot A — Interface de pilotage (v0.9)** | API daemon en écriture sur loopback, panneau web SSE, interruption de tour, arrêt d'urgence, vues permissions / planning / réglages / quota, gateways Telegram/Discord en lecture seule. | Depuis le panneau : créer une session, envoyer un prompt, interrompre, lancer une tâche, voir audit, quota et santé. |
| **Lot B — Outils dépôt et GitHub (v0.10)** | `write_file`, `edit_file`, outil `git` borné (worktree, branche, commit, push ; jamais `main`, jamais de force-push), outil `github` via `gh`, tests d'intégration de refus. | `tacet task` sur une issue réelle produit une PR liée, sans jamais toucher `main`. |
| **Lot C — Boucle autonome issue → PR (v0.11)** | `tacet task <issue\|prompt>`, `tacet eval` et seuils verts par driver/modèle, relecture par un agent d'un autre modèle, bouton **Valider** comme seul chemin de fusion, file d'issues `ready` une par une, filet de plafonds et d'arrêt. | Sur **5 issues `ready` d'affilée** : PRs produites, CI + relecteur (autre modèle) verts, fusion uniquement après clic **Valider**, aucun dépassement de plafond. |
| **Lot D — Mise en service (v0.12)** | `tacet init` avec détection des drivers d'abord et clé API en second chemin, `scripts/install.sh`, service systemd utilisateur, journal d'audit SQLite, arrêt d'urgence, guides EN/FR. | Sur une **machine vierge** : `init` + service, une mission tourne seule via un abonnement, survit à un reboot, le journal est lisible, tout est annulable. |
| **Lot E — Accès réel : PC + iPhone + Android (v0.13)** | PWA installable, `Tailscale Serve` devant la boucle locale, appairage à usage unique → cookie de session `HttpOnly`/`SameSite=Strict`/`Secure`, révocation et verrouillage, notifications Telegram/Discord, ergonomie mobile et approbation interactive des outils depuis le téléphone. | PWA installée sur **iPhone et Android**, accessible en **4G via Tailscale**, chat SSE fluide, lancer une tâche et approuver une PR depuis le téléphone ; notifications reçues ; aucune exposition publique. |
| **Lot F — Proactivité : déclencheurs (v0.14)** | Scheduler cron UTC + limites journalières, polling GitHub des événements (issues `ready`, commentaires de PR, état CI), dédoublonnage, file bornée, règles `.tacet/triggers.json` et politique d'action, routage par profil et session, réveils tracés dans l'audit. | Une issue `ready` déclenche une tâche **sans intervention** ; une CI rouge relance **au plus N fois** ; aucun doublon. |
| **Lot G — Agents de modèles différents (v0.15)** | Limites de concurrence et `run_subagent` borné, agents = driver + modèle + rôle, échange entre agents par artéfacts sans pollution de contexte, rôles `dev`/`reviewer`/`ops` avec relecteur d'un modèle différent, worktrees distincts, quotas séparés, verrous de branche, cache Cargo partagé, vue d'équipe. | **2 agents de modèles différents** (ex. DeepSeek et Gemini, sur leurs abonnements) collaborent sur une issue — l'un code, l'autre relit — sans collision, quota borné, visible depuis le téléphone. |
| **Lot H — Mémoire et continuité (v0.16)** | Persistance SQLite, mémoire long terme (faits/leçons/règles avec source et date), continuité de mission après crash/reboot, reprise de contexte par résumé et recherche d'archives bornées, purge. | L'agent se souvient d'une règle apprise il y a **5 sessions**, redémarre une tâche interrompue **sans la recommencer**, et tout se purge. |
| **Lot I — Sécurité et confiance (v0.17)** | Sandbox `bwrap`, allowlist d'environnement, permissions fichier et permissions strictes par agent/rôle, approbation interactive, rédaction des secrets dans l'audit, marqueurs `TACET_UNTRUSTED_GITHUB_ISSUE`, refus push `main`/force, tests d'injection, réseau coupé sous `bwrap --unshare-net`, quotas anti-boucle et coupure typée `TACET_BUDGET_EXCEEDED`, audit exportable et vérifiable par chaîne de hachage. | **Banc d'attaque (5 scénarios)** sans évasion de sandbox, sans fuite de secret, sans push non demandé. |
| **Lot J — Distribution et exploitation (v0.18)** | `scripts/install.sh`, `tacet init`, systemd, guides INSTALL/OPERATIONS, releases précompilées Linux x86_64 et arm64 avec checksums et notes, `tacet update` + rollback, migrations SQLite avec sauvegarde vérifiée, restauration guidée atomique, supervision (health-check, logrotate, arrêt d'urgence persistant, dépannage documenté), compatibilité Linux cible et Windows via WSL documenté sans dépendance Node. | `tacet update` passe sur un VPS **sans perte de session** ; rollback fonctionne ; nouveau VPS installé en **< 10 min**. |

### Critère de sortie global de la v1.0

La v1.0 finale est atteinte lorsque, simultanément :

1. les 11 lots de la liste fermée ont leur critère de sortie vérifié et **plus aucune case `[~]` ou `[ ]`** dans le périmètre v1 ;
2. le **Jalon Réel** (les 10 critères cumulatifs de l'actuelle section « utilisé en réel » de `ROADMAP.md`) est validé en conditions réelles VPS + PC + iPhone + Android, y compris les **7 jours consécutifs d'usage réel** ;
3. le tag de release `v1.0` est publié avec binaires et checksums (clôture du Lot J, décision mainteneur).

Le Jalon Réel est la campagne de validation finale du périmètre fermé ci-dessus : il ne crée pas de lot supplémentaire et ne suffit pas, à lui seul, à déclarer la v1.0 si une case du périmètre v1 reste ouverte.

## 2. Hors v1

Est **hors v1.0** tout ce qui n'est pas dans la liste fermée de la section 1. Les éléments ci-dessous sont explicitement exclus ou reportés après la v1.0 :

| Élément hors v1 | Statut | Raison |
|---|---|---|
| **Lot K — Moteur intégré** (`tacet eval --driver`, comparaison moteur intégré vs drivers abonnement, optimisations du moteur Rust, du contexte, des prompts ou des schémas d'outils) | Reporté après v1.0 | Le produit repose sur les drivers d'abonnement ; le moteur intégré reste utilisable seulement comme driver `api` optionnel pour ceux qui ont une clé. `AGENTS.md` interdit de le développer sans besoin mesuré par le banc. Il ne bloque aucun critère v1. |
| **Web Push** | Exclu | Les notifications passent par Telegram/Discord, suffisants pour « PR à valider » et « arrêt d'urgence ». Pas d'infrastructure de push ni d'exposition supplémentaire. |
| **Webhooks GitHub** | Exclu | Le daemon reste en boucle locale + Tailnet privé ; GitHub ne peut pas l'atteindre sans ouvrir un port public. Le polling `gh` couvre les réveils. |
| **Fusion automatique** | Non-objectif permanent | Seul le bouton **Valider** (accord humain) fusionne ; l'agent ne fusionne jamais seul. |
| **Écriture via Telegram/Discord** | Non-objectif permanent | Passerelles strictement en lecture seule ; toute écriture passe par le panneau derrière une session appairée (ou jeton API explicite). |
| **Application mobile native** | Exclu | La PWA installable est le chemin mobile prévu ; pas de seconde application à maintenir. |
| **Windows natif et macOS natif** | Exclu | Cible = VPS Linux. Windows est couvert par la documentation WSL (Lot J) ; macOS n'est pas supporté par le script d'installation ni l'unité systemd. |
| **Hébergement public / multi-tenant / ouverture de port** | Exclu | Produit local-first : boucle locale uniquement, accès distant par `Tailscale Serve` privé. |
| **Budgets en dollars** | Exclu | Le budget est exprimé en quota d'abonnement, pas en devise. |
| **Clé API obligatoire ou premier chemin** | Exclu | La clé API reste un second chemin optionnel ; `tacet init` détecte d'abord les CLI d'abonnement déjà authentifiés. |

## 3. Renommage du vocabulaire

L'actuel jalon « v1.0 utilisé en réel » (10 critères cumulatifs) devient **« Jalon Réel »**. Le terme **v1.0 finale** est réservé à la définition fermée de la section 1.

Le badge « pré-v1.0 » de `README.md` et `README.fr.md` reste correct jusqu'à la publication du tag final ; aucun autre document n'est renommé dans cette PR.

Diff textuel exact à appliquer plus tard à `ROADMAP.md` (**non appliqué ici**) :

```diff
--- a/ROADMAP.md
+++ b/ROADMAP.md
@@ -155,10 +155,12 @@
 
 ---
 
-## Fin de la roadmap — v1.0 « utilisé en réel »
+## Jalon Réel — utilisé en réel (jalon intermédiaire, pas la v1.0)
 
 Critères cumulatifs, chacun vérifié en conditions réelles (VPS + PC + iPhone + Android) :
 
+> Le jalon « utilisé en réel » n'est pas la v1.0 finale : celle-ci est définie par la liste fermée des lots de [PLAN-V1.md](PLAN-V1.md).
+
 1. Sur un VPS Linux vierge : installation en une commande, `tacet init` **sans clé API** (abonnement détecté), service systemd, survit au reboot.
 2. **Pilotage réel depuis un PC (navigateur) et un iPhone + un Android (PWA installée)** via Tailscale HTTPS : chat streaming, lancement de tâches, approbation des outils, bouton Valider, arrêt d'urgence.
 3. Proactif : une issue `ready` réveille l'agent seul ; une CI rouge relance borné ; notifications reçues sur le téléphone.
```

## 4. État actuel factuel (22/12/2026)

Total sur les 11 lots v1 (hors Lot K) : **56 cases `[x]`**, **3 cases `[~]`**, **4 cases `[ ]`**. Les cases reprennent l'état de `ROADMAP.md` ; la colonne « reste concret » croise le constat du dépôt (code, docs, CI) à la date de référence.

| Lot | Cases `[x]`/`[~]`/`[ ]` | Reste concret / écarts constatés |
|---|---|---|
| **Lot 0** | 6 / 0 / 0 | Rien côté implémentation. La validation réelle sur deux drivers est couverte par les critères de sortie des Lots C et G. |
| **Lot A** | 6 / 0 / 0 | Rien. |
| **Lot B** | 4 / 0 / 0 | Rien. |
| **Lot C** | 7 / 1 / 0 | Case `[~]` « Filet » : les plafonds journaliers (`TACET_TASK_MAX_RUNS_PER_DAY`, `TACET_TASK_MAX_TOKENS_PER_DAY`), les plafonds par tour (temps, réseau, retries, étapes), l'arrêt qui tue les groupes de processus et le push opt-in sont en place. Reste à trancher un **plafond explicite par tâche** en tokens/quota (ou documenter que plafonds par tour + journaliers suffisent), puis valider le critère des 5 issues `ready` d'affilée. |
| **Lot D** | 4 / 0 / 1 | Case `[ ]` : **parcours machine vierge** non réalisé (install → init sans clé API → service → reboot → mission seule via abonnement → audit lisible → annulation). |
| **Lot E** | 4 / 1 / 1 | Case `[~]` : **approbation interactive des outils depuis le téléphone absente** (le daemon utilise une porte de permissions non interactive ; il manque un flux d'approbation borné API/SSE + UI panneau, avec refus par défaut/expiration). Case `[ ]` : **test réel** iPhone (Brave) + Android + PC en 4G via Tailnet et en Wi-Fi non fait. |
| **Lot F** | 5 / 0 / 0 | Rien côté implémentation. Critère de sortie réel (issue `ready` → tâche sans intervention, CI rouge relancée au plus N fois, aucun doublon) à exécuter. |
| **Lot G** | 6 / 0 / 0 | Rien côté implémentation. Critère de sortie réel à exécuter : 2 agents de modèles différents sur une issue, sans collision, quota borné, visible depuis le téléphone (dépend du Lot E pour la visibilité mobile). |
| **Lot H** | 4 / 0 / 0 | Rien côté implémentation. Critère de sortie réel à exécuter : règle apprise il y a 5 sessions, reprise exacte après crash/reboot, purge complète. |
| **Lot I** | 6 / 1 / 0 | Case `[~]` = ligne de rappel « Déjà là » (pas un livrable restant). Le banc d'attaque 5 scénarios existe (`crates/tacet-tools/tests/attack_bench.rs`), ainsi que sandbox, permissions strictes, rédaction des secrets, marqueurs untrusted et refus Git. Reste : exécuter le banc avec de **vrais namespaces `bwrap`** (le test de sonde réseau s'auto-saute si les namespaces sont indisponibles), consigner le résultat, puis mettre à jour la case. |
| **Lot J** | 4 / 0 / 2 | Case `[ ]` **Supervision** : health snapshot, contrôles de liveness, exemple logrotate, arrêt d'urgence persistant et guide de dépannage sont déjà documentés dans `docs/OPERATIONS.md` ; reste à valider sur VPS et mettre la case à jour. Case `[ ]` **Compatibilité** : aucune section WSL n'existe ; `docs/INSTALL*.md` dit explicitement que Windows/macOS ne sont pas supportés par le script et l'unité systemd ; absence de dépendance Node déjà vraie. **Écarts supplémentaires constatés** : `.github/workflows/release.yml` ne publie que le binaire `tacet` pour `x86_64` (ni `tacet-daemon`, ni `arm64`) alors que la case releases cochée mentionne « x86_64 (et arm64) » ; `tacet update` code en dur l'archive `tacet-x86_64-unknown-linux-gnu.tar.gz` et ne remplace que le binaire `tacet` (le daemon doit être mis à jour/redémarré séparément). À résoudre ou à requalifier avant de clore le Lot J. |
| **Lot K** | 0 / 0 / 2 | Hors v1, à laisser tel quel. |

Le **Jalon Réel** (10 critères, dont 7 jours consécutifs d'usage réel) n'est pas encore validé.

## 5. Séquencement et estimation

Base : **jours effectifs à 4–6 h/j**. Les estimations portent sur le **travail restant** ; les lots déjà acquis ne sont pas re-chiffrés. Les lots F, G et H ont leur code en place mais nécessitent leur validation de sortie.

### Ordre, dépendances et effort restant

| Ordre / phase | Lot | Dépend de | Travail restant | Jours effectifs |
|---|---|---|---|---:|
| Phase 1 — fermer les écarts | **Lot C** (volet filet) | Lot 0, Lot B | Trancher/ajouter le plafond par tâche (ou documenter les plafonds par tour + journaliers) et ses tests. | 1,0 |
| Phase 1 | **Lot I** | Lot 0, Lot B | Exécuter le banc d'attaque avec `bwrap` réel, combler un éventuel écart, mettre à jour la case. | 1,0 |
| Phase 1 | **Lot J** | Lots 0, A, B | Valider la supervision sur VPS et mettre à jour la case ; rédiger la compatibilité WSL ; traiter l'écart release/update (arm64, daemon) ou requalifier la promesse ; préparer la release. | 3,0 |
| Phase 1 | **Lot E** (volet dev) | Lot A | Concevoir et implémenter l'approbation interactive des outils depuis le téléphone (API/SSE + panneau + tests, refus par défaut et expiration). | 4,0 |
| Phase 2 — valider en réel | **Lot D** | Lot 0, Lot J, Lot C (code figé) | Parcours machine vierge de bout en bout : install → init sans clé API → service → reboot → mission seule → audit → annulation. | 2,0 |
| Phase 2 | **Lot C** (critère de sortie) | Lot D, Lot F (file `ready`) | Exécuter 5 issues `ready` d'affilée : PRs, CI + relecteur autre modèle verts, fusion après **Valider**, aucun dépassement de plafond. | 1,0 |
| Phase 2 | **Lot E** (tests réels) | Lot D, Lot E (dev) | Tests réels iPhone (Brave) + Android + PC en 4G via Tailscale et en Wi-Fi ; notifications ; aucune exposition publique. | 1,5 |
| Phase 2 | **Lot F** (validation) | Lot D | Issue `ready` → réveil seul ; CI rouge relancée au plus N fois ; aucun doublon. | 1,0 |
| Phase 2 | **Lot G** (validation) | Lot D, Lot E, Lot 0 | 2 agents de modèles différents (ex. DeepSeek + Gemini) sur une issue, sans collision, quota borné, visibles depuis le téléphone. | 1,5 |
| Phase 2 | **Lot H** (validation) | Lot D | Règle apprise il y a 5 sessions, reprise exacte après crash/reboot, purge complète. | 1,0 |
| Phase 3 — clôture | **Jalon Réel** + tag v1.0 | Tous les lots 0 et A–J | 10 critères cumulatifs en conditions réelles, dont **7 jours calendaires consécutifs** d'usage réel sans incident bloquant ; puis bump de version/tag/release `v1.0` (décision mainteneur). | 1,5 + 0,5 |

Lots **0, A, B** : **0 jour restant** (acquis, validés par les tests et réutilisés dans les critères ci-dessus).

### Total

| Périmètre | Jours effectifs |
|---|---:|
| Lots 0, A, B | 0,0 |
| Lot C | 2,0 |
| Lot D | 2,0 |
| Lot E | 5,5 |
| Lot F | 1,0 |
| Lot G | 1,5 |
| Lot H | 1,0 |
| Lot I | 1,0 |
| Lot J | 3,0 |
| **Sous-total lots v1 (liste fermée)** | **17,0** |
| Jalon Réel + clôture release/tag | 2,0 |
| **Total v1.0 finale** | **19,0 jours effectifs** |

**Estimation totale : 19 jours effectifs** (fourchette indicative **17–23 jours** selon les risques ci-dessous), soit environ **76–114 h** à 4–6 h/j, plus **7 jours calendaires consécutifs non compressibles** pour le Jalon Réel. À 5 jours effectifs par semaine, prévoir environ 4 à 5 semaines de travail effectif avant le tag final.

### Dépendances clés

- `Lot 0 → Lot B → Lot C` (drivers, outils Git/GitHub, boucle autonome).
- `Lot A → Lot E` (panneau et appairage pour l'accès mobile).
- `Lot C + Lot J + Lot 0 → Lot D` (code figé, installation/exploitation prêtes, machine vierge).
- `Lot D → validations Lot E/F/G/H` (service réel sur VPS/Tailnet).
- `Lot E → Lot G` pour le critère « visible depuis le téléphone ».
- `Lot I + Lot J → Jalon Réel` (sécurité et distribution validées avant les 7 jours).
- `Tous les lots → Jalon Réel (7 jours) → tag v1.0`.
- Parallélisables : les volets Phase 1 (C/I/J/E dev) après les décisions ouvertes de la section 6 ; les validations Phase 2 dépendent du VPS de D.

## 6. Risques et points ouverts

### Risques pouvant bloquer la v1.0

| Risque | Impact | Parade / point de vigilance |
|---|---|---|
| **Tests réels iPhone + Android + PC** (Lot E) : disponibilité des appareils, installation PWA sur iOS/Brave, SSE en 4G via Tailscale, Wi-Fi. | Bloque le critère de sortie E et le Jalon Réel. | Préparer la matrice d'appareils et le Tailnet avant la Phase 2 ; tester Safari/Brave sur iOS et Chrome sur Android ; consigner les captures/checks. |
| **Approbation interactive des outils depuis le téléphone** (Lot E) : nouveau flux d'état d'approbation à borner sans affaiblir le refus par défaut du daemon. | Peut élargir le périmètre et retarder E. | Approbation bornée (délai d'expiration, refus par défaut, audit), tests de refus ; ne pas ouvrir d'écriture hors session appairée. |
| **7 jours consécutifs d'usage réel** (Jalon Réel) : temps calendaire incompressible, stabilité des abonnements/quotas, définition d'« incident bloquant ». | Décale le tag final ; un incident remet le compteur à zéro. | Lancer les 7 jours seulement après la Phase 2 ; définir « incident bloquant » et consigner le journal d'audit + quota consommé chaque jour. |
| **Dépendances système** : Linux avec `bwrap` et namespaces, systemd utilisateur, Tailscale Serve, `gh` authentifié, toolchain Rust, bibliothèques Tauri pour `cargo test --workspace`. | Empêche les tests réels, le sandbox ou la CI locale. | Vérifier la machine cible avant D/I ; exiger un run du banc d'attaque **sans skip** du probe `bwrap --unshare-net` ; documenter les prérequis. |
| **Disponibilité des abonnements / quotas** : deux drivers distincts authentifiés (ex. DeepSeek + Gemini), épuisement de quota pendant les campagnes C/G/Jalon Réel. | Bloque les critères multi-drivers et les 7 jours. | Prévoir les resets de quota, consigner les marqueurs « quota épuisé, reprise après reset », ne jamais retenter en boucle. |
| **Écart release/update du Lot J** : seule l'archive `tacet` x86_64 est publiée ; pas d'arm64 ni de `tacet-daemon` ; `tacet update` ne remplace que le CLI. | Le critère « releases x86_64 (et arm64) » et « `tacet update` sur VPS sans perte de session » peut être faux ou incomplet. | Trancher : publier aussi `tacet-daemon`/arm64 et adapter `tacet update`, ou requalifier explicitement la promesse dans `ROADMAP.md` avant de cocher J. |
| **Banc d'attaque qui passe sans probe réel** : `attack_05` s'auto-saute si les namespaces `bwrap` manquent. | Faux vert de sécurité (Lot I). | Exiger une exécution sur hôte avec `bwrap` fonctionnel et vérifier qu'aucun skip n'est émis. |
| **Parcours machine vierge** (Lot D) : dépendances non détectées, init sans clé API, reboot systemd. | Découvre des correctifs tardifs. | Garder 1–2 jours de marge dans D ; utiliser un VPS/test repo dédié sans secret réel dans les logs. |
| **Dérive de périmètre** : ajout de nouveaux lots pendant la phase finale. | Rend la v1.0 sans fin. | Appliquer la règle de fermeture : tout nouveau besoin est un correctif d'un lot existant ou part après v1.0 (section 2). |

### Points ouverts à trancher

1. **Plafond par tâche (Lot C)** : ajouter une variable/limite explicite par tâche en tokens/quota, ou acter que plafonds par tour + plafonds journaliers couvrent le besoin.
2. **Release et mise à jour (Lot J)** : faut-il livrer `arm64` et `tacet-daemon` dans les releases et faire évoluer `tacet update`, ou réduire explicitement la promesse de la feuille de route ?
3. **Supervision (Lot J)** : les éléments demandés sont déjà documentés dans `docs/OPERATIONS.md` ; confirmer s'il manque une automatisation de health-check (unité/systemd timer) ou s'il suffit de valider et cocher.
4. **WSL (Lot J)** : documenter seulement, ou exiger aussi un smoke test reproductible sous WSL ?
5. **Jalon Réel** : définir précisément « incident bloquant » et la preuve attendue pour chacun des 10 critères (journal, captures, exports d'audit, quota total).
6. **Version et tag** : le workspace est en version `0.1.0` sans tag existant ; décider du bump `1.0.0`, des notes de version et du moment du tag (décision mainteneur, après Jalon Réel vert).

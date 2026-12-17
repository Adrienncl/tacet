# TACET — Constitution Architecturale (Anti-Dérive)

> 🇬🇧 **English version**: [ARCHITECTURE.md](../ARCHITECTURE.md)

> *En musique, « Tacet » indique qu'un instrument garde le silence.*
> Dans ce harnais d'agent autonome en Rust, **les outils travaillent en silence hors du contexte permanent du LLM** afin de ne jamais brûler de tokens inutilement, même en tournant 24h/24 et 7j/7.

Ce document fait office de contrat strict. Aucune fonctionnalité ni aucun agent de code ne doit violer les 4 règles ci-dessous.

---

## Les 4 Règles d'Or du Moteur

### 1. Séparation physique `SessionHistory` vs `TurnScratchpad`
- **`SessionHistory` (Mémoire long terme)** : ne contient **QUE** les messages `System`, `User` et la réponse finale `Assistant`.
- Il est **interdit par le compilateur Rust** d'insérer un appel d'outil ou une sortie d'outil dans `SessionHistory` (`ConversationRole` n'a pas de variante `Tool`).
- **`TurnScratchpad` (Brouillon jetable)** : stocke les étapes intermédiaires (`ToolCall` -> `BoundedToolResult`) **uniquement pendant la tâche en cours**. Dès que la réponse finale est produite, le `TurnScratchpad` est archivé hors-contexte (pour audit/UI) et **purgé à 100 % du prompt LLM** (consommation par valeur `purge_into_archive(self)`).
- Lors des tours multi-étapes, tout le prompt est borné par un budget de tokens déterministe réparti entre le prompt système, l'historique compacté et le contexte de travail du tour. Un résultat d'outil reste en entier pour l'étape qui le consomme, puis devient une ligne de référence compacte (outil, call id, taille, entrée de vault) aux étapes suivantes ; la référence n'est jamais tronquée et des paires requête/résultat plus anciennes peuvent être omises entières de la projection modèle si la part de travail est dépassée (l'archive garde toutes les entrées complètes). Un résultat est d'abord stocké dans l'`OutputVault` avant repli, donc `read_vault` peut toujours le restituer octet pour octet même s'il était sous le plafond de sortie, et un résultat `read_vault` replié continue de pointer vers son vault d'origine sans créer de vault imbriqué.

### 2. Plafond strict & `OutputVault` en Rust
- Aucun outil n'a le droit d'injecter une sortie brute non bornée dans le LLM.
- Rust exécute, filtre (ex: HTML -> texte pur) et tronque à vitesse native (0 token).
- Si la sortie dépasse le budget (`max_preview_chars`), la sortie complète est stockée dans l'`OutputVault` avec un identifiant court (ex: `vault#1`), et le LLM ne reçoit qu'un aperçu plafonné avec les paramètres exacts pour lire la suite via `read_vault` (outil toujours déclaré dans la liste d'outils afin de ne jamais invalider le préfixe KV-cache en cours de tour).
- Les plages `read_vault` (caractères, lignes, fin de fichier) sont plafonnées au budget d'aperçu courant : la pagination ne peut donc jamais le dépasser ni créer de `vault#N` imbriqué. L'`OutputVault` et l'archive hors-contexte des tours terminés ont une rétention bornée (éviction FIFO par nombre d'entrées et par octets) ; un `vault#N` évincé répond par une pierre tombale (`vault#N expired; re-read the source`).

### 3. Télémétrie obligatoire (`TurnMetrics`)
On n'optimise que ce qu'on mesure. Chaque tâche retourne un bilan chiffré :
- Tokens consommés (`prompt_tokens`, `completion_tokens`).
- Caractères bruts produits par les outils vs caractères réellement envoyés au LLM (**estimation directe des tokens économisés**).
- Temps d'exécution natif Rust (`tool_rust_ms`) vs temps d'attente réseau LLM (`llm_ms`).

### 4. Moteur Headless découplé par événements (`EngineEvent`)
- `tacet-core` ne dépend d'aucune interface (ni terminal, ni Tauri, ni Telegram).
- Il émet des `EngineEvent` consommés aujourd'hui par `tacet-cli`, le daemon 24/7 `tacet-daemon` (avec son planificateur et ses passerelles Telegram/Discord) et le dashboard desktop Tauri en lecture seule.

## Budgets de tour

Un tour se termine toujours par une réponse, jamais par une erreur de budget :
- `max_steps` borne le nombre d'allers-retours LLM ; `max_tool_calls` (optionnel) borne le nombre d'appels d'outils, chaque appel d'un lot parallèle comptant pour un.
- Budget épuisé : le moteur retire la liste d'outils le temps d'un dernier appel et force la synthèse de ce qui a été rassemblé (événement `ToolBudgetExhausted`). Le tour se clôt normalement ensuite : scratchpad purgé, archivé, couple `(user, assistant)` propre dans `SessionHistory`.
- Si cette synthèse forcée renvoie du markup d'appel d'outil brut au lieu de prose, le moteur la relance une seule fois avec une consigne texte explicite, outils toujours retirés ; la consigne n'est jamais écrite dans `SessionHistory`.
- Un fournisseur qui demande encore un outil alors qu'aucun ne lui est proposé, ou qui renvoie encore du markup d'appel d'outil après cette unique relance, est le seul cas d'erreur restant.

---

## Feuille de route

- [x] **Étape 0** : Squelette Cargo Workspace + Contrats de types Rust + Tests d'isolation mémoire.
- [x] **Étape 1** : Client HTTP OpenCode Go (OpenAI-compatible) + Premiers outils Rust + CLI interactif avec ticket de télémétrie.
- [x] **Étape 1.5** : Banc d'essai (`tacet eval`, résultats mesurés dans le [README](../README.fr.md)) + Outils async (`http_fetch` HTML->texte, `run_shell` sécurisé).
- [x] **Étape 2** : Persistance SQLite + Daemon 24/7 (Timers/Cron, Messageries).
- [x] **Étape 3** : Dashboard Tauri connecté en client au daemon.

# Tacet

> 🇬🇧 **English version**: [README.md](README.md)

**Un harnais d'agent autonome en Rust sobre en tokens et à contexte silencieux.**

*En musique, « Tacet » indique qu'un instrument garde le silence.*
Les agents IA classiques empilent chaque schéma d'outil, sortie terminal brute et page HTML dans l'historique permanent — brûlant des dizaines de milliers de tokens sur une session 24h/24. **Tacet** isole l'exécution des outils hors de la mémoire permanente du LLM au niveau du système de types Rust, filtre les données en Rust natif en quelques millisecondes et mesure chaque tour avec une télémétrie intégrée.

---

## Architecture clé

```mermaid
flowchart LR
    User["Utilisateur / Trigger"] --> Engine["TacetEngine (Rust)"]
    Engine --> History["SessionHistory (System / User / Assistant UNIQUEMENT)"]
    Engine --> Scratch["TurnScratchpad (Jetable, compressé & purgé après le tour)"]
    Engine --> Tools["Outils Rust Natifs (0-5 ms)"]
    Tools --> Budget["Filtre Budget Tokens"]
    Budget -->|Aperçu plafonné| Scratch
    Budget -->|Sortie brute complète| Vault["OutputVault (Hors-contexte)"]
    Scratch -->|Fin de tour : purge_into_archive| Archive["ArchivedTurn (Audit / SQLite / UI)"]
```

- **Zéro pollution par les outils** : `ConversationRole` n'autorise que `System | User | Assistant`. Le `TurnScratchpad` est consommé par valeur (`purge_into_archive(self)`) à la fin de chaque tâche.
- **Vitesse & filtrage Rust natif** : `list_files`, `read_file`, `search_text` (avec contexte groupé), `http_fetch` (nettoyeur HTML -> texte pur en Rust) et `run_shell` (timeout + garde-fou).
- **Folding respectueux du KV-Cache & Vault Head+Tail** : `read_vault` reste déclaré statiquement pour ne jamais casser le préfixe cache ; le pliage ne se déclenche qu'au-delà d'un seuil de budget, et les grosses sorties conservent début (45 %) + fin (55 %) avec pagination par lignes/tail.
- **Moteur Headless par événements** : `tacet-core` émet des `EngineEvent` utilisables par le CLI aujourd'hui, un daemon 24/7 demain et un dashboard Tauri ensuite.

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

Les deux bras réussissent toutes les tâches : le score ne les sépare pas, seul le coût le fait. L'agrégat est porté par la session de 6 tours, où la baseline raw renvoie le log de 40 Ko à chaque tour (193 971 tokens contre 20 648). C'est une passe unique, sans barre d'erreur : le chiffre à citer est le sous-ensemble vault à k=3 ci-dessous (−29,6 % de médiane par passe, avec deux tâches où le delta s'inverse). Le détail par tâche sort en `--json-out`. La régression de +305 % que ce tableau portait (`R13`) n'existe plus : la route est bornée et assertée depuis la v0.4 (paragraphe suivant).

Depuis la v0.4, le harnais annonce, impose et asserte la **route** et plus seulement la réponse : `R13` est plafonnée à 4 appels d'outils (`max_tool_calls`), et un budget épuisé clôt le tour par une synthèse de ce qui a été rassemblé au lieu d'une erreur ; `R08` doit réellement exercer l'`OutputVault` (bras Tacet uniquement). Le tableau ci-dessus est la base d'avant assertion. Mesuré à k=3 sur le moteur plafonné : `R13` tient 4 appels et 4 506 tokens médians, contre 25 977 dans le tableau (−82,7 %) et 6 412 pour la baseline raw (−29,7 %).

La borne s'applique désormais aux **deux** bras : la baseline raw est assertée mais jamais plafonnée, les deux sont donc comparées sur le même critère. `R07` est plafonnée à 2 appels, et c'est l'annonce elle-même qui change la route — Tacet passe de 3,5 à 2,0 appels et de **+29,5 %** (plus cher que raw) à **−21 %** (5 964 contre 7 547 tokens médians, k=3, 3/3 des deux côtés). Une régression mesurée mais non assertée est désormais tenue par le code.

Une passe est une estimation ponctuelle, pas une barre d'erreur. Les quatre tâches vault remesurées à k=3 (`--filter vault --runs 3 --temp 0`, même modèle et même commit) : **42 288** tokens médians par passe pour Tacet contre **60 044** pour la baseline raw (**−29,6 %**), prompt effectif 16 464 contre 52 927 (**−68,9 %**), `pass^k` à 100 % dans les deux bras. Le gain n'est pas uniforme : il vient des deux tâches où la baseline raw renvoie un log de 40 Ko (`R06` −70,3 %, `R08` −71,7 %) et s'inverse sur les deux où une lecture directe unique est la route la moins chère (`R05` +32,1 %, `R07` +29,5 %). Sur `R05`, le bras raw va de 4 591 à 24 533 tokens en trois passes (5,3×), quand Tacet reste entre 1,05 et 2,96× par tâche ; un total de sous-ensemble tiré d'une seule passe varie donc de plusieurs dizaines de pour cent, et une passe antérieure sur ce même sous-ensemble affichait −60 %.

---

## Démarrage rapide

### 1. Configurer `.env`
Copie `.env.example` vers `.env` et ajoute ta clé API compatible OpenAI (OpenCode Go, OpenRouter, Ollama, xAI...) :

```bash
cp .env.example .env
```

```env
TACET_API_BASE_URL=https://opencode.ai/zen/go/v1
TACET_API_KEY=ta_cle_api_ici
TACET_MODEL=deepseek-v4.1-flash
TACET_TOOL_MAX_CHARS=3000
```

### 2. Compiler & Lancer

```bash
# Lancer les tests unitaires
cargo test --workspace

# Lister les modèles disponibles sur ton fournisseur
cargo run -p tacet-cli -- models

# Chat interactif avec Ticket Télémétrie en direct
cargo run -p tacet-cli

# Question rapide (one-shot)
cargo run -p tacet-cli -- ask "Liste les crates du projet et résume ARCHITECTURE.md"

# Lancer la suite réaliste de 15 tâches (workspace isolé OrbitPay) et sauvegarder une baseline
cargo run -p tacet-cli -- eval --runs 3 --temp 0 --json-out .tacet/baseline.json

# Comparer une modification du harnais contre la baseline (pass@1, pass^k, médiane/P90)
cargo run -p tacet-cli -- eval --runs 3 --temp 0 --baseline .tacet/baseline.json

# Comparer Tacet vs baseline Raw sans optimisation, ou filtrer par catégorie/ID
cargo run -p tacet-cli -- eval --mode compare --filter vault

# Lister toutes les tâches disponibles hors-ligne (sans clé API)
cargo run -p tacet-cli -- eval --list --suite all
```

---

## Documentation & Gouvernance

- Constitution architecturale : [docs/ARCHITECTURE.fr.md](docs/ARCHITECTURE.fr.md) ([EN](ARCHITECTURE.md))
- Règles pour agents de code : [AGENTS.md](AGENTS.md)
- Workflow (**1 Issue = 1 PR**, jamais de merge sans CI verte) : [CONTRIBUTING.md](CONTRIBUTING.md)
- Licence : [MIT](LICENSE)

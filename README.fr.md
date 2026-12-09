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

## Résultats du banc d'essai (`tacet eval --mode compare --temp 0` sur `deepseek-v4.1-flash`)

Évalué sur 7 tâches (recherche code, synthèse doc, `Cargo.lock`, sessions 2 et 4 tours, filtrage HTML live et débordement de log > 12 000 chars) face à une **Baseline Raw** (mêmes modèle et outils, sans vault, sans folding et sans purge inter-tours) :

| Métrique | Baseline Raw (7 tâches) | **Tacet (7 tâches)** | Delta |
|---|---:|---:|---:|
| **Taux de réussite** | 7/7 (100 %) | **7/7 (100 %)** | = |
| **Taux de KV-Cache hit** | 55,0 % | **68,2 %** | **+13,3 pt** |
| **Prompt équivalent (cache 0.1×)** | 20 946 | **13 902** | **-33,6 %** |
| **Tokens totaux** | 43 620 | **39 052** | **-10,5 %** |
| **Temps d'exécution Rust** | 68 ms | **81 ms** | *(requête HTTPS + filtre HTML inclus)* |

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

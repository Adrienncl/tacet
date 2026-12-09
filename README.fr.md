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
- **Outils paresseux & *Scratchpad Folding*** : `read_vault` n'est injecté que si nécessaire ; les anciens retours d'outils d'un tour long sont repliés sur 1 ligne.
- **Moteur Headless par événements** : `tacet-core` émet des `EngineEvent` utilisables par le CLI aujourd'hui, un daemon 24/7 demain et un dashboard Tauri ensuite.

---

## Résultats du banc d'essai (`tacet eval` sur `deepseek-v4.1-flash`)

| Métrique | Baseline (4 tâches) | Optimisé (mêmes 4 tâches) | Suite complète (5 tâches dont Web) |
|---|---:|---:|---:|
| **Taux de réussite** | 4/4 (100 %) | **4/4 (100 %)** | **5/5 (100 %)** |
| **Tokens totaux** | 23 430 | **11 531 (-51 %)** | **12 954** |
| **Appels outils** | 14 | **8 (-43 %)** | **7** |
| **Temps d'exécution Rust** | 11 ms | **6 ms** | **71 ms** *(requête HTTPS + filtre HTML inclus)* |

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

# Lancer le banc d'essai automatisé (taux de réussite + coût en tokens)
cargo run -p tacet-cli -- eval
```

---

## Documentation & Gouvernance

- Constitution architecturale : [docs/ARCHITECTURE.fr.md](docs/ARCHITECTURE.fr.md) ([EN](ARCHITECTURE.md))
- Règles pour agents de code : [AGENTS.md](AGENTS.md)
- Workflow (**1 Issue = 1 PR**, jamais de merge sans CI verte) : [CONTRIBUTING.md](CONTRIBUTING.md)
- Licence : [MIT](LICENSE)

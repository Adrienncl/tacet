# Connecteurs du quotidien (MCP & Skills)

> 🇬🇧 **English version** : [docs/CONNECTORS.md](CONNECTORS.md)

Tacet est avant tout un assistant personnel généraliste du quotidien. Les packs de démarrage dans `templates/connectors/` fournissent des modèles prêts à l'emploi et respectueux de la vie privée pour **Email**, **Calendrier** et **Fichiers locaux**, basés sur le client MCP stdio de Tacet (`.tacet/mcp.json`) et les skills chargés à la demande (`.tacet/skills/*.md`).

Tous les exemples utilisent des valeurs factices (`example.com`, `your_token_here`, `./documents`). Ne commitez jamais `.tacet/`, de vrais jetons, d'adresses personnelles ni de chemins absolus vers votre dossier utilisateur.

---

## Packs de démarrage disponibles

| Connecteur | Dossier | Politique réseau | Timeout / Plafond réponse | Validation humaine obligatoire pour |
|---|---|---|---|---|
| **Email** | `templates/connectors/email/` | `"host"` (opt-in explicite, compté dans le quota réseau) | `15 000 ms` / `256 Kio` | Envoyer, répondre, transférer, archiver en masse, supprimer |
| **Calendrier** | `templates/connectors/calendar/` | `"host"` (opt-in explicite, compté dans le quota réseau) | `15 000 ms` / `128 Kio` | Créer, déplacer, modifier, répondre, annuler un événement |
| **Fichiers locaux** | `templates/connectors/files/` | `"none"` (hors-ligne via `bwrap --unshare-net`) | `10 000 ms` / `256 Kio` | Déplacer, renommer, écraser, supprimer un fichier ou dossier |

Chaque pack contient deux fichiers :
- `mcp.json` — une configuration `.tacet/mcp.json` stricte validée par `tacet_tools::load_mcp_config`.
- `<connecteur>-assistant.md` — un skill chargé à la demande via `read_skill` depuis `.tacet/skills/`.

---

## Activation guidée dans l'UI & l'API du daemon

La vue **Mémoire & Outils** propose un parcours guidé en trois étapes : choisir un modèle (**Email**, **Calendrier**, **Fichiers locaux** ou un **serveur MCP personnalisé**), renseigner les champs et le coéquipier cible, vérifier le récapitulatif, puis activer. Chaque lien actif affiche l'agent, la politique réseau, les noms des champs secrets (jamais les valeurs), son état, une action **Vérifier** et un bouton **Révoquer** en un clic.

Points d'API du daemon (les écritures exigent le jeton Bearer habituel ou le cookie de session appairée ; l'IPC Tauri expose les mêmes commandes) :

| Méthode & chemin | Rôle |
|---|---|
| `GET /v1/connectors` | Liste les modèles et les liaisons actives par agent (sans secret). |
| `GET /v1/connectors/{id}` | Vérifie un lien, son fichier isolé et la disponibilité de l'exécutable (`active`, `missing_binary`, `missing`, `invalid`). |
| `POST /v1/connectors` | Activation guidée : `{template, agent, name?, config, credentials}`. |
| `DELETE /v1/connectors/{id}` | Révocation en un clic : supprime les métadonnées et le fichier d'identifiants isolé de l'agent. |

Garanties d'isolation :
- Chaque activation écrit sa propre configuration MCP sous `.tacet/connectors/agents/<agent>/<name>.json` avec des droits propriétaire uniquement `0600` (dossier `0700`). Les outils et identifiants d'un agent ne sont jamais chargés pour un autre agent ni pour un tour sans agent.
- Les connecteurs MCP personnalisés placent les `credentials` dans l'environnement isolé du processus enfant ; `network` vaut `"none"` par défaut sous `bwrap --unshare-net`.
- Les valeurs secrètes ne figurent jamais dans les réponses API, les événements SSE ou le journal d'audit ; l'audit n'enregistre que le modèle, le nom, l'agent et les noms des champs secrets.

---

## Démarrage rapide

### 1. Lister et installer des connecteurs via la CLI (recommandé)

Tous les packs de démarrage sont embarqués dans le binaire `tacet`, ce qui permet d'exécuter ces commandes depuis n'importe quel espace de travail :

```bash
# Afficher les packs disponibles, leur politique réseau et leur état d'installation
tacet connectors list

# Installer un connecteur dans ./.tacet/
tacet connectors install files

# Combiner plusieurs connecteurs en toute sécurité (fusionne dans .tacet/mcp.json sans écraser les serveurs existants)
tacet connectors install email
tacet connectors install calendar
```

Options utiles :
- `--dir <chemin>` — cibler un autre répertoire de travail que `.`.
- `--force` — écraser un fichier skill ou une entrée serveur MCP du même nom déjà présents (refusé par défaut pour protéger vos modifications locales).

Après l'installation d'**Email** ou de **Calendrier**, modifiez `.tacet/mcp.json` en local pour remplacer les valeurs factices (`imap.example.com`, `smtp.example.com`, `caldav.example.com`, `assistant@example.com`, `your_token_here`). Les jetons secrets sont transmis via `env` (`TACET_EMAIL_TOKEN`, `TACET_CALENDAR_TOKEN`) et jamais en argument de ligne de commande. Les trois packs utilisent directement les serveurs stdio intégrés `tacet mcp <files|email|calendar>`. Sous Unix, `tacet connectors install` applique automatiquement des droits `0600` (propriétaire uniquement) sur `.tacet/mcp.json`.

### 2. Installation manuelle (référence)

Si vous préférez copier les modèles manuellement depuis un clone du dépôt :

```bash
mkdir -p .tacet/skills
cp templates/connectors/files/mcp.json .tacet/mcp.json
cp templates/connectors/files/files-assistant.md .tacet/skills/
chmod 600 .tacet/mcp.json
```

Tacet lit un seul fichier `.tacet/mcp.json` contenant la table racine `mcpServers`. Une fois Email, Calendrier et Fichiers locaux combinés (via `tacet connectors install` ou manuellement), la configuration fusionnée ressemble à ceci :

```json
{
  "mcpServers": {
    "email": {
      "command": "tacet",
      "args": ["mcp", "email", "--imap-host", "imap.example.com", "--smtp-host", "smtp.example.com", "--account", "assistant@example.com", "--read-only-default"],
      "env": {
        "TACET_EMAIL_TOKEN": "your_token_here"
      },
      "timeout_ms": 15000,
      "network": "host",
      "max_response_bytes": 262144
    },
    "calendar": {
      "command": "tacet",
      "args": ["mcp", "calendar", "--caldav-url", "https://caldav.example.com/dav/assistant@example.com/", "--timezone", "UTC", "--read-only-default"],
      "env": {
        "TACET_CALENDAR_TOKEN": "your_token_here"
      },
      "timeout_ms": 15000,
      "network": "host",
      "max_response_bytes": 131072
    },
    "files": {
      "command": "tacet",
      "args": ["mcp", "files", "--root", "./documents", "--read-only-default"],
      "timeout_ms": 10000,
      "network": "none",
      "max_response_bytes": 262144
    }
  }
}
```

Copiez ensuite les trois skills dans `.tacet/skills/` :

```bash
cp templates/connectors/email/email-assistant.md .tacet/skills/
cp templates/connectors/calendar/calendar-assistant.md .tacet/skills/
cp templates/connectors/files/files-assistant.md .tacet/skills/
```

Au démarrage d'une session, Tacet n'expose dans le contexte que les noms courts et les résumés d'une ligne ; le contenu complet du skill est chargé à la demande via `read_skill` et borné par `OutputVault`.

---

## Garde-fous sécurité, sandbox et validation humaine

### Schéma MCP strict

`tacet_tools::load_mcp_config` applique `#[serde(deny_unknown_fields)]` sur l'objet racine (`mcpServers`) et sur chaque serveur. Les seuls champs acceptés par serveur sont :

- `command` (obligatoire, chaîne non vide) : exécutable lancé en JSON-RPC 2.0 sur stdio.
- `args` (tableau de chaînes optionnel) : arguments de ligne de commande.
- `env` (objet optionnel) : variables d'environnement explicites du processus enfant (clés valides `[A-Za-z_][A-Za-z0-9_]*`, max 64 entrées, valeur plafonnée à 16 Kio), fusionnées dans l'environnement assaini du sandbox.
- `timeout_ms` (entier optionnel, défaut `10000`, max `120000`) : délai maximal par requête en millisecondes.
- `network` (optionnel, défaut `"none"`) : `"none"` ou `"host"`.
- `max_response_bytes` (entier optionnel, défaut `262144`, max `4194304`) : plafond strict en octets par réponse d'outil.

Les outils découverts sont enregistrés sous la forme `mcp__<serveur>__<outil>` (par exemple `mcp__email__list_messages` ou `mcp__files__search`) et chaque sortie passe par `enforce_output_budget` et `OutputVault`.

### Isolation réseau (`bwrap --unshare-net`)

- **`network: "none"` (défaut — utilisé par `files`)** : Tacet lance le serveur MCP dans Bubblewrap (`bwrap --unshare-net`). Si `bwrap` est absent, Tacet **échoue en mode fermé** et refuse de démarrer le serveur plutôt que d'ouvrir le réseau silencieusement.
- **`network: "host"` (opt-in explicite — utilisé par `email` et `calendar`)** : nécessaire uniquement pour les serveurs qui doivent joindre des services IMAP/SMTP ou CalDAV distants. Chaque appel d'outil MCP en `network: "host"` est décompté du quota anti-boucle `TACET_MAX_NETWORK_CALLS`.

### Validation humaine (Human-in-the-Loop)

Les consignes d'un skill constituent une première barrière ; verrouillez aussi les actions sensibles au niveau des permissions d'outils :

1. Configurez `.tacet/permissions.json` pour autoriser les outils MCP en lecture seule (`mcp__email__list_*`, `mcp__calendar__list_*`, `mcp__files__search`) et exiger une approbation interactive (`ask`) — ou refuser par défaut — pour les outils d'écriture (`mcp__email__send_*`, `mcp__calendar__create_*`, `mcp__files__delete_*`).
2. Lorsqu'un outil soumis à approbation est appelé, Tacet met l'action en pause et envoie une demande de validation vers la CLI, le panneau web ou l'application desktop (avec expiration bornée et refus par défaut).
3. Vérifiez les destinataires, horaires ou chemins exacts avant d'approuver.

### Hygiène des identifiants

- `.tacet/` est ignoré par Git par défaut. Ne forcez jamais l'ajout de `.tacet/mcp.json` dans Git.
- Limitez les droits du fichier au propriétaire uniquement (`chmod 600 .tacet/mcp.json`).
- Privilégiez des mots de passe d'application dédiés ou des jetons à portée réduite (lecture/brouillon) plutôt que le mot de passe principal de votre compte.

---

## Personnalisation

- **Changer de binaire MCP** : tout serveur MCP stdio JSON-RPC 2.0 est compatible. Remplacez `command` et `args` par le binaire ou lanceur installé sur votre machine.
- **Ajuster les limites** : gardez `timeout_ms` et `max_response_bytes` aussi bas que possible pour votre usage ; Tacet refuse toute valeur supérieure à `120000` ms ou `4194304` octets.
- **Adapter les skills** : modifiez vos copies locales dans `.tacet/skills/` pour y ajouter vos conventions de nommage de dossiers, fuseaux horaires ou règles de priorité, tout en conservant la barrière de validation humaine.

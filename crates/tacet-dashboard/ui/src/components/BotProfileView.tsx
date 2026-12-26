import { useCallback, useEffect, useState } from "react";
import {
  ArrowLeft,
  Brain,
  Check,
  ChevronDown,
  ChevronRight,
  Loader2,
  Plus,
  Save,
  ShieldAlert,
  ShieldCheck,
  Trash2,
} from "lucide-react";
import type {
  DriverInfo,
  MemoryEntry,
  TeamAgent,
  ToastMessage,
} from "../types";
import { api } from "../lib/tauri";
import { AgentAvatar } from "./AgentAvatar";
import { AgentModelSelector } from "./AgentModelSelector";
import { effectiveAgentModelLabel } from "../lib/modelCatalog";
import {
  AVATAR_PRESET_COLORS,
  AVATAR_PRESET_EMOJIS,
  MAX_AVATAR_IMAGE_BYTES,
  clearAgentAvatar,
  saveAgentAvatar,
} from "../lib/avatars";
import {
  BOT_APPS,
  MAX_BOT_DESCRIPTION_BYTES,
  allowedToolsForApps,
  appsFromAllowedTools,
  botEverydayRole,
  buildAgentUpdatePayload,
  cliSubscriptions,
  driverLabelForKind,
  isDriverActive,
  normalizeAgentDescriptionText,
  sanitizeAgentDescription,
  utf8ByteLength,
  type BotAppId,
} from "../lib/botTemplates";
import { Badge, Button, Card, EmptyState, Input, Select } from "./ui";
import { ConfirmModal } from "./ConfirmModal";

// Best-effort check of the UI client OS; does not detect the remote daemon OS.
function isWindowsClient(): boolean {
  if (typeof navigator === "undefined") return false;
  const platform = navigator.platform ?? "";
  const userAgent = navigator.userAgent ?? "";
  return /^win/i.test(platform) || /windows/i.test(userAgent);
}

interface BotProfileViewProps {
  agent: TeamAgent;
  drivers: DriverInfo[];
  connected: boolean;
  onBack: () => void;
  onOpenChat: (name: string) => void;
  onAgentsChanged: () => Promise<void> | void;
  onMemoryChanged: () => Promise<void> | void;
  onToast: (kind: ToastMessage["kind"], text: string) => void;
}

export function BotProfileView({
  agent,
  drivers,
  connected,
  onBack,
  onOpenChat,
  onAgentsChanged,
  onMemoryChanged,
  onToast,
}: BotProfileViewProps) {
  const [profile, setProfile] = useState<TeamAgent>(agent);
  const [instructions, setInstructions] = useState(agent.description ?? "");
  const [selectedApps, setSelectedApps] = useState<BotAppId[]>(() =>
    appsFromAllowedTools(agent.allowed_tools),
  );
  const [savingInstructions, setSavingInstructions] = useState(false);
  const [appsBusy, setAppsBusy] = useState(false);
  const [driverBusy, setDriverBusy] = useState(false);
  const [advancedOpen, setAdvancedOpen] = useState(false);

  const [memories, setMemories] = useState<MemoryEntry[]>([]);
  const [memoryText, setMemoryText] = useState("");
  const [memoryLoading, setMemoryLoading] = useState(false);
  const [addingMemory, setAddingMemory] = useState(false);
  const [deletingMemoryId, setDeletingMemoryId] = useState<number | null>(null);
  const [purgingMemory, setPurgingMemory] = useState(false);
  const [purgeConfirmOpen, setPurgeConfirmOpen] = useState(false);
  const [memoryError, setMemoryError] = useState<string | null>(null);

  const scope = profile.memory_scope?.trim() || profile.name;

  useEffect(() => {
    setProfile(agent);
  }, [agent]);

  const loadMemories = useCallback(async () => {
    setMemoryLoading(true);
    setMemoryError(null);
    try {
      const response = await api.fetchMemory(undefined, undefined, scope);
      const rawEntries = Array.isArray(response.entries)
        ? (response.entries as MemoryEntry[])
        : [];
      // Strictly keep only entries scoped to this bot so a bulk purge can
      // never touch global or other agents' memory.
      const entries = rawEntries.filter((entry) => entry.scope === scope);
      setMemories(entries);
    } catch (err) {
      setMemories([]);
      setMemoryError(String(err));
    } finally {
      setMemoryLoading(false);
    }
  }, [scope]);

  useEffect(() => {
    void loadMemories();
  }, [loadMemories]);

  const normalizedInstructions = normalizeAgentDescriptionText(instructions);
  const instructionBytes = utf8ByteLength(normalizedInstructions);
  const sanitizedInstructions = sanitizeAgentDescription(instructions);
  const instructionsDirty =
    sanitizedInstructions !== (profile.description ?? "").trim();
  const instructionsTooLong = instructionBytes > MAX_BOT_DESCRIPTION_BYTES;

  const handleSaveInstructions = async () => {
    if (savingInstructions || instructionsTooLong) return;
    setSavingInstructions(true);
    try {
      const payload = buildAgentUpdatePayload(profile, {
        description: sanitizedInstructions,
      });
      await api.updateAgent(profile.name, payload);
      setInstructions(sanitizedInstructions);
      setProfile((previous) => ({
        ...previous,
        description: sanitizedInstructions || undefined,
      }));
      onToast("success", "Instructions enregistrées.");
      await onAgentsChanged();
    } catch (err) {
      onToast("error", String(err));
    } finally {
      setSavingInstructions(false);
    }
  };

  const handleToggleApp = async (appId: BotAppId) => {
    if (appsBusy) return;
    const previous = selectedApps;
    const next = selectedApps.includes(appId)
      ? selectedApps.filter((id) => id !== appId)
      : [...selectedApps, appId];
    setSelectedApps(next);
    setAppsBusy(true);
    try {
      const allowedTools = allowedToolsForApps(next, profile.allowed_tools);
      await api.updateAgent(
        profile.name,
        buildAgentUpdatePayload(profile, { allowed_tools: allowedTools }),
      );
      setProfile((current) => ({ ...current, allowed_tools: allowedTools }));
      onToast("success", "Autorisations mises à jour.");
      await onAgentsChanged();
    } catch (err) {
      setSelectedApps(previous);
      onToast("error", String(err));
    } finally {
      setAppsBusy(false);
    }
  };

  const handleChangeDriver = async (nextDriver: string) => {
    if (driverBusy || nextDriver === (profile.driver ?? "")) return;
    const hadExplicitModel = Boolean(profile.model?.trim());
    setDriverBusy(true);
    try {
      await api.updateAgent(
        profile.name,
        buildAgentUpdatePayload(profile, {
          driver: nextDriver,
          model: null,
        }),
      );
      setProfile((current) => ({
        ...current,
        driver: nextDriver,
        model: undefined,
      }));
      onToast(
        "info",
        `${profile.name} utilise maintenant ${driverLabelForKind(nextDriver, drivers)}.${
          hadExplicitModel
            ? " Le modèle a été réinitialisé sur le défaut du fournisseur."
            : ""
        }`,
      );
      await onAgentsChanged();
    } catch (err) {
      onToast("error", String(err));
    } finally {
      setDriverBusy(false);
    }
  };

  const handleChangeModel = async (nextModel: string | null) => {
    try {
      await api.updateAgent(
        profile.name,
        buildAgentUpdatePayload(profile, { model: nextModel }),
      );
      setProfile((current) => ({
        ...current,
        model: nextModel ?? undefined,
      }));
      onToast(
        "success",
        nextModel
          ? `Modèle enregistré pour ${profile.name} : ${nextModel}.`
          : `Le modèle de ${profile.name} suit désormais le fournisseur.`,
      );
      await onAgentsChanged();
    } catch (err) {
      onToast("error", String(err));
      throw err;
    }
  };

  const handleAddMemory = async (event: React.FormEvent) => {
    event.preventDefault();
    const content = memoryText.trim();
    if (!content || addingMemory) return;
    setAddingMemory(true);
    setMemoryError(null);
    try {
      await api.createMemory("fact", content, "utilisateur", scope);
      setMemoryText("");
      await loadMemories();
      await onMemoryChanged();
      onToast("success", "Souvenir ajouté.");
    } catch (err) {
      setMemoryError(String(err));
      onToast("error", String(err));
    } finally {
      setAddingMemory(false);
    }
  };

  const handleDeleteMemory = async (id: number) => {
    if (deletingMemoryId !== null) return;
    setDeletingMemoryId(id);
    setMemoryError(null);
    try {
      await api.deleteMemory(id);
      await loadMemories();
      await onMemoryChanged();
      onToast("info", "Souvenir oublié.");
    } catch (err) {
      setMemoryError(String(err));
      onToast("error", String(err));
    } finally {
      setDeletingMemoryId(null);
    }
  };

  const handlePurgeMemory = async () => {
    if (purgingMemory || memories.length === 0) return;
    setPurgeConfirmOpen(false);
    setPurgingMemory(true);
    setMemoryError(null);
    try {
      await Promise.all(memories.map((entry) => api.deleteMemory(entry.id)));
      await loadMemories();
      await onMemoryChanged();
      onToast("info", "Mémoire de cet assistant effacée.");
    } catch (err) {
      setMemoryError(String(err));
      onToast("error", String(err));
    } finally {
      setPurgingMemory(false);
    }
  };

  const subscriptions = cliSubscriptions(drivers);
  const currentDriver = profile.driver?.trim() ?? "";
  const driverOptions = subscriptions.some(
    (subscription) => subscription.kind === currentDriver,
  )
    ? subscriptions
    : currentDriver
      ? [
          {
            kind: currentDriver,
            label: driverLabelForKind(currentDriver, drivers),
            active: isDriverActive(currentDriver, drivers),
            statusText: undefined,
            resetAt: undefined,
          },
          ...subscriptions,
        ]
      : subscriptions;
  const backupSubscription = subscriptions.find(
    (subscription) =>
      subscription.active && subscription.kind !== currentDriver,
  );
  const windowsClient = isWindowsClient();

  return (
    <div className="h-full overflow-y-auto px-5 py-6 sm:px-8 lg:px-10">
      <div className="mx-auto max-w-3xl space-y-5">
        <div>
          <button
            type="button"
            onClick={onBack}
            className="inline-flex h-8 items-center gap-1.5 rounded-full border border-border bg-canvas px-3 text-[11.5px] font-medium text-ink transition-colors hover:bg-surface-2"
          >
            <ArrowLeft className="h-3.5 w-3.5" />
            Retour
          </button>
        </div>

        <header className="flex flex-wrap items-center justify-between gap-4 border-b border-border-subtle pb-4">
          <div className="flex min-w-0 items-center gap-3">
            <AgentAvatar
              name={profile.name}
              memoryScope={profile.memory_scope}
              avatar={profile.avatar}
              size="lg"
            />
            <div className="min-w-0">
              <h1 className="truncate text-base font-semibold tracking-tight text-ink">
                {profile.name}
              </h1>
              <p className="truncate text-xs text-ink-secondary">
                {botEverydayRole(profile)}
              </p>
            </div>
          </div>
          <div className="flex items-center gap-2">
            <Badge
              tone={
                isDriverActive(profile.driver, drivers) ? "accent" : "neutral"
              }
              dot
            >
              {driverLabelForKind(profile.driver ?? "opencode", drivers)} ·{" "}
              {effectiveAgentModelLabel(
                { driver: profile.driver, model: profile.model },
                drivers,
              )}
            </Badge>
            <Button
              variant="primary"
              size="sm"
              onClick={() => onOpenChat(profile.name)}
            >
              Ouvrir ›
            </Button>
          </div>
        </header>

        <Card>
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div>
              <h2 className="text-sm font-semibold text-ink">
                Avatar personnalisé
              </h2>
              <p className="mt-0.5 text-xs text-ink-secondary">
                Choisissez un emoji, une couleur ou importez une image locale
                (enregistrée sur cet appareil).
              </p>
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <label className="inline-flex cursor-pointer items-center rounded-lg border border-border bg-canvas px-2.5 py-1 text-[11.5px] font-medium text-ink transition-colors hover:bg-surface-2">
                Importer une image
                <input
                  type="file"
                  accept="image/png,image/jpeg,image/webp,image/gif"
                  className="hidden"
                  onChange={(event) => {
                    const file = event.target.files?.[0];
                    event.target.value = "";
                    if (!file) return;
                    if (file.size > MAX_AVATAR_IMAGE_BYTES) {
                      onToast(
                        "error",
                        "Image trop lourde (128 Ko maximum).",
                      );
                      return;
                    }
                    const reader = new FileReader();
                    reader.onload = () => {
                      if (typeof reader.result === "string") {
                        saveAgentAvatar(profile.name, {
                          kind: "image",
                          value: reader.result,
                        });
                        onToast("success", "Avatar mis à jour.");
                      }
                    };
                    reader.readAsDataURL(file);
                  }}
                />
              </label>
              <button
                type="button"
                onClick={() => {
                  clearAgentAvatar(profile.name);
                  onToast("info", "Avatar réinitialisé.");
                }}
                className="rounded-lg px-2 py-1 text-[11.5px] font-medium text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
              >
                Réinitialiser
              </button>
            </div>
          </div>

          <div className="mt-3 flex flex-wrap items-center gap-2">
            {AVATAR_PRESET_EMOJIS.map((emoji) => (
              <button
                key={emoji}
                type="button"
                aria-label={`Choisir l'emoji ${emoji}`}
                onClick={() => {
                  saveAgentAvatar(profile.name, {
                    kind: "emoji",
                    value: emoji,
                  });
                  onToast("success", "Avatar mis à jour.");
                }}
                className="grid h-8 w-8 place-items-center rounded-lg border border-border bg-surface-1 text-base transition-colors hover:bg-surface-2"
              >
                {emoji}
              </button>
            ))}
            <span className="mx-1 h-5 w-px bg-border-subtle" aria-hidden="true" />
            {AVATAR_PRESET_COLORS.map((color) => (
              <button
                key={color}
                type="button"
                aria-label={`Choisir la couleur ${color}`}
                onClick={() => {
                  saveAgentAvatar(profile.name, {
                    kind: "color",
                    value: color,
                  });
                  onToast("success", "Couleur d'avatar mise à jour.");
                }}
                className="h-6 w-6 rounded-full border border-white/20 shadow-xs transition-transform hover:scale-110"
                style={{ backgroundColor: color }}
              />
            ))}
          </div>
        </Card>

        <Card className="space-y-4 rounded-2xl border-border bg-surface-2/80">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div>
              <h2 className="text-sm font-semibold text-ink">
                Comment {profile.name} doit t'aider
              </h2>
              <p className="mt-1 text-xs text-ink-secondary">
                Écris simplement ce que tu attends de lui.
              </p>
            </div>
            <Button
              variant="primary"
              size="sm"
              loading={savingInstructions}
              disabled={!instructionsDirty || instructionsTooLong}
              onClick={() => void handleSaveInstructions()}
            >
              {!savingInstructions && <Save className="h-3.5 w-3.5" />}
              Enregistrer
            </Button>
          </div>
          <textarea
            rows={4}
            value={instructions}
            onChange={(event) => setInstructions(event.target.value)}
            placeholder="Ex. Résume mes notes de réunion et prépare une liste d'actions claire."
            aria-label={`Instructions pour ${profile.name}`}
            className="w-full resize-none rounded-xl border border-border bg-canvas/90 px-3.5 py-2.5 text-sm leading-relaxed text-ink placeholder:text-ink-muted outline-none transition-colors focus:border-accent-border"
          />
          <div className="flex items-center justify-between gap-2 text-[10px] text-ink-muted">
            <span>Toujours écrit en langage clair, sans jargon technique.</span>
            <span
              className={
                instructionsTooLong ? "tabular-nums text-danger" : "tabular-nums"
              }
            >
              {instructionBytes}/{MAX_BOT_DESCRIPTION_BYTES} octets
            </span>
          </div>
        </Card>

        <Card className="space-y-4 rounded-2xl border-border bg-surface-2/80">
          <div>
            <h2 className="text-sm font-semibold text-ink">
              Ce que {profile.name} a le droit d'utiliser
            </h2>
            <p className="mt-1 text-xs text-ink-secondary">
              Toujours avec ton accord avant d'envoyer ou modifier.
            </p>
          </div>
          <div className="flex flex-wrap gap-2">
            {BOT_APPS.map((app) => {
              const enabled = selectedApps.includes(app.id);
              return (
                <button
                  key={app.id}
                  type="button"
                  aria-pressed={enabled}
                  disabled={appsBusy}
                  onClick={() => void handleToggleApp(app.id)}
                  className={
                    enabled
                      ? "inline-flex items-center gap-1.5 rounded-full border border-accent-border bg-accent-soft px-3 py-1 text-xs font-medium text-accent transition-colors disabled:opacity-60"
                      : "inline-flex items-center gap-1.5 rounded-full border border-border bg-canvas px-3 py-1 text-xs font-medium text-ink-secondary transition-colors hover:border-border-strong hover:text-ink disabled:opacity-60"
                  }
                >
                  {enabled ? (
                    <Check className="h-3 w-3" />
                  ) : (
                    <Plus className="h-3 w-3" />
                  )}
                  {app.label}
                </button>
              );
            })}
          </div>
        </Card>

        <Card className="space-y-4 rounded-2xl border-border bg-surface-2/80">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div>
              <h2 className="flex items-center gap-2 text-sm font-semibold text-ink">
                <Brain className="h-4 w-4 text-accent" />
                Ce qu'il retient
              </h2>
              <p className="mt-1 text-xs text-ink-secondary">
                Modifiable ou effaçable à tout moment.
              </p>
            </div>
            <Button
              variant="secondary"
              size="xs"
              loading={purgingMemory}
              disabled={purgingMemory || memories.length === 0}
              onClick={() => setPurgeConfirmOpen(true)}
              className="hover:border-danger-border hover:bg-danger-soft hover:text-danger"
            >
              <Trash2 className="h-3 w-3" />
              Tout effacer
            </Button>
          </div>

          <form onSubmit={(event) => void handleAddMemory(event)} className="flex gap-2">
            <Input
              type="text"
              value={memoryText}
              onChange={(event) => setMemoryText(event.target.value)}
              placeholder="Ajouter une préférence ou un souvenir…"
              aria-label="Nouveau souvenir"
              className="min-w-0 flex-1 py-1.5 text-xs"
              disabled={addingMemory}
            />
            <Button
              type="submit"
              variant="primary"
              size="sm"
              loading={addingMemory && memoryText.trim().length > 0}
              disabled={!memoryText.trim() || addingMemory}
            >
              {!addingMemory && <Plus className="h-3.5 w-3.5" />}
              Ajouter
            </Button>
          </form>

          {memoryError && (
            <p className="rounded-xl border border-danger-border bg-danger-soft px-3 py-2 text-[11px] text-danger">
              {memoryError}
            </p>
          )}

          {memoryLoading ? (
            <p className="flex items-center gap-2 text-xs text-ink-secondary">
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
              Chargement de la mémoire…
            </p>
          ) : memories.length === 0 ? (
            <EmptyState
              compact
              icon={<Brain className="h-4 w-4" />}
              title="Aucun souvenir pour l'instant"
              description="Ajoute une préférence ci-dessus pour aider cet assistant à mieux te connaître."
            />
          ) : (
            <div className="space-y-2">
              {memories.map((entry) => (
                <div
                  key={entry.id}
                  className="flex items-start justify-between gap-3 rounded-xl border border-border-subtle bg-canvas/75 px-3 py-2.5"
                >
                  <p className="min-w-0 flex-1 whitespace-pre-wrap text-xs leading-relaxed text-ink">
                    {entry.content}
                  </p>
                  <button
                    type="button"
                    onClick={() => void handleDeleteMemory(entry.id)}
                    disabled={deletingMemoryId !== null || purgingMemory}
                    title="Oublier"
                    aria-label="Oublier ce souvenir"
                    className="shrink-0 rounded-lg border border-border bg-surface-1 px-2 py-1 text-[10px] font-medium text-ink-secondary transition-colors hover:border-danger-border hover:bg-danger-soft hover:text-danger disabled:opacity-50"
                  >
                    {deletingMemoryId === entry.id ? "…" : "Oublier"}
                  </button>
                </div>
              ))}
            </div>
          )}
        </Card>

        <button
          type="button"
          aria-expanded={advancedOpen}
          onClick={() => setAdvancedOpen((open) => !open)}
          className="flex w-full items-center justify-between gap-2 rounded-xl border border-border bg-surface-1 px-4 py-3 text-left text-xs font-medium text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
        >
          <span className="inline-flex items-center gap-1.5">
            {advancedOpen ? (
              <ChevronDown className="h-3.5 w-3.5" />
            ) : (
              <ChevronRight className="h-3.5 w-3.5" />
            )}
            Options avancées
          </span>
          <span className="text-[10px] font-normal text-ink-muted">
            Abonnement, relais quota, isolation
          </span>
        </button>

        {advancedOpen && (
          <Card className="space-y-4 rounded-2xl border-border bg-surface-1/80">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div>
                <h3 className="text-xs font-semibold text-ink">
                  Abonnement IA utilisé
                </h3>
                <p className="mt-0.5 text-[11px] text-ink-secondary">
                  Change de modèle sans perdre l'historique.
                </p>
              </div>
              <Select
                aria-label="Abonnement IA utilisé"
                value={profile.driver ?? ""}
                disabled={driverBusy || driverOptions.length === 0}
                onChange={(event) => void handleChangeDriver(event.target.value)}
                className="min-w-[170px]"
              >
                {driverOptions.map((option) => (
                  <option key={option.kind} value={option.kind}>
                    {option.label}
                    {option.active ? "" : " (non détecté)"}
                  </option>
                ))}
              </Select>
            </div>

            <div className="flex flex-wrap items-start justify-between gap-3 border-t border-border-subtle pt-3.5">
              <div>
                <label
                  htmlFor="agent-profile-model"
                  className="text-xs font-semibold text-ink"
                >
                  Modèle
                </label>
                <p className="mt-0.5 text-[11px] text-ink-secondary">
                  S'applique à ce coéquipier uniquement. Hérite du fournisseur
                  par défaut si aucun modèle n'est fixé.
                </p>
              </div>
              <div className="w-full max-w-[240px]">
                <AgentModelSelector
                  id="agent-profile-model"
                  driver={profile.driver ?? "opencode"}
                  drivers={drivers}
                  value={profile.model ?? null}
                  onChange={handleChangeModel}
                  disabled={driverBusy}
                  ariaLabel="Modèle de l'agent"
                />
              </div>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-3 border-t border-border-subtle pt-3.5">
              <div>
                <h3 className="text-xs font-semibold text-ink">
                  Bascule automatique si limite atteinte
                </h3>
                <p className="mt-0.5 text-[11px] text-ink-secondary">
                  {backupSubscription
                    ? `Relais vers ${backupSubscription.label}`
                    : "Aucun autre abonnement détecté pour le relais."}
                </p>
              </div>
              <Badge tone={backupSubscription ? "success" : "neutral"} dot>
                {backupSubscription ? "Actif" : "En veille"}
              </Badge>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-3 border-t border-border-subtle pt-3.5">
              <div>
                <h3 className="text-xs font-semibold text-ink">
                  Isolation locale
                </h3>
                <p className="mt-0.5 text-[11px] text-ink-secondary">
                  {windowsClient
                    ? "Sandbox bwrap non disponible sur Windows."
                    : "Aucun accès à tes fichiers privés ni à tes mots de passe."}
                </p>
                <p className="mt-1 font-mono text-[10px] text-ink-muted">
                  {windowsClient
                    ? "Isolation limitée · pas de sandbox bwrap · validations manuelles"
                    : "Sandbox bwrap · réseau contrôlé · aucun secret exposé"}
                </p>
              </div>
              <Badge
                tone={
                  !connected
                    ? "neutral"
                    : windowsClient
                      ? "warning"
                      : "success"
                }
                dot
              >
                {windowsClient && connected ? (
                  <ShieldAlert className="h-3 w-3" />
                ) : (
                  <ShieldCheck className="h-3 w-3" />
                )}
                {!connected
                  ? "Hors ligne"
                  : windowsClient
                    ? "Sans bwrap"
                    : "Protégé"}
              </Badge>
            </div>
          </Card>
        )}
      </div>

      <ConfirmModal
        open={purgeConfirmOpen}
        title={`Effacer toute la mémoire de ${profile.name} ?`}
        description={`${memories.length} souvenir(s) propre(s) à cet assistant seront supprimés définitivement.`}
        confirmLabel="Tout effacer"
        danger
        onCancel={() => setPurgeConfirmOpen(false)}
        onConfirm={() => void handlePurgeMemory()}
      />
    </div>
  );
}

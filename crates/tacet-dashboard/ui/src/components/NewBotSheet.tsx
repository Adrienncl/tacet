import { useEffect, useRef, useState } from "react";
import { Check, Loader2, X } from "lucide-react";
import type { DriverInfo, TeamAgent } from "../types";
import {
  BOT_TEMPLATES,
  cliSubscriptions,
  type BotTemplate,
  type CreateBotInput,
} from "../lib/botTemplates";
import { AgentModelSelector } from "./AgentModelSelector";
import { Button, Input, Textarea } from "./ui";

interface NewBotSheetProps {
  open: boolean;
  agents: TeamAgent[];
  drivers: DriverInfo[];
  connected: boolean;
  onClose: () => void;
  onCreate: (input: CreateBotInput) => Promise<{ ok: boolean; message?: string }>;
}

export function NewBotSheet({
  open,
  agents,
  drivers,
  connected,
  onClose,
  onCreate,
}: NewBotSheetProps) {
  const subscriptions = cliSubscriptions(drivers);
  const detected = subscriptions.filter((subscription) => subscription.active);
  const defaultDriver =
    detected[0]?.kind ?? subscriptions[0]?.kind ?? "opencode";

  const [driver, setDriver] = useState(defaultDriver);
  const [model, setModel] = useState<string | null>(null);
  const [customName, setCustomName] = useState("");
  const [customMission, setCustomMission] = useState("");
  const [creatingId, setCreatingId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const wasOpen = useRef(false);

  useEffect(() => {
    if (open && !wasOpen.current) {
      setDriver(defaultDriver);
      setModel(null);
      setCustomName("");
      setCustomMission("");
      setError(null);
      setCreatingId(null);
    }
    wasOpen.current = open;
  }, [open, defaultDriver]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !creatingId) onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, creatingId, onClose]);

  if (!open) return null;

  const handleCreate = async (template: BotTemplate) => {
    if (creatingId) return;
    setCreatingId(template.id);
    setError(null);
    try {
      const result = await onCreate({
        templateId: template.id,
        name: customName.trim() || template.defaultName,
        mission: customMission.trim() || template.mission,
        driver,
        model,
      });
      if (result.ok) {
        onClose();
      } else {
        setError(result.message ?? "Impossible de créer cet assistant pour le moment.");
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setCreatingId(null);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/35 p-4 backdrop-blur-sm"
      role="dialog"
      aria-modal="true"
      aria-labelledby="new-bot-sheet-title"
      onClick={(event) => {
        if (event.target === event.currentTarget && !creatingId) onClose();
      }}
    >
      <div className="max-h-[90dvh] w-full max-w-[430px] overflow-y-auto rounded-2xl border border-border bg-canvas p-5 shadow-2xl">
        <div className="flex items-start justify-between gap-3">
          <div>
            <h2
              id="new-bot-sheet-title"
              className="text-[15px] font-semibold tracking-tight text-ink"
            >
              Ajouter un assistant
            </h2>
            <p className="mt-1 text-xs leading-relaxed text-ink-secondary">
              Choisis un modèle prêt à l'emploi — aucun réglage requis.
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            disabled={Boolean(creatingId)}
            aria-label="Fermer"
            className="rounded-lg p-1 text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink disabled:opacity-40"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="mt-4 space-y-4">
          <div className="rounded-xl border border-border-subtle bg-surface-1 p-3">
            <div className="flex items-center justify-between gap-2">
              <span className="text-[10px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
                Tes abonnements détectés
              </span>
              <span className="text-[10px] text-ink-muted">Sans clé API</span>
            </div>
            {detected.length > 0 ? (
              <div
                role="radiogroup"
                aria-label="Abonnement utilisé"
                className="mt-2.5 flex flex-wrap gap-1.5"
              >
                {detected.map((subscription) => {
                  const selected = driver === subscription.kind;
                  return (
                    <button
                      key={subscription.kind}
                      type="button"
                      role="radio"
                      aria-checked={selected}
                      onClick={() => {
                        setDriver(subscription.kind);
                        setModel(null);
                      }}
                      className={
                        selected
                          ? "inline-flex items-center gap-1.5 rounded-full border border-accent-border bg-accent-soft px-2.5 py-1 text-[11px] font-medium text-accent"
                          : "inline-flex items-center gap-1.5 rounded-full border border-border bg-canvas px-2.5 py-1 text-[11px] font-medium text-ink-secondary transition-colors hover:border-border-strong hover:text-ink"
                      }
                    >
                      <span
                        className={
                          selected
                            ? "h-1.5 w-1.5 rounded-full bg-accent"
                            : "h-1.5 w-1.5 rounded-full bg-success"
                        }
                      />
                      {subscription.label}
                      {selected && <Check className="h-3 w-3" />}
                    </button>
                  );
                })}
              </div>
            ) : (
              <p className="mt-2 text-[11px] leading-relaxed text-ink-secondary">
                {subscriptions.length > 0 || connected
                  ? "Aucun abonnement CLI détecté pour l'instant. Tu pourras en choisir un plus tard dans les options avancées."
                  : "Serveur hors ligne : tes abonnements existants seront détectés dès la reconnexion."}
              </p>
            )}
          </div>

          <div className="rounded-xl border border-border-subtle bg-surface-1 p-3">
            <label
              htmlFor="new-bot-model"
              className="text-[10px] font-semibold tracking-[0.04em] text-ink-secondary uppercase"
            >
              Modèle
            </label>
            <div className="mt-2">
              <AgentModelSelector
                id="new-bot-model"
                driver={driver}
                drivers={drivers}
                value={model}
                onChange={(next) => setModel(next)}
                disabled={Boolean(creatingId)}
                ariaLabel="Modèle de l'assistant"
              />
            </div>
            <p className="mt-1.5 text-[10px] leading-relaxed text-ink-muted">
              Prérempli avec le modèle par défaut de ton abonnement. Modifiable
              à tout moment dans les options avancées.
            </p>
          </div>

          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            {BOT_TEMPLATES.map((template) => {
              const loading = creatingId === template.id;
              return (
                <button
                  key={template.id}
                  type="button"
                  disabled={Boolean(creatingId)}
                  onClick={() => void handleCreate(template)}
                  className="flex flex-col gap-1 rounded-xl border border-border bg-surface-2 p-3 text-left transition-colors hover:border-accent-border hover:bg-canvas disabled:opacity-60"
                >
                  <span className="flex items-center justify-between gap-2">
                    <strong className="text-xs font-semibold text-ink">
                      {template.everydayRole}
                    </strong>
                    {loading ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin text-accent" />
                    ) : (
                      <span
                        aria-hidden="true"
                        className="h-5 w-5 shrink-0 rounded-[7px]"
                        style={{ background: template.gradient }}
                      />
                    )}
                  </span>
                  <span className="text-[11px] leading-relaxed text-ink-secondary">
                    {template.tagline}
                  </span>
                </button>
              );
            })}
          </div>

          <div className="space-y-2">
            <div className="text-[11px] font-medium text-ink-secondary">
              Personnaliser (optionnel)
            </div>
            <Input
              type="text"
              value={customName}
              onChange={(event) => setCustomName(event.target.value)}
              placeholder="Nom personnalisé (optionnel)"
              aria-label="Nom de l'assistant"
              className="w-full py-1.5 text-xs"
              disabled={Boolean(creatingId)}
            />
            <Textarea
              rows={2}
              value={customMission}
              onChange={(event) => setCustomMission(event.target.value)}
              placeholder="Mission personnalisée : ex. Résume mes réunions et prépare mes notes"
              aria-label="Mission personnalisée"
              className="w-full resize-none py-1.5 text-xs"
              disabled={Boolean(creatingId)}
            />
            <p className="text-[10px] leading-relaxed text-ink-muted">
              {agents.length === 0
                ? "Choisis un modèle ci-dessus pour créer ton premier assistant en un clic."
                : "Renseigne un nom ou une mission puis choisis un modèle pour le créer en un clic."}
            </p>
          </div>

          {error && (
            <p
              role="alert"
              className="rounded-xl border border-danger-border bg-danger-soft px-3 py-2 text-[11px] leading-relaxed text-danger"
            >
              {error}
            </p>
          )}

          <div className="flex items-center justify-between gap-2 border-t border-border-subtle pt-3">
            <span className="text-[11px] text-ink-secondary">
              Utilise tes abonnements existants
            </span>
            <Button
              variant="secondary"
              size="sm"
              onClick={onClose}
              disabled={Boolean(creatingId)}
            >
              Fermer
            </Button>
          </div>
        </div>
      </div>
    </div>
  );
}

import { useState } from "react";
import {
  CheckCircle2,
  Cpu,
  Laptop,
  Play,
  Server,
  Sparkles,
  X,
} from "lucide-react";
import type { DriverInfo, LocalDaemonStartResult } from "../types";
import {
  sortDriversSubscriptionsFirst,
  validateConnectionUrl,
} from "../lib/onboarding";
import { localDaemonResultMessage } from "../lib/connection";
import {
  driverIsAvailable,
  driverKind,
  driverLabel,
} from "../lib/drivers";
import { Badge, Button, Card, Input } from "./ui";

interface OnboardingViewProps {
  open: boolean;
  defaultUrl: string;
  drivers: DriverInfo[];
  connected: boolean;
  onStartLocal: () => Promise<LocalDaemonStartResult>;
  onConnectRemote: (url: string, pairingCode?: string) => Promise<void>;
  onDismiss: () => void;
}

export function OnboardingView({
  open,
  defaultUrl,
  drivers,
  connected,
  onStartLocal,
  onConnectRemote,
  onDismiss,
}: OnboardingViewProps) {
  const [mode, setMode] = useState<"local" | "remote">("local");
  const [remoteUrl, setRemoteUrl] = useState(
    defaultUrl.startsWith("https://") ? defaultUrl : "",
  );
  const [pairingCode, setPairingCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{
    kind: "info" | "success" | "error";
    text: string;
  } | null>(null);

  if (!open) return null;

  const sortedDrivers = sortDriversSubscriptionsFirst(drivers).filter(
    (d) => driverKind(d).toLowerCase() !== "api",
  );

  const handleStartLocal = async () => {
    if (busy) return;
    setBusy(true);
    setFeedback(null);
    try {
      const result = await onStartLocal();
      const message = localDaemonResultMessage(result);
      if (result.status === "started" || result.status === "already_running") {
        setFeedback({ kind: "success", text: message });
      } else if (result.status === "not_installed") {
        setFeedback({ kind: "info", text: message });
      } else {
        setFeedback({ kind: "error", text: message });
      }
    } catch (err) {
      setFeedback({ kind: "error", text: String(err) });
    } finally {
      setBusy(false);
    }
  };

  const handleConnectRemote = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busy) return;
    const error = validateConnectionUrl(remoteUrl);
    if (error) {
      setFeedback({ kind: "error", text: error });
      return;
    }
    setBusy(true);
    setFeedback(null);
    try {
      await onConnectRemote(
        remoteUrl.trim(),
        pairingCode.trim() ? pairingCode.trim() : undefined,
      );
      setPairingCode("");
      setFeedback({ kind: "success", text: "Connexion au serveur établie." });
    } catch (err) {
      setFeedback({ kind: "error", text: String(err) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-canvas/80 p-4 backdrop-blur-sm"
      role="dialog"
      aria-modal="true"
      aria-labelledby="onboarding-title"
    >
      <Card className="w-full max-w-xl space-y-5 shadow-2xl">
        <div className="flex items-start justify-between gap-3">
          <div className="flex items-start gap-3">
            <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border border-accent-border bg-accent-soft text-accent">
              <Sparkles className="h-5 w-5" />
            </div>
            <div>
              <h2
                id="onboarding-title"
                className="text-base font-semibold text-ink"
              >
                Bienvenue sur Tacet
              </h2>
              <p className="mt-0.5 text-xs leading-relaxed text-ink-secondary">
                Connectez Tacet à votre ordinateur ou à votre VPS, puis utilisez
                vos abonnements IA déjà connectés — sans clé API obligatoire.
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onDismiss}
            aria-label="Fermer l'assistant de démarrage"
            className="rounded-lg p-1 text-ink-muted transition-colors hover:bg-surface-2 hover:text-ink"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Mode selector */}
        <div
          role="tablist"
          aria-label="Mode de connexion"
          className="grid grid-cols-2 gap-2.5"
        >
          <button
            type="button"
            role="tab"
            aria-selected={mode === "local"}
            onClick={() => {
              setMode("local");
              setFeedback(null);
            }}
            className={`flex flex-col items-start gap-1 rounded-xl border p-3.5 text-left transition-colors ${
              mode === "local"
                ? "border-accent-border bg-accent-soft/60 text-ink"
                : "border-border-subtle bg-canvas/70 text-ink-secondary hover:border-border hover:text-ink"
            }`}
          >
            <Laptop className="h-4 w-4 text-accent" />
            <span className="text-xs font-semibold">
              Cet ordinateur (local)
            </span>
            <span className="text-[11px] leading-snug text-ink-muted">
              Lance automatiquement Tacet en local sur 127.0.0.1.
            </span>
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={mode === "remote"}
            onClick={() => {
              setMode("remote");
              setFeedback(null);
            }}
            className={`flex flex-col items-start gap-1 rounded-xl border p-3.5 text-left transition-colors ${
              mode === "remote"
                ? "border-accent-border bg-accent-soft/60 text-ink"
                : "border-border-subtle bg-canvas/70 text-ink-secondary hover:border-border hover:text-ink"
            }`}
          >
            <Server className="h-4 w-4 text-accent" />
            <span className="text-xs font-semibold">Serveur distant / VPS</span>
            <span className="text-[11px] leading-snug text-ink-muted">
              Connexion sécurisée via URL HTTPS (ex. Tailscale).
            </span>
          </button>
        </div>

        {/* Mode content */}
        {mode === "local" ? (
          <div className="space-y-3 rounded-xl border border-border-subtle bg-canvas/60 p-4">
            <p className="text-xs leading-relaxed text-ink-secondary">
              Démarrez le service local Tacet en un clic. Connexion locale
              sécurisée (sans jeton) — vos données et vos abonnements restent
              sur cet appareil.
            </p>
            <Button
              variant="primary"
              size="md"
              loading={busy}
              onClick={() => void handleStartLocal()}
              className="w-full justify-center sm:w-auto"
            >
              <Play className="h-3.5 w-3.5" />
              Démarrer Tacet
            </Button>
          </div>
        ) : (
          <form
            onSubmit={(e) => void handleConnectRemote(e)}
            className="space-y-3 rounded-xl border border-border-subtle bg-canvas/60 p-4"
          >
            <div className="space-y-1.5">
              <label
                htmlFor="onboarding-remote-url"
                className="block text-xs font-medium text-ink"
              >
                Adresse HTTPS du serveur (Tailscale Serve)
              </label>
              <Input
                id="onboarding-remote-url"
                type="url"
                value={remoteUrl}
                onChange={(e) => setRemoteUrl(e.target.value)}
                placeholder="https://mon-vps.example.com"
                className="font-mono text-xs"
              />
            </div>
            <div className="space-y-1.5">
              <label
                htmlFor="onboarding-pairing-code"
                className="block text-xs font-medium text-ink-secondary"
              >
                Code d'appairage (optionnel — peut aussi être saisi plus tard)
              </label>
              <Input
                id="onboarding-pairing-code"
                type="password"
                value={pairingCode}
                onChange={(e) => setPairingCode(e.target.value)}
                placeholder="Collez votre code d'appairage…"
              />
            </div>
            <Button
              type="submit"
              variant="primary"
              size="md"
              loading={busy}
              disabled={!remoteUrl.trim()}
            >
              Connecter
            </Button>
          </form>
        )}

        {/* Detected subscriptions first (never an API key prompt first) */}
        {sortedDrivers.length > 0 && (
          <div className="space-y-2.5">
            <div className="flex items-center gap-2 text-xs font-semibold text-ink">
              <Cpu className="h-3.5 w-3.5 text-accent" />
              <span>Abonnements IA détectés</span>
            </div>
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              {sortedDrivers.map((drv, idx) => {
                const label = driverLabel(drv, idx);
                const detected = driverIsAvailable(drv);
                return (
                  <div
                    key={driverKind(drv, idx)}
                    className="flex items-center justify-between gap-2 rounded-lg border border-border-subtle bg-canvas/70 px-3 py-2"
                  >
                    <span className="truncate text-xs font-medium text-ink">
                      {label}
                    </span>
                    <Badge tone={detected ? "success" : "neutral"} dot>
                      {detected ? "Détecté" : "Non détecté"}
                    </Badge>
                  </div>
                );
              })}
            </div>
          </div>
        )}

        {feedback && (
          <div
            className={`rounded-xl border px-3 py-2 text-xs leading-relaxed ${
              feedback.kind === "error"
                ? "border-danger-border bg-danger-soft/40 text-danger"
                : feedback.kind === "success"
                  ? "border-success-border bg-success-soft/40 text-success"
                  : "border-border bg-surface-1 text-ink-secondary"
            }`}
          >
            {feedback.kind === "success" && (
              <CheckCircle2 className="mr-1.5 inline h-3.5 w-3.5 align-text-bottom" />
            )}
            {feedback.text}
          </div>
        )}

        <div className="flex items-center justify-end gap-2 border-t border-border-subtle pt-3">
          <Button variant="secondary" size="sm" onClick={onDismiss}>
            {connected ? "Continuer vers Tacet" : "Plus tard"}
          </Button>
        </div>
      </Card>
    </div>
  );
}

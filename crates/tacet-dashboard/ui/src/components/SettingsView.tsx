import { useEffect, useState } from "react";
import QRCode from "qrcode";
import {
  Activity,
  Bell,
  Check,
  CheckCircle2,
  Code2,
  Copy,
  Cpu,
  Download,
  KeyRound,
  LogOut,
  Monitor,
  Moon,
  Palette,
  Play,
  QrCode,
  RefreshCw,
  Server,
  ShieldCheck,
  Sun,
  SunMoon,
  Trash2,
} from "lucide-react";
import type {
  AuthStatus,
  DashboardConfigView,
  DesktopUpdateView,
  DriverInfo,
  HealthView,
  LocalDaemonStartResult,
  MintedPairingCode,
  PairedSessionInfo,
} from "../types";
import type { ThemePreference } from "../lib/theme";
import {
  getNotificationPermission,
  getNotificationsEnabled,
  requestNotificationPermission,
  setNotificationsEnabled,
  type NotificationPermissionState,
} from "../lib/notifications";
import { formatTimestamp } from "../lib/httpTransport";
import {
  DEFAULT_DRIVER_OPTIONS,
  validateDriverSelection,
} from "../lib/onboarding";
import {
  AUTOMATIC_MODEL_VALUE,
  CUSTOM_MODEL_VALUE,
  driverCardQuotaSummary,
  driverInstallHint,
  driverIsAvailable,
  driverKind,
  driverLabel,
  driverModelSummary,
  driverModels,
  driverModelsFallbackNote,
  driverSelectionReasonLabel,
} from "../lib/drivers";
import {
  localDaemonResultKind,
  localDaemonResultMessage,
} from "../lib/connection";
import {
  getAuthBadgeText,
  isLocalAuthMode,
  isLoopbackDaemonUrl,
} from "../lib/auth";
import { api, isTauriRuntime } from "../lib/tauri";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  Input,
  PageHeader,
  SectionHeading,
  Switch,
} from "./ui";

interface SettingsViewProps {
  config: DashboardConfigView | null;
  authStatus: AuthStatus;
  isLocal?: boolean;
  health: HealthView | null;
  drivers: DriverInfo[];
  activeDriver: string | null;
  activeModel: string | null;
  activeDriverReason: string | null;
  devMode: boolean;
  theme: ThemePreference;
  pairedSessions: PairedSessionInfo[];
  currentAuthSessionId: string | null;
  onToggleDevMode: (enabled: boolean) => void;
  onStartLocalDaemon: () => Promise<LocalDaemonStartResult>;
  onThemeChange: (theme: ThemePreference) => void;
  onOpenDevMode: () => void;
  onConnectDaemon: (url: string) => Promise<void>;
  onSaveActiveDriver: (driver: string, model: string | null) => Promise<void>;
  onSaveDriverDefaultModel: (
    kind: string,
    model: string | null,
  ) => Promise<void>;
  onPairWithCode: (code: string) => Promise<void>;
  onMintPairingCode: () => Promise<MintedPairingCode | null>;
  onSetBearerToken: (token: string) => Promise<void>;
  onLogout: () => Promise<void>;
  onRefreshPairedSessions: () => Promise<void>;
  onRevokePairedSession: (id: string, isCurrent: boolean) => void;
}

function DriverDefaultModelControl({
  driver,
  driverName,
  onSave,
}: {
  driver: DriverInfo;
  driverName: string;
  onSave: (kind: string, model: string | null) => Promise<void>;
}) {
  const kind = driverKind(driver);
  const models = driverModels(driver);
  const savedModel = driver.default_model?.trim() ?? "";
  const [selected, setSelected] = useState(savedModel || AUTOMATIC_MODEL_VALUE);
  const [customModel, setCustomModel] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setSelected(savedModel || AUTOMATIC_MODEL_VALUE);
    setCustomModel("");
    setError(null);
  }, [savedModel, kind]);

  const isCustom = selected === CUSTOM_MODEL_VALUE;
  const pendingModel = isCustom
    ? customModel.trim()
    : selected === AUTOMATIC_MODEL_VALUE
      ? null
      : selected;
  const dirty = isCustom
    ? customModel.trim().length > 0
    : selected !== (savedModel || AUTOMATIC_MODEL_VALUE);
  const fallbackNote = driverModelsFallbackNote(driver);

  const handleSave = async () => {
    if (busy) return;
    const validationError = validateDriverSelection(kind, pendingModel);
    if (validationError) {
      setError(validationError);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onSave(kind, pendingModel);
      setSelected(pendingModel || AUTOMATIC_MODEL_VALUE);
      setCustomModel("");
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="mt-3 space-y-1.5 border-t border-border-subtle pt-3">
      <label
        htmlFor={`driver-default-model-${kind}`}
        className="block text-[11px] font-medium text-ink-secondary"
      >
        Modèle par défaut
      </label>
      <div className="flex flex-wrap gap-2 sm:flex-nowrap">
        <select
          id={`driver-default-model-${kind}`}
          value={selected}
          disabled={busy}
          onChange={(e) => {
            setSelected(e.target.value);
            setError(null);
          }}
          className="h-8 min-w-0 flex-1 rounded-lg border border-border bg-canvas px-2 text-[11px] text-ink outline-none focus:border-accent disabled:opacity-60"
        >
          <option value={AUTOMATIC_MODEL_VALUE}>Automatique (recommandé)</option>
          {models.map((model) => (
            <option key={model} value={model}>
              {model}
            </option>
          ))}
          <option value={CUSTOM_MODEL_VALUE}>Autre modèle…</option>
        </select>
        <Button
          type="button"
          variant="secondary"
          size="xs"
          loading={busy}
          disabled={!dirty || busy}
          onClick={() => void handleSave()}
        >
          Enregistrer
        </Button>
      </div>
      {isCustom && (
        <Input
          type="text"
          value={customModel}
          onChange={(e) => setCustomModel(e.target.value)}
          placeholder="ex. claude-sonnet-4-5"
          aria-label={`Modèle personnalisé pour ${driverName}`}
          className="h-8 font-mono text-[11px]"
        />
      )}
      <p className="text-[10px] leading-relaxed text-ink-muted">
        {savedModel
          ? `Modèle par défaut actuel : ${savedModel}`
          : "Automatique : le CLI choisit son modèle par défaut."}
      </p>
      {fallbackNote && (
        <p className="text-[10px] leading-relaxed text-ink-muted">
          {fallbackNote}
        </p>
      )}
      {error && <p className="text-[10px] text-danger">{error}</p>}
    </div>
  );
}

export function SettingsView({
  config,
  authStatus,
  isLocal,
  health,
  drivers,
  activeDriver,
  activeModel,
  activeDriverReason,
  devMode,
  theme,
  pairedSessions,
  currentAuthSessionId,
  onToggleDevMode,
  onStartLocalDaemon,
  onThemeChange,
  onOpenDevMode,
  onConnectDaemon,
  onSaveActiveDriver,
  onSaveDriverDefaultModel,
  onPairWithCode,
  onMintPairingCode,
  onSetBearerToken,
  onLogout,
  onRefreshPairedSessions,
  onRevokePairedSession,
}: SettingsViewProps) {
  const [serverUrl, setServerUrl] = useState(
    config?.api_url || "http://127.0.0.1:7878",
  );
  const [selectedDriver, setSelectedDriver] = useState(
    activeDriver || "claude",
  );
  const activeReasonLabel = driverSelectionReasonLabel(
    activeDriver,
    activeDriverReason,
  );
  const [driverBusy, setDriverBusy] = useState(false);
  const [driverError, setDriverError] = useState<string | null>(null);
  const [driverSaved, setDriverSaved] = useState(false);
  const [notifEnabled, setNotifEnabled] = useState(() =>
    getNotificationsEnabled(),
  );
  const [notifPermission, setNotifPermission] =
    useState<NotificationPermissionState>(() => getNotificationPermission());

  const handleToggleNotifications = async (checked: boolean) => {
    if (!checked) {
      setNotificationsEnabled(false);
      setNotifEnabled(false);
      return;
    }
    let perm = getNotificationPermission();
    if (perm === "default") {
      perm = await requestNotificationPermission();
    }
    setNotifPermission(perm);
    if (perm === "granted") {
      setNotificationsEnabled(true);
      setNotifEnabled(true);
    } else {
      setNotificationsEnabled(false);
      setNotifEnabled(false);
    }
  };
  const [pairingCode, setPairingCode] = useState("");
  const [bearerToken, setBearerToken] = useState("");
  const [showManualAuth, setShowManualAuth] = useState(false);
  const [busy, setBusy] = useState(false);
  const [localStartBusy, setLocalStartBusy] = useState(false);
  const [localStartFeedback, setLocalStartFeedback] = useState<{
    kind: "success" | "info" | "error";
    text: string;
  } | null>(null);

  useEffect(() => {
    if (config?.api_url) {
      setServerUrl(config.api_url);
    }
  }, [config?.api_url]);

  useEffect(() => {
    if (authStatus.authenticated) {
      setShowManualAuth(false);
    }
  }, [authStatus.authenticated]);
  const [qrBusy, setQrBusy] = useState(false);
  const [qrDataUrl, setQrDataUrl] = useState<string | null>(null);
  const [qrLoginUrl, setQrLoginUrl] = useState<string | null>(null);
  const [qrTtlSecs, setQrTtlSecs] = useState<number | null>(null);
  const [qrError, setQrError] = useState<string | null>(null);
  const [qrCopied, setQrCopied] = useState(false);

  const handleGenerateQr = async () => {
    if (qrBusy) return;
    setQrBusy(true);
    setQrError(null);
    setQrCopied(false);
    try {
      const minted = await onMintPairingCode();
      if (!minted) {
        return;
      }
      const baseOrigin = (config?.api_url || window.location.origin).replace(
        /\/+$/,
        "",
      );
      const magicPath =
        minted.magic_path || `/v1/auth/magic?code=${minted.code}`;
      const url = minted.magic_url || `${baseOrigin}${magicPath}`;
      const dataUrl = await QRCode.toDataURL(url, {
        width: 220,
        margin: 2,
        errorCorrectionLevel: "M",
      });
      setQrLoginUrl(url);
      setQrDataUrl(dataUrl);
      setQrTtlSecs(minted.ttl_secs ?? null);
    } catch (err) {
      setQrError(String(err));
      setQrDataUrl(null);
      setQrLoginUrl(null);
    } finally {
      setQrBusy(false);
    }
  };

  const handleCopyLoginLink = async () => {
    if (!qrLoginUrl) return;
    try {
      await navigator.clipboard.writeText(qrLoginUrl);
      setQrCopied(true);
      window.setTimeout(() => setQrCopied(false), 2000);
    } catch {
      setQrError("Impossible de copier le lien automatiquement.");
    }
  };

  const desktop = isTauriRuntime();
  const localMode = isLocal ?? isLocalAuthMode(authStatus.mode);
  const canStartLocalDaemon =
    desktop && (localMode || isLoopbackDaemonUrl(serverUrl));
  const [appVersion, setAppVersion] = useState<string | null>(null);
  const [update, setUpdate] = useState<DesktopUpdateView | null>(null);
  const [updateError, setUpdateError] = useState<string | null>(null);
  const [updateChecking, setUpdateChecking] = useState(false);
  const [updateInstalling, setUpdateInstalling] = useState(false);

  useEffect(() => {
    if (!desktop) return;
    let active = true;
    void api
      .desktopVersion()
      .then((version) => {
        if (active) setAppVersion(version);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [desktop]);

  const handleCheckUpdate = async () => {
    if (updateChecking || updateInstalling) return;
    setUpdateChecking(true);
    setUpdateError(null);
    try {
      const result = await api.checkDesktopUpdate();
      setUpdate(result);
      setAppVersion(result.current_version);
    } catch (err) {
      setUpdate(null);
      setUpdateError(String(err));
    } finally {
      setUpdateChecking(false);
    }
  };

  const handleInstallUpdate = async () => {
    if (updateInstalling) return;
    setUpdateError(null);
    setUpdateInstalling(true);
    try {
      await api.installDesktopUpdate();
    } catch (err) {
      setUpdateInstalling(false);
      setUpdateError(String(err));
    }
  };

  useEffect(() => {
    if (activeDriver) {
      setSelectedDriver(activeDriver);
    }
  }, [activeDriver]);

  const driverSelectionDirty =
    !activeDriver || selectedDriver !== activeDriver;

  const handleSaveDriver = async (e: React.FormEvent) => {
    e.preventDefault();
    if (driverBusy) return;
    const validationError = validateDriverSelection(selectedDriver, null);
    if (validationError) {
      setDriverError(validationError);
      setDriverSaved(false);
      return;
    }
    setDriverBusy(true);
    setDriverError(null);
    setDriverSaved(false);
    try {
      await onSaveActiveDriver(selectedDriver, null);
      setDriverSaved(true);
      window.setTimeout(() => setDriverSaved(false), 2500);
    } catch (err) {
      setDriverError(String(err));
    } finally {
      setDriverBusy(false);
    }
  };

  const handleStartLocal = async () => {
    if (localStartBusy) return;
    setLocalStartBusy(true);
    setLocalStartFeedback(null);
    try {
      const result = await onStartLocalDaemon();
      setLocalStartFeedback({
        kind: localDaemonResultKind(result),
        text: localDaemonResultMessage(result),
      });
    } catch (err) {
      setLocalStartFeedback({ kind: "error", text: String(err) });
    } finally {
      setLocalStartBusy(false);
    }
  };

  const handleConnect = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!serverUrl.trim() || busy) return;
    setBusy(true);
    try {
      await onConnectDaemon(serverUrl.trim());
    } finally {
      setBusy(false);
    }
  };

  const handlePair = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!pairingCode.trim() || busy) return;
    setBusy(true);
    try {
      await onPairWithCode(pairingCode.trim());
      setPairingCode("");
    } finally {
      setBusy(false);
    }
  };

  const handleToken = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!bearerToken.trim() || busy) return;
    setBusy(true);
    try {
      await onSetBearerToken(bearerToken.trim());
      setBearerToken("");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="h-full overflow-y-auto px-5 py-6 sm:px-8 lg:px-10">
      <div className="mx-auto max-w-3xl space-y-6">
        <PageHeader
          title="Réglages"
          description="Connectez votre serveur Tacet (local ou VPS), suivez vos quotas d'abonnement, sécurisez votre session et ajustez le mode d'affichage."
        />

        {/* Desktop app updates (dev channel) */}
        {desktop && (
          <Card>
            <SectionHeading
              icon={<RefreshCw className="h-4 w-4" />}
              title="Mises à jour"
              description="Canal dev : récupère les builds signées publiées après chaque fusion sur main."
              action={
                appVersion ? (
                  <Badge tone="neutral">v{appVersion}</Badge>
                ) : undefined
              }
            />
            <div className="mt-4 flex flex-wrap items-center gap-2">
              <Button
                variant="secondary"
                size="sm"
                loading={updateChecking}
                disabled={updateInstalling}
                onClick={() => void handleCheckUpdate()}
              >
                <RefreshCw className="h-3.5 w-3.5" />
                Vérifier les mises à jour
              </Button>
              {update?.available && (
                <Button
                  variant="primary"
                  size="sm"
                  loading={updateInstalling}
                  onClick={() => void handleInstallUpdate()}
                >
                  <Download className="h-3.5 w-3.5" />
                  Installer v{update.version}
                </Button>
              )}
            </div>
            {update && !update.available && !updateError && (
              <p className="mt-3 text-xs text-ink-secondary">
                Tacet est à jour.
              </p>
            )}
            {update?.available && (
              <div className="mt-3 space-y-1 rounded-xl border border-accent-border bg-accent-soft/60 p-3 text-xs text-ink">
                <p className="font-semibold">
                  Nouvelle version {update.version} disponible
                </p>
                {update.notes && (
                  <p className="whitespace-pre-line text-ink-secondary">
                    {update.notes}
                  </p>
                )}
                {updateInstalling && (
                  <p className="text-ink-secondary">
                    Téléchargement et installation en cours, l'application va se
                    relancer…
                  </p>
                )}
              </div>
            )}
            {updateError && (
              <p className="mt-3 text-xs text-danger">{updateError}</p>
            )}
          </Card>
        )}

        {/* Appearance / theme */}
        <Card>
          <div className="flex flex-wrap items-center justify-between gap-4">
            <div className="flex items-start gap-3.5">
              <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border border-accent-border bg-accent-soft text-accent">
                <SunMoon className="h-5 w-5" />
              </div>
              <div className="min-w-0">
                <h2 className="text-sm font-semibold text-ink">Apparence</h2>
                <p className="mt-0.5 text-xs leading-relaxed text-ink-secondary">
                  Choisissez comment Tacet s'affiche sur cet appareil.
                </p>
              </div>
            </div>
            <div
              role="radiogroup"
              aria-label="Thème de l'interface"
              className="inline-flex rounded-[10px] border border-border bg-surface-1 p-0.5"
            >
              {(
                [
                  { id: "auto", label: "Auto", icon: Monitor },
                  { id: "light", label: "Clair", icon: Sun },
                  { id: "dark", label: "Sombre", icon: Moon },
                  { id: "slate", label: "Gris-bleu", icon: Palette },
                ] as const
              ).map((option) => {
                const Icon = option.icon;
                const active = theme === option.id;
                return (
                  <button
                    key={option.id}
                    type="button"
                    role="radio"
                    aria-checked={active}
                    onClick={() => onThemeChange(option.id)}
                    className={
                      active
                        ? "inline-flex items-center gap-1.5 rounded-lg bg-canvas px-2.5 py-1 text-[11.5px] font-semibold text-ink shadow-xs transition-colors"
                        : "inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-[11.5px] font-medium text-ink-secondary transition-colors hover:text-ink"
                    }
                  >
                    <Icon className="h-3.5 w-3.5" />
                    <span>{option.label}</span>
                  </button>
                );
              })}
            </div>
          </div>
        </Card>

        {/* Desktop notifications */}
        <Card>
          <div className="flex items-center justify-between gap-4">
            <div className="flex items-start gap-3.5">
              <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border border-accent-border bg-accent-soft text-accent">
                <Bell className="h-5 w-5" />
              </div>
              <div className="min-w-0">
                <h2 className="text-sm font-semibold text-ink">
                  Notifications bureau
                </h2>
                <p className="mt-0.5 text-xs leading-relaxed text-ink-secondary">
                  Alerte lorsque l'application est en arrière-plan pour les
                  approbations en attente et les routines terminées (sans
                  arguments ni secrets).
                </p>
                {notifPermission === "denied" && (
                  <p className="mt-1 text-[11px] text-warning">
                    Permission refusée par le navigateur ou le système.
                  </p>
                )}
                {notifPermission === "unsupported" && (
                  <p className="mt-1 text-[11px] text-ink-muted">
                    Les notifications natives ne sont pas disponibles ici.
                  </p>
                )}
              </div>
            </div>
            {notifPermission !== "unsupported" && (
              <Switch
                checked={notifEnabled && notifPermission === "granted"}
                onChange={(checked) => {
                  void handleToggleNotifications(checked);
                }}
                ariaLabel="Activer les notifications bureau"
              />
            )}
          </div>
        </Card>

        {/* Developer Mode toggle */}
        <Card>
          <div className="flex items-center justify-between gap-4">
            <div className="flex items-start gap-3.5">
              <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border border-accent-border bg-accent-soft text-accent">
                <Code2 className="h-5 w-5" />
              </div>
              <div className="min-w-0">
                <h2 className="text-sm font-semibold text-ink">
                  Mode Développeur
                </h2>
                <p className="mt-0.5 text-xs leading-relaxed text-ink-secondary">
                  Active les outils avancés pour le code : équipe multi-agents,
                  validation de Pull Requests, permissions fines, journal
                  d'audit et options Git.
                </p>
                {devMode && (
                  <Button
                    variant="secondary"
                    size="xs"
                    onClick={onOpenDevMode}
                    className="mt-2.5"
                  >
                    <Code2 className="h-3.5 w-3.5" />
                    Ouvrir le Mode Développeur
                  </Button>
                )}
              </div>
            </div>
            <Switch
              checked={devMode}
              onChange={onToggleDevMode}
              ariaLabel="Activer le Mode Développeur"
            />
          </div>
        </Card>

        {/* Server connection */}
        <Card className="space-y-4">
          <SectionHeading
            icon={<Server className="h-4 w-4" />}
            title="Serveur Tacet (local ou VPS)"
            action={
              health ? (
                <Badge tone="success" dot>
                  <CheckCircle2 className="h-3 w-3" />
                  {health.state_label}
                </Badge>
              ) : (
                <Badge tone="neutral" dot>
                  Hors ligne
                </Badge>
              )
            }
          />

          <form
            onSubmit={(e) => void handleConnect(e)}
            className="flex flex-wrap gap-2 sm:flex-nowrap"
          >
            <Input
              type="text"
              value={serverUrl}
              onChange={(e) => setServerUrl(e.target.value)}
              placeholder="http://127.0.0.1:7878 ou https://mon-vps.example.com"
              className="min-w-0 flex-1 font-mono text-xs"
            />
            <Button type="submit" variant="primary" size="md" loading={busy}>
              Connecter
            </Button>
          </form>
          <p className="text-xs leading-relaxed text-ink-muted">
            En local, Tacet utilise une connexion locale sécurisée sans jeton.
            Pour un serveur distant (VPS), saisissez son adresse{" "}
            <code className="rounded-md border border-border-subtle bg-canvas px-1.5 py-0.5 font-mono text-[11px] text-ink-secondary">
              https://
            </code>{" "}
            (Tailscale Serve) pour activer l'appairage.
          </p>

          {canStartLocalDaemon && (
            <div className="space-y-2 rounded-xl border border-border-subtle bg-canvas/75 p-3.5">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="min-w-0">
                  <h3 className="text-xs font-semibold text-ink">
                    Serveur local
                  </h3>
                  <p className="mt-0.5 text-[11px] leading-relaxed text-ink-secondary">
                    Démarre tacet-daemon sur cet ordinateur (boucle locale
                    sécurisée, sans jeton) et reconnecte l'application
                    automatiquement.
                  </p>
                </div>
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  loading={localStartBusy}
                  onClick={() => void handleStartLocal()}
                >
                  <Play className="h-3.5 w-3.5" />
                  Démarrer le serveur local
                </Button>
              </div>
              {localStartFeedback && (
                <p
                  role={
                    localStartFeedback.kind === "error" ? "alert" : "status"
                  }
                  className={`text-xs leading-relaxed ${
                    localStartFeedback.kind === "error"
                      ? "text-danger"
                      : localStartFeedback.kind === "success"
                        ? "text-success"
                        : "text-ink-secondary"
                  }`}
                >
                  {localStartFeedback.text}
                </p>
              )}
            </div>
          )}
        </Card>

        {/* Subscription quotas overview */}
        <Card className="space-y-4">
          <SectionHeading
            icon={<Cpu className="h-4 w-4" />}
            title="Abonnements & Quotas"
            description="Choisissez votre abonnement IA par défaut et suivez l'état des CLI détectés, sans clé API obligatoire."
          />

          {activeDriverReason === "env_override" && (
            <div className="flex items-start gap-2 rounded-xl border border-warning-border bg-warning-soft px-3.5 py-2.5 text-[11px] leading-relaxed text-ink">
              <span
                aria-hidden="true"
                className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-warning"
              />
              <span>
                <strong className="font-semibold">
                  {activeReasonLabel || "Driver forcé par l'environnement"}.
                </strong>{" "}
                La sélection ci-dessous est enregistrée comme préférence, mais
                reste surchargée par l'environnement tant que la variable est
                définie.
              </span>
            </div>
          )}

          <form
            onSubmit={(e) => void handleSaveDriver(e)}
            className="grid grid-cols-1 gap-3 rounded-xl border border-border-subtle bg-canvas/70 p-3.5 sm:grid-cols-[1fr_auto] sm:items-end"
          >
            <div className="space-y-1">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <label
                  htmlFor="active-driver-select"
                  className="block text-[11.5px] font-medium text-ink"
                >
                  Driver actif
                </label>
                {activeReasonLabel && (
                  <span
                    className="inline-flex items-center rounded-full border border-accent-border bg-accent-soft px-2 py-0.5 text-[10px] font-medium text-accent"
                    title="Raison de la sélection du driver actif"
                  >
                    {activeReasonLabel}
                  </span>
                )}
              </div>
              <select
                id="active-driver-select"
                value={selectedDriver}
                onChange={(e) => setSelectedDriver(e.target.value)}
                className="h-9 w-full rounded-lg border border-border bg-canvas px-2.5 text-xs text-ink outline-none focus:border-accent"
              >
                {DEFAULT_DRIVER_OPTIONS.map((opt) => {
                  const found = drivers.find(
                    (d) => driverKind(d).toLowerCase() === opt.kind,
                  );
                  const detected = found ? driverIsAvailable(found) : false;
                  const suffix = opt.subscription
                    ? detected
                      ? " (détecté)"
                      : " (non détecté)"
                    : "";
                  return (
                    <option key={opt.kind} value={opt.kind}>
                      {opt.label}
                      {suffix}
                    </option>
                  );
                })}
              </select>
            </div>
            <Button
              type="submit"
              variant="primary"
              size="md"
              loading={driverBusy}
              disabled={!driverSelectionDirty || driverBusy}
            >
              {driverSaved ? (
                <>
                  <Check className="h-3.5 w-3.5" />
                  Enregistré
                </>
              ) : (
                "Enregistrer"
              )}
            </Button>
          </form>
          {driverError && (
            <p className="text-xs text-danger">{driverError}</p>
          )}
          {!driverError && activeReasonLabel && (
            <p className="text-[11px] leading-relaxed text-ink-secondary">
              Driver actif :{" "}
              <span className="font-medium text-ink">
                {activeDriver || "auto"}
              </span>{" "}
              — {activeReasonLabel}
            </p>
          )}

          {drivers.length === 0 ? (
            <EmptyState
              compact
              icon={<Cpu className="h-4 w-4" />}
              title="Aucun abonnement remonté"
              description="Assurez-vous que le daemon est connecté et qu'au moins un CLI d'abonnement est authentifié."
            />
          ) : (
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              {drivers.map((drv, idx) => {
                const kind = driverKind(drv, idx);
                const name = driverLabel(drv, idx);
                const available = driverIsAvailable(drv);
                const exhausted = drv.quota?.status === "exhausted";
                const badgeTone = exhausted
                  ? "warning"
                  : drv.active
                    ? "accent"
                    : available
                      ? "success"
                      : "neutral";
                const badgeLabel = exhausted
                  ? "Quota épuisé"
                  : drv.active
                    ? "Actif"
                    : drv.detected
                      ? "Détecté"
                      : available
                        ? "Configuré"
                        : "Non détecté";
                const quotaSummary = driverCardQuotaSummary(drv);
                const installHint = driverInstallHint(drv);
                const resetsAt = drv.quota?.resets_at;
                const transport = drv.transport
                  ? drv.transport.toUpperCase()
                  : null;
                const modelSummary = driverModelSummary(drv, activeModel);
                const canConfigureModel =
                  drv.detected || available || kind === "api";
                return (
                  <div
                    key={kind}
                    className={`rounded-xl border p-3.5 ${
                      drv.active
                        ? "border-accent-border bg-accent-soft/20"
                        : "border-border-subtle bg-canvas/75"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-xs font-semibold text-ink">
                        {name}
                      </span>
                      <Badge tone={badgeTone} dot>
                        {badgeLabel}
                      </Badge>
                    </div>
                    {quotaSummary && (
                      <p className="mt-1.5 text-xs text-ink-secondary">
                        {quotaSummary}
                      </p>
                    )}
                    <p className="mt-1 text-[11px] text-ink-muted">
                      {transport ? `Transport ${transport} · ` : ""}
                      {modelSummary}
                    </p>
                    {installHint && (
                      <p className="mt-1 text-[11px] text-ink-muted">
                        {installHint}
                      </p>
                    )}
                    {drv.active && activeReasonLabel && (
                      <p className="mt-1 text-[11px] text-ink-muted">
                        {activeReasonLabel}
                      </p>
                    )}
                    {resetsAt && (
                      <p className="tabular-nums mt-1 text-[11px] text-ink-muted">
                        Reset : {resetsAt}
                      </p>
                    )}
                    {canConfigureModel && (
                      <DriverDefaultModelControl
                        driver={drv}
                        driverName={name}
                        onSave={onSaveDriverDefaultModel}
                      />
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </Card>

        {/* Authentication & Pairing (remote mode only) / Local status */}
        {localMode ? (
          <Card className="space-y-3">
            <SectionHeading
              icon={<ShieldCheck className="h-4 w-4" />}
              title="Connexion locale"
              action={
                <Badge tone="success">
                  <ShieldCheck className="h-3.5 w-3.5" />
                  {getAuthBadgeText(authStatus, true)}
                </Badge>
              }
            />
            <div className="rounded-xl border border-border-subtle bg-canvas/75 px-3.5 py-3 text-xs leading-relaxed text-ink-secondary">
              Connexion locale sécurisée (sans jeton). L'application communique
              directement avec le service Tacet sur cet ordinateur : aucun code
              d'appairage ni jeton n'est nécessaire. L'appairage s'affiche
              uniquement lorsque vous vous connectez à un serveur distant (VPS).
            </div>
          </Card>
        ) : (
        <Card className="space-y-5">
          <SectionHeading
            icon={<KeyRound className="h-4 w-4" />}
            title="Session & Appairage"
            action={
              authStatus.authenticated ? (
                <Badge tone="success">
                  <ShieldCheck className="h-3.5 w-3.5" />
                  {getAuthBadgeText(authStatus, false)}
                </Badge>
              ) : (
                <Badge tone="neutral">Non connecté</Badge>
              )
            }
          />

          {authStatus.authenticated && !showManualAuth ? (
            <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border-subtle bg-canvas/75 px-3.5 py-3">
              <p className="text-xs text-ink-secondary">
                {authStatus.mode === "paired"
                  ? "Session appairée et mémorisée automatiquement sur cet appareil — aucun code d'appairage à ressaisir."
                  : "Jeton API actif pour cette session."}
              </p>
              <Button
                variant="ghost"
                size="xs"
                onClick={() => setShowManualAuth(true)}
              >
                Ré-appairer manuellement
              </Button>
            </div>
          ) : (
            <>
              {!authStatus.authenticated && (
                <p className="text-xs leading-relaxed text-ink-muted">
                  En local, l'application s'appaire automatiquement dès que le
                  daemon est joignable. Pour un serveur distant (VPS), un seul
                  appairage suffit : l'adresse et la session sont mémorisées
                  après redémarrage.
                </p>
              )}

              <form onSubmit={(e) => void handlePair(e)} className="space-y-2">
                <label
                  htmlFor="pairing-code-input"
                  className="block text-xs font-medium text-ink"
                >
                  Code d'appairage à usage unique{" "}
                  <span className="font-normal text-ink-muted">
                    (recommandé — débloque aussi les approbations d'outils)
                  </span>
                </label>
                <div className="flex flex-wrap gap-2 sm:flex-nowrap">
                  <Input
                    id="pairing-code-input"
                    type="password"
                    value={pairingCode}
                    onChange={(e) => setPairingCode(e.target.value)}
                    placeholder="Collez le code d'appairage…"
                    className="min-w-0 flex-1"
                  />
                  <Button
                    type="submit"
                    variant="primary"
                    size="md"
                    disabled={!pairingCode.trim() || busy}
                  >
                    Appairer
                  </Button>
                </div>
              </form>

              <form onSubmit={(e) => void handleToken(e)} className="space-y-2">
                <label
                  htmlFor="bearer-token-input"
                  className="block text-xs font-medium text-ink-secondary"
                >
                  Ou jeton API local (optionnel)
                </label>
                <div className="flex flex-wrap gap-2 sm:flex-nowrap">
                  <Input
                    id="bearer-token-input"
                    type="password"
                    value={bearerToken}
                    onChange={(e) => setBearerToken(e.target.value)}
                    placeholder="Jeton Bearer local…"
                    className="min-w-0 flex-1"
                  />
                  <Button
                    type="submit"
                    variant="secondary"
                    size="md"
                    disabled={!bearerToken.trim() || busy}
                  >
                    Utiliser
                  </Button>
                </div>
              </form>

              {authStatus.authenticated && (
                <div>
                  <Button
                    variant="ghost"
                    size="xs"
                    onClick={() => setShowManualAuth(false)}
                  >
                    Masquer les champs manuels
                  </Button>
                </div>
              )}
            </>
          )}

          {authStatus.authenticated && (
            <div className="space-y-3 border-t border-border-subtle pt-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <h3 className="text-xs font-semibold text-ink">
                    Appairer un téléphone / PWA (QR Code)
                  </h3>
                  <p className="mt-0.5 text-[11px] text-ink-muted">
                    Génère un lien de connexion unique (sans saisir de jeton).
                    Utilise{" "}
                    <code className="rounded border border-border-subtle bg-canvas px-1 py-0.5 font-mono text-[10px]">
                      TACET_DAEMON_API_PUBLIC_URL
                    </code>{" "}
                    si configuré.
                  </p>
                </div>
                <Button
                  variant="secondary"
                  size="sm"
                  loading={qrBusy}
                  onClick={() => void handleGenerateQr()}
                >
                  <QrCode className="h-3.5 w-3.5" />
                  {qrDataUrl ? "Régénérer le QR Code" : "Générer un QR Code"}
                </Button>
              </div>
              {qrError && (
                <p className="text-xs text-danger">{qrError}</p>
              )}
              {qrDataUrl && qrLoginUrl && (
                <div className="flex flex-col items-center gap-4 rounded-xl border border-border-subtle bg-canvas/75 p-4 sm:flex-row sm:items-start">
                  <img
                    src={qrDataUrl}
                    alt="QR code d'appairage Tacet à usage unique"
                    width={176}
                    height={176}
                    className="h-44 w-44 shrink-0 rounded-lg border border-border-subtle bg-white p-1"
                  />
                  <div className="min-w-0 flex-1 space-y-2.5 text-center sm:text-left">
                    <p className="text-xs text-ink">
                      Scannez ce code avec votre téléphone pour ouvrir une
                      session appairée immédiatement.
                    </p>
                    {qrTtlSecs !== null && qrTtlSecs > 0 && (
                      <p className="tabular-nums text-[11px] text-ink-muted">
                        Usage unique · expire dans environ{" "}
                        {Math.max(1, Math.round(qrTtlSecs / 60))} min.
                      </p>
                    )}
                    <div className="flex flex-wrap items-center justify-center gap-2 sm:justify-start">
                      <Button
                        variant="primary"
                        size="sm"
                        onClick={() => void handleCopyLoginLink()}
                      >
                        {qrCopied ? (
                          <>
                            <Check className="h-3.5 w-3.5" />
                            Lien copié
                          </>
                        ) : (
                          <>
                            <Copy className="h-3.5 w-3.5" />
                            Copier le lien de connexion
                          </>
                        )}
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => {
                          setQrDataUrl(null);
                          setQrLoginUrl(null);
                          setQrTtlSecs(null);
                          setQrCopied(false);
                        }}
                      >
                        Masquer
                      </Button>
                    </div>
                  </div>
                </div>
              )}
            </div>
          )}

          {authStatus.authenticated && (
            <div className="pt-0.5">
              <Button
                variant="danger-subtle"
                size="sm"
                onClick={() => void onLogout()}
              >
                <LogOut className="h-3.5 w-3.5" />
                Se déconnecter
              </Button>
            </div>
          )}

          {/* Paired sessions list */}
          <div className="space-y-3 border-t border-border-subtle pt-4">
            <div className="flex items-center justify-between gap-2">
              <h3 className="text-xs font-semibold text-ink">
                Appareils &amp; sessions appairées{" "}
                <span className="tabular-nums text-ink-muted">
                  ({pairedSessions.length})
                </span>
              </h3>
              <Button
                variant="ghost"
                size="xs"
                onClick={() => void onRefreshPairedSessions()}
              >
                <RefreshCw className="h-3 w-3" />
                Actualiser
              </Button>
            </div>

            {pairedSessions.length === 0 ? (
              <p className="text-xs text-ink-muted">
                Aucune session appairée active sur ce serveur.
              </p>
            ) : (
              <div className="space-y-2">
                {pairedSessions.map((sess) => {
                  const isCurrent =
                    currentAuthSessionId !== null &&
                    sess.id === currentAuthSessionId;
                  return (
                    <div
                      key={sess.id}
                      className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border-subtle bg-canvas/75 px-3.5 py-2.5"
                    >
                      <div className="min-w-0 space-y-1">
                        <div className="flex flex-wrap items-center gap-2 text-xs font-medium text-ink">
                          <span className="truncate font-mono">{sess.id}</span>
                          {isCurrent && (
                            <Badge tone="success">Session actuelle</Badge>
                          )}
                        </div>
                        <div className="tabular-nums text-[11px] text-ink-muted">
                          Créée : {formatTimestamp(sess.created_at)} · Dernière
                          activité : {formatTimestamp(sess.last_seen_at)} ·
                          Expire : {formatTimestamp(sess.expires_at)}
                        </div>
                      </div>
                      <Button
                        variant="ghost"
                        size="xs"
                        onClick={() =>
                          onRevokePairedSession(sess.id, isCurrent)
                        }
                        className="border border-border hover:border-danger-border hover:bg-danger-soft hover:text-danger"
                      >
                        <Trash2 className="h-3 w-3" />
                        Révoquer
                      </Button>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </Card>
        )}

        {/* Health summary */}
        {health && (
          <Card tone="subtle" className="space-y-4">
            <SectionHeading
              icon={<Activity className="h-4 w-4" />}
              title="État du service"
            />
            <dl className="grid grid-cols-2 gap-3 text-xs sm:grid-cols-3">
              <div className="rounded-xl border border-border-subtle bg-canvas/80 p-3.5">
                <dt className="text-ink-muted">Tours réussis</dt>
                <dd className="tabular-nums mt-1 text-lg font-semibold text-ink">
                  {health.turns_completed}
                </dd>
              </div>
              <div className="rounded-xl border border-border-subtle bg-canvas/80 p-3.5">
                <dt className="text-ink-muted">Routines actives</dt>
                <dd className="tabular-nums mt-1 text-lg font-semibold text-ink">
                  {health.scheduler_enabled_jobs}
                </dd>
              </div>
              <div className="col-span-2 rounded-xl border border-border-subtle bg-canvas/80 p-3.5 sm:col-span-1">
                <dt className="text-ink-muted">Dernière activité</dt>
                <dd className="tabular-nums mt-1.5 truncate text-sm font-medium text-ink">
                  {health.last_turn_at}
                </dd>
              </div>
            </dl>
          </Card>
        )}
      </div>
    </div>
  );
}

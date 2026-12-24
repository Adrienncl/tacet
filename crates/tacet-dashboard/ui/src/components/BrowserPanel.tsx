import { useCallback, useEffect, useState } from "react";
import {
  ArrowRight,
  Globe,
  Hand,
  Loader2,
  Plus,
  RefreshCw,
  ShieldCheck,
  Trash2,
  X,
} from "lucide-react";
import type {
  AuthStatus,
  BrowserSession,
  LiveEventView,
  TeamAgent,
} from "../types";
import { api } from "../lib/tauri";
import { isLocalAuthMode, isRemoteAuthRequired } from "../lib/auth";
import { Badge, Button, Input } from "./ui";

interface BrowserPanelProps {
  agents: TeamAgent[];
  liveEvents: LiveEventView[];
  authStatus: AuthStatus;
  isLocal?: boolean;
  onClose: () => void;
}

function extractSessions(value: Record<string, unknown>): BrowserSession[] {
  return Array.isArray(value.sessions)
    ? (value.sessions as BrowserSession[])
    : [];
}

export function BrowserPanel({
  agents,
  liveEvents,
  authStatus,
  isLocal,
  onClose,
}: BrowserPanelProps) {
  const [sessions, setSessions] = useState<BrowserSession[]>([]);
  const [selectedAgent, setSelectedAgent] = useState<string>(
    agents[0]?.name ?? "assistant",
  );
  const [newAgent, setNewAgent] = useState<string>(
    agents[0]?.name ?? "assistant",
  );
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [navUrl, setNavUrl] = useState("");
  const [selector, setSelector] = useState("");
  const [formText, setFormText] = useState("");
  const [confirmTeardown, setConfirmTeardown] = useState(false);

  const refresh = useCallback(async (preferredAgent?: string) => {
    setLoading(true);
    try {
      const res = await api.fetchBrowserSessions();
      const list = extractSessions(res);
      setSessions(list);
      setSelectedAgent((previous) => {
        const candidate = (preferredAgent ?? previous).trim();
        if (candidate && list.some((session) => session.agent === candidate)) {
          return candidate;
        }
        if (list.length > 0) {
          return list[0].agent;
        }
        if (candidate) {
          return candidate;
        }
        return agents[0]?.name ?? "assistant";
      });
      setError(null);
    } catch (err) {
      setError(String(err));
    } finally {
      setLoading(false);
    }
  }, [agents]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const latestEvent = liveEvents[0];
  const latestCursor = latestEvent?.cursor;
  const latestType = latestEvent?.event_type;
  useEffect(() => {
    if (latestType && latestType.startsWith("browser_")) {
      void refresh();
    }
  }, [latestCursor, latestType, refresh]);

  const selectedSession =
    sessions.find((session) => session.agent === selectedAgent) ?? null;
  const humanControl = selectedSession?.control === "human";
  const isCdpBackend = selectedSession?.backend_mode === "cdp";
  const isRasterPreview =
    selectedSession?.preview?.mime === "image/jpeg" ||
    selectedSession?.preview?.mime === "image/png";

  const runAction = async (
    key: string,
    operation: () => Promise<unknown>,
    preferredAgent?: string,
    successMessage?: string,
  ) => {
    setBusy(key);
    setError(null);
    setStatus(null);
    try {
      await operation();
      await refresh(preferredAgent ?? selectedAgent);
      if (successMessage) {
        setStatus(successMessage);
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(null);
    }
  };

  const startSession = async () => {
    const agent = newAgent.trim() || selectedAgent.trim() || agents[0]?.name || "assistant";
    if (!agent) {
      setError("Nom d'agent requis.");
      return;
    }
    await runAction(
      "start",
      () => api.startBrowserSession(agent),
      agent,
      `Session navigateur isolée démarrée pour ${agent}.`,
    );
  };

  const toggleControl = async () => {
    if (!selectedSession) return;
    const agent = selectedSession.agent;
    if (humanControl) {
      await runAction(
        "control",
        () => api.browserHandback(agent),
        agent,
        "Contrôle rendu à l'agent.",
      );
    } else {
      await runAction(
        "control",
        () => api.browserTakeover(agent),
        agent,
        "Prise de main humaine active : les actions agent sont suspendues.",
      );
    }
  };

  const togglePermission = async (tabId: string, granted: boolean) => {
    if (!selectedSession) return;
    const agent = selectedSession.agent;
    await runAction(
      `permission-${tabId}`,
      () => api.setBrowserTabPermission(agent, tabId, granted),
      agent,
      granted
        ? "Permission agent accordée pour cet onglet."
        : "Permission agent révoquée pour cet onglet.",
    );
  };

  const sendHumanAction = async (
    payload: Record<string, unknown>,
    successMessage?: string,
  ) => {
    if (!selectedSession) return;
    if (!humanControl) {
      setError("Prenez la main avant d'utiliser les contrôles humains.");
      return;
    }
    const agent = selectedSession.agent;
    await runAction(
      "human-action",
      () => api.browserHumanAction(agent, payload),
      agent,
      successMessage,
    );
  };

  const submitNavigate = async (e: React.FormEvent) => {
    e.preventDefault();
    const url = navUrl.trim();
    if (!url) return;
    await sendHumanAction(
      {
        action: "navigate",
        url,
        tab_id: selectedSession?.active_tab_id ?? undefined,
      },
      "Navigation effectuée.",
    );
    setNavUrl("");
  };

  const submitClick = async () => {
    const value = selector.trim();
    if (!value) {
      setError("Sélecteur requis pour cliquer.");
      return;
    }
    await sendHumanAction(
      {
        action: "click",
        selector: value,
        tab_id: selectedSession?.active_tab_id ?? undefined,
      },
      "Clic envoyé.",
    );
  };

  const submitType = async () => {
    const value = formText;
    if (!value) {
      setError("Texte requis pour remplir un champ.");
      return;
    }
    await sendHumanAction(
      {
        action: "type",
        selector: selector.trim() || undefined,
        text: value,
        tab_id: selectedSession?.active_tab_id ?? undefined,
      },
      "Saisie envoyée.",
    );
    setFormText("");
  };

  const teardown = async () => {
    if (!selectedSession) return;
    const agent = selectedSession.agent;
    setConfirmTeardown(false);
    await runAction(
      "teardown",
      () => api.teardownBrowserSession(agent),
      undefined,
      `Session navigateur de ${agent} fermée et profil isolé supprimé.`,
    );
  };

  return (
    <aside
      aria-label="Panneau navigateur isolé"
      className="flex h-full min-h-0 w-full flex-col overflow-hidden bg-surface-1"
    >
      <div className="flex items-center justify-between gap-2 border-b border-border-subtle px-4 py-3">
        <div className="flex min-w-0 items-center gap-2">
          <Globe className="h-4 w-4 shrink-0 text-accent" />
          <div className="min-w-0">
            <h2 className="truncate text-sm font-semibold text-ink">
              Navigateur isolé
            </h2>
            <p className="truncate text-[11px] text-ink-muted">
              Profil par agent · permission explicite par onglet
            </p>
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <Button
            variant="ghost"
            size="icon"
            onClick={() => void refresh()}
            title="Rafraîchir le navigateur"
            aria-label="Rafraîchir le navigateur"
            disabled={loading}
          >
            <RefreshCw
              className={loading ? "h-4 w-4 animate-spin" : "h-4 w-4"}
            />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            onClick={onClose}
            title="Fermer le panneau navigateur"
            aria-label="Fermer le panneau navigateur"
          >
            <X className="h-4 w-4" />
          </Button>
        </div>
      </div>

      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-3.5">
        {isRemoteAuthRequired(
          authStatus,
          isLocal ?? isLocalAuthMode(authStatus.mode),
        ) && (
          <div className="rounded-xl border border-warning-border bg-warning-soft px-3 py-2 text-[11px] leading-relaxed text-ink-secondary">
            Connectez la session (code d'appairage ou jeton) pour piloter le
            navigateur. La prévisualisation reste visible en lecture.
          </div>
        )}

        <div className="space-y-2">
          {sessions.length > 0 && (
            <div className="flex flex-wrap gap-1.5">
              {sessions.map((session) => {
                const active = session.agent === selectedAgent;
                return (
                  <button
                    key={session.agent}
                    type="button"
                    onClick={() => {
                      setSelectedAgent(session.agent);
                      setConfirmTeardown(false);
                    }}
                    className={
                      active
                        ? "rounded-lg border border-accent-border bg-accent-soft px-2.5 py-1 text-[11px] font-semibold text-accent"
                        : "rounded-lg border border-border bg-surface-2 px-2.5 py-1 text-[11px] font-medium text-ink-secondary transition-colors hover:border-border-strong hover:text-ink"
                    }
                  >
                    {session.agent}
                  </button>
                );
              })}
            </div>
          )}
          <div className="flex items-end gap-1.5">
            <Input
              value={newAgent}
              onChange={(e) => setNewAgent(e.target.value)}
              placeholder="nom de l'agent"
              aria-label="Nom de l'agent navigateur"
              className="min-w-0 flex-1"
            />
            <Button
              variant="primary"
              size="sm"
              loading={busy === "start"}
              onClick={() => void startSession()}
            >
              <Plus className="h-3.5 w-3.5" />
              Démarrer
            </Button>
          </div>
        </div>

        {error && (
          <div
            role="alert"
            className="rounded-xl border border-danger-border bg-danger-soft px-3 py-2 text-[11px] leading-relaxed text-danger"
          >
            {error}
          </div>
        )}
        {status && (
          <div
            role="status"
            className="rounded-xl border border-success-border bg-surface-2 px-3 py-2 text-[11px] leading-relaxed text-success"
          >
            {status}
          </div>
        )}

        {!selectedSession ? (
          <div className="rounded-2xl border border-dashed border-border bg-surface-2/60 px-4 py-8 text-center">
            <Globe className="mx-auto mb-2 h-6 w-6 text-ink-muted" />
            <p className="text-xs font-medium text-ink">
              Aucune session navigateur active
            </p>
            <p className="mt-1 text-[11px] leading-relaxed text-ink-muted">
              Démarrez une session isolée pour un agent afin d'afficher son
              aperçu en direct et ses onglets.
            </p>
          </div>
        ) : (
          <div className="space-y-3">
            <section className="space-y-2 rounded-2xl border border-border bg-surface-2/70 p-3">
              <div className="flex items-center justify-between gap-2">
                <div className="min-w-0">
                  <div className="truncate text-[13px] font-semibold text-ink">
                    {selectedSession.agent}
                  </div>
                  <div className="text-[11px] text-ink-muted">
                    {selectedSession.tabs.length} onglet(s) ·{" "}
                    {selectedSession.downloads.length} téléchargement(s)
                  </div>
                </div>
                <div className="flex shrink-0 flex-col items-end gap-1">
                  <Badge tone={humanControl ? "accent" : "success"} dot>
                    {humanControl ? "Contrôle humain" : "Contrôle agent"}
                  </Badge>
                  <Badge tone={isCdpBackend ? "success" : "warning"}>
                    {isCdpBackend
                      ? "CDP"
                      : "Mode simulé (Chromium non détecté)"}
                  </Badge>
                </div>
              </div>
              <Button
                variant={humanControl ? "success" : "danger-subtle"}
                size="md"
                loading={busy === "control"}
                onClick={() => void toggleControl()}
                className="w-full"
              >
                <Hand className="h-4 w-4" />
                {humanControl ? "Rendre la main à l'agent" : "Prendre la main"}
              </Button>
            </section>

            <section className="overflow-hidden rounded-2xl border border-border bg-surface-1">
              {selectedSession.preview?.data_uri ? (
                <img
                  src={selectedSession.preview.data_uri}
                  alt={`Aperçu en direct du navigateur de ${selectedSession.agent}`}
                  className={
                    isRasterPreview
                      ? "aspect-[16/10] w-full bg-surface-2 object-contain"
                      : "aspect-[16/10] w-full bg-surface-2 object-cover"
                  }
                />
              ) : (
                <div className="flex aspect-[16/10] w-full items-center justify-center bg-surface-2 text-xs text-ink-muted">
                  Aperçu indisponible
                </div>
              )}
              <div className="border-t border-border-subtle px-3 py-2">
                <div className="flex items-center gap-1.5 text-[11px] text-ink-muted">
                  <ShieldCheck className="h-3.5 w-3.5 shrink-0" />
                  <span className="truncate">
                    {selectedSession.tabs.find((tab) => tab.active)?.url ??
                      "about:blank"}
                  </span>
                </div>
              </div>
            </section>

            <section className="space-y-2">
              <div className="flex items-center justify-between">
                <h3 className="text-[11px] font-semibold uppercase tracking-wider text-ink-muted">
                  Onglets et permissions
                </h3>
                <Button
                  variant="secondary"
                  size="xs"
                  disabled={!humanControl || busy !== null}
                  onClick={() =>
                    void sendHumanAction(
                      { action: "new_tab" },
                      "Nouvel onglet ouvert.",
                    )
                  }
                >
                  <Plus className="h-3 w-3" />
                  Onglet
                </Button>
              </div>
              <ul className="space-y-1.5">
                {selectedSession.tabs.map((tab) => (
                  <li
                    key={tab.id}
                    className={
                      tab.active
                        ? "rounded-xl border border-accent-border bg-accent-soft/50 px-2.5 py-2"
                        : "rounded-xl border border-border bg-surface-2/70 px-2.5 py-2"
                    }
                  >
                    <div className="flex items-start justify-between gap-2">
                      <button
                        type="button"
                        disabled={!humanControl || busy !== null || tab.active}
                        onClick={() =>
                          void sendHumanAction({
                            action: "switch_tab",
                            tab_id: tab.id,
                          })
                        }
                        className="min-w-0 flex-1 text-left disabled:cursor-default"
                        title={
                          humanControl
                            ? "Activer cet onglet"
                            : "Prenez la main pour changer d'onglet"
                        }
                      >
                        <div className="truncate text-xs font-medium text-ink">
                          {tab.title || "Onglet"}
                        </div>
                        <div className="truncate font-mono text-[10px] text-ink-muted">
                          {tab.url}
                        </div>
                      </button>
                      {humanControl &&
                        selectedSession.tabs.length > 1 && (
                          <button
                            type="button"
                            onClick={() =>
                              void sendHumanAction({
                                action: "close_tab",
                                tab_id: tab.id,
                              })
                            }
                            disabled={busy !== null}
                            aria-label={`Fermer l'onglet ${tab.title}`}
                            className="rounded-md p-1 text-ink-muted transition-colors hover:bg-surface-3 hover:text-danger"
                          >
                            <X className="h-3.5 w-3.5" />
                          </button>
                        )}
                    </div>
                    <label className="mt-1.5 flex cursor-pointer items-center justify-between gap-2 text-[11px] text-ink-secondary">
                      <span>Permission agent pour cet onglet</span>
                      <input
                        type="checkbox"
                        checked={tab.permitted}
                        disabled={busy !== null}
                        onChange={(e) =>
                          void togglePermission(tab.id, e.target.checked)
                        }
                        className="h-4 w-4 accent-amber-500"
                      />
                    </label>
                  </li>
                ))}
              </ul>
            </section>

            <section className="space-y-2 rounded-2xl border border-border bg-surface-2/70 p-3">
              <h3 className="text-[11px] font-semibold uppercase tracking-wider text-ink-muted">
                Contrôles humains
              </h3>
              {!humanControl && (
                <p className="text-[11px] leading-relaxed text-ink-muted">
                  Prenez la main pour naviguer, cliquer ou remplir un
                  formulaire. Les actions agent sont bloquées pendant votre
                  prise de contrôle.
                </p>
              )}
              <form onSubmit={(e) => void submitNavigate(e)} className="space-y-1.5">
                <Input
                  value={navUrl}
                  onChange={(e) => setNavUrl(e.target.value)}
                  placeholder="https://example.com"
                  aria-label="URL à ouvrir"
                  disabled={!humanControl || busy !== null}
                />
                <Button
                  type="submit"
                  variant="secondary"
                  size="sm"
                  disabled={!humanControl || busy !== null || !navUrl.trim()}
                  className="w-full"
                >
                  <ArrowRight className="h-3.5 w-3.5" />
                  Ouvrir l'URL
                </Button>
              </form>
              <div className="grid grid-cols-1 gap-1.5 border-t border-border-subtle pt-2">
                <Input
                  value={selector}
                  onChange={(e) => setSelector(e.target.value)}
                  placeholder="Sélecteur CSS (#email)"
                  aria-label="Sélecteur CSS"
                  disabled={!humanControl || busy !== null}
                />
                <div className="flex gap-1.5">
                  <Input
                    value={formText}
                    onChange={(e) => setFormText(e.target.value)}
                    placeholder="Texte du formulaire"
                    aria-label="Texte du formulaire"
                    disabled={!humanControl || busy !== null}
                    className="min-w-0 flex-1"
                  />
                  <Button
                    variant="secondary"
                    size="sm"
                    disabled={!humanControl || busy !== null || !formText}
                    loading={busy === "human-action"}
                    onClick={() => void submitType()}
                  >
                    Saisir
                  </Button>
                </div>
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={
                    !humanControl || busy !== null || !selector.trim()
                  }
                  onClick={() => void submitClick()}
                >
                  Cliquer
                </Button>
              </div>
            </section>

            {selectedSession.downloads.length > 0 && (
              <section className="space-y-1.5 rounded-2xl border border-border bg-surface-2/70 p-3">
                <h3 className="text-[11px] font-semibold uppercase tracking-wider text-ink-muted">
                  Téléchargements
                </h3>
                <ul className="space-y-1">
                  {selectedSession.downloads.map((download) => (
                    <li
                      key={download.id}
                      className="truncate font-mono text-[11px] text-ink-secondary"
                      title={download.filename}
                    >
                      {download.filename}
                    </li>
                  ))}
                </ul>
              </section>
            )}

            <section className="space-y-2 rounded-2xl border border-border-subtle bg-surface-1/60 p-3">
              {!confirmTeardown ? (
                <Button
                  variant="danger-subtle"
                  size="sm"
                  disabled={busy !== null}
                  onClick={() => setConfirmTeardown(true)}
                  className="w-full"
                >
                  <Trash2 className="h-3.5 w-3.5" />
                  Fermer la session et supprimer le profil
                </Button>
              ) : (
                <div className="space-y-2">
                  <p className="text-[11px] leading-relaxed text-ink-secondary">
                    La session navigateur de {selectedSession.agent} et son
                    profil isolé seront supprimés. Cette action est immédiate.
                  </p>
                  <div className="flex gap-1.5">
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => setConfirmTeardown(false)}
                      className="flex-1"
                    >
                      Annuler
                    </Button>
                    <Button
                      variant="danger"
                      size="sm"
                      loading={busy === "teardown"}
                      onClick={() => void teardown()}
                      className="flex-1"
                    >
                      Confirmer
                    </Button>
                  </div>
                </div>
              )}
            </section>

            {loading && (
              <div className="flex items-center justify-center gap-2 py-2 text-[11px] text-ink-muted">
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                Mise à jour de l'aperçu…
              </div>
            )}
          </div>
        )}
      </div>
    </aside>
  );
}

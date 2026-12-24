import { Globe, ShieldCheck, X } from "lucide-react";
import type {
  AuthStatus,
  DriverInfo,
  MemoryEntry,
  SessionDetailView,
  SessionListItemView,
  TeamAgent,
} from "../types";
import { agentInitials, agentRoleLabel } from "../lib/agents";
import { getDrawerAuthStatusText, isLocalAuthMode } from "../lib/auth";

interface DetailsDrawerProps {
  open: boolean;
  onClose: () => void;
  selectedSessionId: string | null;
  selectedSession: SessionListItemView | null;
  sessionDetail: SessionDetailView | null;
  memoryEntries: MemoryEntry[];
  agents: TeamAgent[];
  drivers: DriverInfo[];
  connected: boolean;
  authStatus: AuthStatus;
  isLocal?: boolean;
  emergencyStopped: boolean;
  browserOpen?: boolean;
  onToggleBrowser?: () => void;
}

function compactText(text: string, max = 150): string {
  const clean = text.replace(/\s+/g, " ").trim();
  if (clean.length <= max) return clean;
  return `${clean.slice(0, max - 1)}…`;
}

export function DetailsDrawer({
  open,
  onClose,
  selectedSessionId,
  selectedSession,
  sessionDetail,
  memoryEntries,
  agents,
  drivers,
  connected,
  authStatus,
  isLocal,
  emergencyStopped,
  browserOpen = false,
  onToggleBrowser,
}: DetailsDrawerProps) {
  if (!open) return null;

  const lastMessage = [...(sessionDetail?.messages ?? [])]
    .reverse()
    .find((message) => message.role !== "system");
  const availableDrivers = drivers.filter((driver) =>
    Boolean(driver.authenticated ?? driver.available),
  );
  const recentMemory = memoryEntries.slice(0, 2);

  return (
    <>
      <button
        type="button"
        aria-label="Fermer les détails"
        onClick={onClose}
        className="fixed inset-0 z-20 bg-black/20 backdrop-blur-[2px] lg:hidden"
      />
      <aside
        aria-label="Détails"
        className="safe-top safe-bottom fixed inset-y-0 right-0 z-30 flex w-64 max-w-[85vw] flex-col gap-3 overflow-y-auto border-l border-border bg-surface-1 p-2.5 shadow-2xl lg:static lg:z-auto lg:h-auto lg:w-56 lg:max-w-none lg:shadow-none"
      >
        <div className="flex items-center justify-between">
          <span className="text-xs font-semibold text-ink">Détails</span>
          <button
            type="button"
            onClick={onClose}
            aria-label="Fermer les détails"
            className="rounded-md p-1 text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>

        <section className="space-y-1.5">
          <div className="text-[9.5px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
            Session en cours
          </div>
          {selectedSessionId ? (
            <div className="rounded-[9px] border border-border bg-canvas px-2 py-2 text-[11px]">
              <div className="truncate font-semibold text-ink">
                #{selectedSessionId}
              </div>
              <div className="tabular-nums mt-0.5 text-[10px] text-ink-secondary">
                {selectedSession
                  ? `${selectedSession.message_count} messages · ${selectedSession.updated_at}`
                  : "Chargement…"}
              </div>
              {lastMessage && (
                <p className="mt-1.5 line-clamp-3 text-[10px] leading-relaxed text-ink-secondary">
                  {compactText(lastMessage.content)}
                </p>
              )}
            </div>
          ) : (
            <div className="rounded-[9px] border border-border bg-canvas px-2 py-2 text-[11px] text-ink-secondary">
              Aucune session active.
            </div>
          )}
        </section>

        {onToggleBrowser && (
          <section className="space-y-1.5">
            <div className="text-[9.5px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
              Navigateur isolé
            </div>
            <div className="rounded-[9px] border border-border bg-canvas px-2 py-2 text-[11px]">
              <div className="flex items-center justify-between gap-1.5 font-semibold text-ink">
                <span className="flex items-center gap-1.5">
                  <Globe className="h-3.5 w-3.5 text-accent" />
                  <span>Aperçu en direct</span>
                </span>
                {browserOpen && (
                  <span className="rounded-full bg-accent-soft px-1.5 py-0.5 text-[9.5px] font-semibold text-accent">
                    Ouvert
                  </span>
                )}
              </div>
              <p className="mt-1 text-[10px] leading-relaxed text-ink-secondary">
                Navigateur isolé par agent avec aperçu live et prise de main.
              </p>
              <button
                type="button"
                onClick={() => {
                  onToggleBrowser();
                  onClose();
                }}
                aria-pressed={browserOpen}
                className="mt-2 w-full rounded-lg border border-border bg-surface-2 px-2 py-1.5 text-[11px] font-medium text-ink transition-colors hover:bg-surface-3"
              >
                {browserOpen ? "Fermer le navigateur" : "Ouvrir le navigateur"}
              </button>
            </div>
          </section>
        )}

        <section className="space-y-1.5">
          <div className="text-[9.5px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
            Mémoire récente
          </div>
          {recentMemory.length === 0 ? (
            <div className="rounded-[9px] border border-border bg-canvas px-2 py-2 text-[11px] text-ink-secondary">
              Aucune mémoire enregistrée.
            </div>
          ) : (
            recentMemory.map((entry) => (
              <div
                key={entry.id}
                className="rounded-[9px] border border-border bg-canvas px-2 py-2 text-[11px]"
              >
                <div className="text-[9.5px] font-semibold tracking-wide text-ink-secondary uppercase">
                  {entry.category}
                </div>
                <p className="mt-0.5 line-clamp-2 text-[10.5px] leading-relaxed text-ink">
                  {compactText(entry.content, 120)}
                </p>
              </div>
            ))
          )}
        </section>

        <section className="space-y-1.5">
          <div className="text-[9.5px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
            Bots &amp; abonnements
          </div>
          {agents.length === 0 ? (
            <div className="rounded-[9px] border border-border bg-canvas px-2 py-2 text-[11px] text-ink-secondary">
              Aucun bot configuré.
            </div>
          ) : (
            agents.slice(0, 3).map((agent) => (
              <div
                key={agent.name}
                className="flex items-center gap-2 rounded-[9px] border border-border bg-canvas px-2 py-1.5 text-[11px]"
              >
                <span className="grid h-5 w-5 shrink-0 place-items-center rounded-md bg-surface-3 text-[9px] font-semibold text-ink-secondary">
                  {agentInitials(agent.name)}
                </span>
                <span className="min-w-0">
                  <span className="block truncate font-medium text-ink">
                    {agent.name}
                  </span>
                  <span className="block truncate text-[10px] text-ink-secondary">
                    {agentRoleLabel(agent.role)}
                  </span>
                </span>
              </div>
            ))
          )}
          {availableDrivers.length > 0 && (
            <div className="rounded-[9px] border border-border bg-canvas px-2 py-2 text-[11px]">
              <div className="text-[10px] text-ink-secondary">
                Abonnements actifs
              </div>
              <div className="mt-1 flex flex-wrap gap-1">
                {availableDrivers.slice(0, 4).map((driver, index) => (
                  <span
                    key={driver.name || driver.id || index}
                    className="rounded-full bg-surface-2 px-1.5 py-0.5 text-[10px] font-medium text-ink-secondary capitalize"
                  >
                    {driver.name || driver.id || "Abonnement"}
                  </span>
                ))}
              </div>
            </div>
          )}
        </section>

        <section className="space-y-1.5">
          <div className="text-[9.5px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
            Confidentialité
          </div>
          <div className="rounded-[9px] border border-border bg-canvas px-2 py-2 text-[11px]">
            <div className="flex items-center gap-1.5 font-semibold text-ink">
              <ShieldCheck className="h-3.5 w-3.5 text-success" />
              <span>100 % local</span>
            </div>
            <p className="mt-1 text-[10px] leading-relaxed text-ink-secondary">
              Vos conversations et fichiers restent sur cet appareil.
            </p>
            <div className="mt-2 space-y-1 text-[10px] text-ink-secondary">
              <div className="flex items-center gap-1.5">
                <span
                  className={`h-1.5 w-1.5 rounded-full ${connected ? "bg-success" : "bg-warning"}`}
                />
                <span>{connected ? "Serveur connecté" : "Serveur hors ligne"}</span>
              </div>
              <div className="flex items-center gap-1.5">
                <span
                  className={`h-1.5 w-1.5 rounded-full ${(isLocal ?? isLocalAuthMode(authStatus.mode)) || authStatus.authenticated ? "bg-success" : "bg-ink-muted"}`}
                />
                <span>
                  {getDrawerAuthStatusText(
                    authStatus,
                    isLocal ?? isLocalAuthMode(authStatus.mode),
                  )}
                </span>
              </div>
              {emergencyStopped && (
                <div className="flex items-center gap-1.5 font-medium text-danger">
                  <span className="h-1.5 w-1.5 rounded-full bg-danger" />
                  <span>Arrêt d'urgence actif</span>
                </div>
              )}
            </div>
          </div>
        </section>
      </aside>
    </>
  );
}

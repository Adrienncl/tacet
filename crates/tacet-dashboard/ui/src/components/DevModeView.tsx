import { useEffect, useState } from "react";
import {
  AlertOctagon,
  Download,
  GitPullRequest,
  RefreshCw,
  Shield,
  ShieldCheck,
  Square,
  Users,
} from "lucide-react";
import type { AuditIntegrityView, TeamAgent } from "../types";

interface DevModeViewProps {
  agents: TeamAgent[];
  auditEvents: Record<string, unknown>[];
  auditIntegrity: AuditIntegrityView | null;
  permissionsJson: string;
  onRefresh: () => Promise<void>;
  onStopAgent: (name: string) => Promise<void>;
  onStopTeam: () => void;
  onValidatePr: (prNumber: number) => void;
  onSavePermissions: (rawJson: string) => Promise<void>;
  onVerifyAuditIntegrity: () => Promise<void>;
  onExportAudit: () => Promise<void>;
  onEmergencyStop: () => void;
  onEmergencyReset: () => Promise<void>;
}

export function DevModeView({
  agents,
  auditEvents,
  auditIntegrity,
  permissionsJson,
  onRefresh,
  onStopAgent,
  onStopTeam,
  onValidatePr,
  onSavePermissions,
  onVerifyAuditIntegrity,
  onExportAudit,
  onEmergencyStop,
  onEmergencyReset,
}: DevModeViewProps) {
  const [prNumber, setPrNumber] = useState("");
  const [permDraft, setPermDraft] = useState(permissionsJson);
  const [permDirty, setPermDirty] = useState(false);
  const [savingPerm, setSavingPerm] = useState(false);
  const [checkingIntegrity, setCheckingIntegrity] = useState(false);
  const [exportingAudit, setExportingAudit] = useState(false);

  useEffect(() => {
    if (!permDirty) {
      setPermDraft(permissionsJson);
    }
  }, [permissionsJson, permDirty]);

  const handleSavePermissions = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingPerm(true);
    try {
      await onSavePermissions(permDraft);
      setPermDirty(false);
    } finally {
      setSavingPerm(false);
    }
  };

  return (
    <div className="h-full overflow-y-auto px-6 py-6 sm:px-10">
      <div className="mx-auto max-w-4xl space-y-6">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h1 className="text-xl font-semibold text-white">
              Mode Développeur
            </h1>
            <p className="mt-1 text-sm text-zinc-400">
              Équipe multi-agents, validation humaine des Pull Requests,
              permissions fines et journal d'audit.
            </p>
          </div>
          <button
            type="button"
            onClick={() => {
              setPermDirty(false);
              void onRefresh();
            }}
            className="inline-flex items-center gap-1.5 rounded-xl border border-zinc-800 bg-zinc-900 px-3.5 py-2 text-xs font-medium text-zinc-200 transition hover:bg-zinc-800"
          >
            <RefreshCw className="h-3.5 w-3.5" />
            Actualiser
          </button>
        </div>

        {/* Team */}
        <section className="rounded-2xl border border-zinc-800 bg-zinc-900/70 p-5 space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 text-sm font-semibold text-white">
              <Users className="h-4 w-4 text-amber-400" />
              <span>Équipe d'agents</span>
            </div>
            <button
              type="button"
              onClick={onStopTeam}
              className="inline-flex items-center gap-1.5 rounded-xl bg-red-600/90 px-3 py-1.5 text-xs font-medium text-white transition hover:bg-red-500"
            >
              <Square className="h-3 w-3 fill-current" />
              Arrêter toute l'équipe
            </button>
          </div>

          {agents.length === 0 ? (
            <p className="text-sm text-zinc-400">
              Aucun agent configuré dans{" "}
              <code className="rounded bg-zinc-800 px-1 py-0.5 text-xs text-zinc-300">
                .tacet/agents/*.json
              </code>
              .
            </p>
          ) : (
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              {agents.map((agent) => (
                <div
                  key={agent.name}
                  className="flex items-center justify-between gap-3 rounded-xl border border-zinc-800 bg-zinc-950/70 p-3.5"
                >
                  <div>
                    <div className="text-sm font-medium text-white">
                      {agent.name}
                      {agent.role && (
                        <span className="ml-2 rounded bg-zinc-800 px-1.5 py-0.5 text-[11px] text-zinc-300">
                          {agent.role}
                        </span>
                      )}
                    </div>
                    <div className="mt-0.5 text-xs text-zinc-400">
                      {agent.driver || "default"}
                      {agent.model ? ` · ${agent.model}` : ""}
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => void onStopAgent(agent.name)}
                    className="rounded-lg border border-zinc-700 bg-zinc-800 px-2.5 py-1 text-xs text-zinc-200 hover:border-red-500/50 hover:text-red-300"
                  >
                    Arrêter
                  </button>
                </div>
              ))}
            </div>
          )}
        </section>

        {/* PR Validation */}
        <section className="rounded-2xl border border-zinc-800 bg-zinc-900/70 p-5 space-y-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-white">
            <GitPullRequest className="h-4 w-4 text-amber-400" />
            <span>Valider et fusionner une Pull Request</span>
          </div>
          <p className="text-xs text-zinc-400">
            Seul votre accord humain déclenche une fusion. L'agent ne fusionne
            jamais seul.
          </p>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              const num = Number.parseInt(prNumber, 10);
              if (Number.isFinite(num) && num > 0) {
                onValidatePr(num);
              }
            }}
            className="flex gap-2"
          >
            <input
              type="number"
              min={1}
              value={prNumber}
              onChange={(e) => setPrNumber(e.target.value)}
              placeholder="Numéro de PR (ex. 271)"
              className="w-56 rounded-xl border border-zinc-800 bg-zinc-950 px-3.5 py-2 text-sm text-zinc-100 placeholder-zinc-500 outline-none focus:border-amber-500/50"
            />
            <button
              type="submit"
              disabled={!prNumber.trim()}
              className="rounded-xl bg-emerald-600 px-4 py-2 text-xs font-semibold text-white transition hover:bg-emerald-500 disabled:opacity-40"
            >
              Valider &amp; fusionner
            </button>
          </form>
        </section>

        {/* Permissions */}
        <section className="rounded-2xl border border-zinc-800 bg-zinc-900/70 p-5 space-y-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-white">
            <Shield className="h-4 w-4 text-amber-400" />
            <span>Permissions d'outils</span>
          </div>
          <form onSubmit={(e) => void handleSavePermissions(e)} className="space-y-3">
            <textarea
              rows={6}
              value={permDraft}
              onChange={(e) => {
                setPermDraft(e.target.value);
                setPermDirty(true);
              }}
              spellCheck={false}
              className="w-full rounded-xl border border-zinc-800 bg-zinc-950 p-3 font-mono text-xs text-zinc-200 outline-none focus:border-amber-500/50"
            />
            <div className="flex justify-end">
              <button
                type="submit"
                disabled={savingPerm}
                className="rounded-xl bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-amber-400 disabled:opacity-40"
              >
                Enregistrer les permissions
              </button>
            </div>
          </form>
        </section>

        {/* Emergency Stop */}
        <section className="rounded-2xl border border-red-500/30 bg-red-500/5 p-5 space-y-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-red-300">
            <AlertOctagon className="h-4 w-4" />
            <span>Arrêt d'urgence persistant</span>
          </div>
          <p className="text-xs text-zinc-400">
            Stoppe immédiatement tous les tours et tâches en cours et bloque
            toute nouvelle exécution jusqu'à réinitialisation manuelle.
          </p>
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              onClick={onEmergencyStop}
              className="rounded-xl bg-red-600 px-4 py-2 text-xs font-semibold text-white transition hover:bg-red-500"
            >
              Activer l'arrêt d'urgence
            </button>
            <button
              type="button"
              onClick={() => void onEmergencyReset()}
              className="rounded-xl border border-zinc-700 bg-zinc-900 px-4 py-2 text-xs font-medium text-zinc-200 transition hover:bg-zinc-800"
            >
              Réinitialiser
            </button>
          </div>
        </section>

        {/* Audit log */}
        <section className="rounded-2xl border border-zinc-800 bg-zinc-900/50 p-5 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 className="text-sm font-semibold text-white">
              Journal d'audit récent
            </h2>
            <div className="flex flex-wrap items-center gap-2">
              <button
                type="button"
                disabled={checkingIntegrity}
                onClick={async () => {
                  setCheckingIntegrity(true);
                  try {
                    await onVerifyAuditIntegrity();
                  } finally {
                    setCheckingIntegrity(false);
                  }
                }}
                className="inline-flex items-center gap-1.5 rounded-xl border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-200 transition hover:bg-zinc-800 disabled:opacity-40"
              >
                <ShieldCheck className="h-3.5 w-3.5 text-emerald-400" />
                {checkingIntegrity ? "Vérification…" : "Vérifier l'intégrité"}
              </button>
              <button
                type="button"
                disabled={exportingAudit}
                onClick={async () => {
                  setExportingAudit(true);
                  try {
                    await onExportAudit();
                  } finally {
                    setExportingAudit(false);
                  }
                }}
                className="inline-flex items-center gap-1.5 rounded-xl border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-amber-500/50 hover:text-amber-300 disabled:opacity-40"
              >
                <Download className="h-3.5 w-3.5" />
                {exportingAudit ? "Export…" : "Exporter JSON"}
              </button>
            </div>
          </div>

          {auditIntegrity && (() => {
            const isValid = auditIntegrity.valid ?? auditIntegrity.ok ?? false;
            const checkedCount =
              auditIntegrity.checked ??
              auditIntegrity.checked_events ??
              auditIntegrity.events_checked ??
              auditIntegrity.total_events ??
              0;
            const badId =
              auditIntegrity.first_bad_id ?? auditIntegrity.first_broken_id;
            const reason =
              auditIntegrity.reason ??
              auditIntegrity.error ??
              auditIntegrity.detail;
            return (
              <div
                className={
                  isValid
                    ? "rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2 text-xs text-emerald-200"
                    : "rounded-xl border border-red-500/30 bg-red-500/10 px-3.5 py-2 text-xs text-red-200"
                }
              >
                {isValid
                  ? `Chaîne d'audit intègre (${checkedCount} événement(s) vérifié(s)).`
                  : `Anomalie détectée dans la chaîne d'audit${badId != null ? ` (événement #${badId})` : ""}${reason ? ` : ${reason}` : "."}`}
              </div>
            );
          })()}

          {auditEvents.length === 0 ? (
            <p className="text-xs text-zinc-500">Aucun événement d'audit.</p>
          ) : (
            <div className="max-h-64 space-y-1.5 overflow-y-auto font-mono text-xs">
              {auditEvents.slice(0, 30).map((ev, idx) => (
                <div
                  key={String(ev.id ?? idx)}
                  className="rounded-lg bg-zinc-950/70 px-3 py-2 text-zinc-300"
                >
                  <span className="text-amber-400">
                    {String(ev.event_type ?? ev.action ?? "event")}
                  </span>{" "}
                  <span className="text-zinc-500">
                    {String(ev.created_at ?? "")}
                  </span>
                </div>
              ))}
            </div>
          )}
        </section>
      </div>
    </div>
  );
}

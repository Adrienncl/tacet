import { useEffect, useState } from "react";
import {
  AlertOctagon,
  Download,
  GitPullRequest,
  RefreshCw,
  ScrollText,
  Shield,
  ShieldCheck,
  Square,
  Users,
} from "lucide-react";
import type { AuditIntegrityView, TeamAgent } from "../types";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  Input,
  PageHeader,
  SectionHeading,
  Textarea,
} from "./ui";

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
    <div className="h-full overflow-y-auto px-5 py-6 sm:px-8 lg:px-10">
      <div className="mx-auto max-w-4xl space-y-6">
        <PageHeader
          title="Mode Développeur"
          description="Équipe multi-agents, validation humaine des Pull Requests, permissions fines, arrêt d'urgence et journal d'audit."
          action={
            <Button
              variant="secondary"
              size="sm"
              onClick={() => {
                setPermDirty(false);
                void onRefresh();
              }}
            >
              <RefreshCw className="h-3.5 w-3.5" />
              Actualiser
            </Button>
          }
        />

        {/* Team */}
        <Card className="space-y-4">
          <SectionHeading
            icon={<Users className="h-4 w-4" />}
            title="Équipe d'agents"
            action={
              <Button variant="danger" size="xs" onClick={onStopTeam}>
                <Square className="h-3 w-3 fill-current" />
                Arrêter toute l'équipe
              </Button>
            }
          />

          {agents.length === 0 ? (
            <EmptyState
              compact
              icon={<Users className="h-4 w-4" />}
              title="Aucun agent configuré"
              description="Ajoutez vos profils d'agents dans .tacet/agents/*.json pour orchestrer plusieurs abonnements."
            />
          ) : (
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              {agents.map((agent) => (
                <div
                  key={agent.name}
                  className="flex items-center justify-between gap-3 rounded-xl border border-border-subtle bg-canvas/75 p-3.5"
                >
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2 text-sm font-medium text-ink">
                      <span className="truncate">{agent.name}</span>
                      {agent.role && <Badge tone="neutral">{agent.role}</Badge>}
                    </div>
                    <div className="mt-1 truncate font-mono text-[11px] text-ink-muted">
                      {agent.driver || "default"}
                      {agent.model ? ` · ${agent.model}` : ""}
                    </div>
                  </div>
                  <Button
                    variant="secondary"
                    size="xs"
                    onClick={() => void onStopAgent(agent.name)}
                    className="hover:border-danger-border hover:bg-danger-soft hover:text-danger"
                  >
                    Arrêter
                  </Button>
                </div>
              ))}
            </div>
          )}
        </Card>

        {/* PR Validation */}
        <Card className="space-y-3.5">
          <SectionHeading
            icon={<GitPullRequest className="h-4 w-4" />}
            title="Valider et fusionner une Pull Request"
            description="Seul votre accord humain déclenche une fusion. L'agent ne fusionne jamais seul."
          />
          <form
            onSubmit={(e) => {
              e.preventDefault();
              const num = Number.parseInt(prNumber, 10);
              if (Number.isFinite(num) && num > 0) {
                onValidatePr(num);
              }
            }}
            className="flex flex-wrap items-center gap-2"
          >
            <Input
              type="number"
              min={1}
              value={prNumber}
              onChange={(e) => setPrNumber(e.target.value)}
              placeholder="Numéro de PR (ex. 271)"
              className="w-56 tabular-nums"
            />
            <Button
              type="submit"
              variant="success"
              size="md"
              disabled={!prNumber.trim()}
            >
              Valider &amp; fusionner
            </Button>
          </form>
        </Card>

        {/* Permissions */}
        <Card className="space-y-3.5">
          <SectionHeading
            icon={<Shield className="h-4 w-4" />}
            title="Permissions d'outils"
            description="Règles allow/deny appliquées par le daemon avant toute exécution d'outil."
            action={
              permDirty ? (
                <Badge tone="warning">Modifications non enregistrées</Badge>
              ) : undefined
            }
          />
          <form
            onSubmit={(e) => void handleSavePermissions(e)}
            className="space-y-3"
          >
            <Textarea
              rows={6}
              value={permDraft}
              onChange={(e) => {
                setPermDraft(e.target.value);
                setPermDirty(true);
              }}
              spellCheck={false}
              className="w-full font-mono text-xs"
            />
            <div className="flex justify-end">
              <Button
                type="submit"
                variant="primary"
                size="sm"
                loading={savingPerm}
              >
                Enregistrer les permissions
              </Button>
            </div>
          </form>
        </Card>

        {/* Emergency Stop */}
        <Card tone="danger" className="space-y-3.5">
          <div className="flex items-center gap-2 text-sm font-semibold text-danger">
            <AlertOctagon className="h-4 w-4" />
            <span>Arrêt d'urgence persistant</span>
          </div>
          <p className="text-xs leading-relaxed text-ink-secondary">
            Stoppe immédiatement tous les tours et tâches en cours et bloque
            toute nouvelle exécution jusqu'à réinitialisation manuelle.
          </p>
          <div className="flex flex-wrap gap-2">
            <Button variant="danger" size="sm" onClick={onEmergencyStop}>
              Activer l'arrêt d'urgence
            </Button>
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void onEmergencyReset()}
            >
              Réinitialiser
            </Button>
          </div>
        </Card>

        {/* Audit log */}
        <Card tone="subtle" className="space-y-4">
          <SectionHeading
            icon={<ScrollText className="h-4 w-4" />}
            title="Journal d'audit récent"
            action={
              <>
                <Button
                  variant="secondary"
                  size="xs"
                  loading={checkingIntegrity}
                  onClick={async () => {
                    setCheckingIntegrity(true);
                    try {
                      await onVerifyAuditIntegrity();
                    } finally {
                      setCheckingIntegrity(false);
                    }
                  }}
                >
                  {!checkingIntegrity && (
                    <ShieldCheck className="h-3.5 w-3.5 text-success" />
                  )}
                  {checkingIntegrity
                    ? "Vérification…"
                    : "Vérifier l'intégrité"}
                </Button>
                <Button
                  variant="secondary"
                  size="xs"
                  loading={exportingAudit}
                  onClick={async () => {
                    setExportingAudit(true);
                    try {
                      await onExportAudit();
                    } finally {
                      setExportingAudit(false);
                    }
                  }}
                >
                  {!exportingAudit && <Download className="h-3.5 w-3.5" />}
                  {exportingAudit ? "Export…" : "Exporter JSON"}
                </Button>
              </>
            }
          />

          {auditIntegrity &&
            (() => {
              const isValid =
                auditIntegrity.valid ?? auditIntegrity.ok ?? false;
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
                      ? "rounded-xl border border-success-border bg-success-soft px-3.5 py-2.5 text-xs text-success"
                      : "rounded-xl border border-danger-border bg-danger-soft px-3.5 py-2.5 text-xs text-danger"
                  }
                >
                  {isValid
                    ? `Chaîne d'audit intègre (${checkedCount} événement(s) vérifié(s)).`
                    : `Anomalie détectée dans la chaîne d'audit${badId != null ? ` (événement #${badId})` : ""}${reason ? ` : ${reason}` : "."}`}
                </div>
              );
            })()}

          {auditEvents.length === 0 ? (
            <p className="text-xs text-ink-muted">Aucun événement d'audit.</p>
          ) : (
            <div className="max-h-64 space-y-1.5 overflow-y-auto pr-1 font-mono text-xs">
              {auditEvents.slice(0, 30).map((ev, idx) => (
                <div
                  key={String(ev.id ?? idx)}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border-subtle bg-canvas/80 px-3 py-2 text-ink-secondary"
                >
                  <span className="text-accent">
                    {String(ev.event_type ?? ev.action ?? "event")}
                  </span>
                  <span className="tabular-nums text-[11px] text-ink-muted">
                    {String(ev.created_at ?? "")}
                  </span>
                </div>
              ))}
            </div>
          )}
        </Card>
      </div>
    </div>
  );
}

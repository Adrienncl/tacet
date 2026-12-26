import { useState } from "react";
import {
  Archive,
  Brain,
  CheckCircle2,
  Cpu,
  FileText,
  Globe,
  Pencil,
  Plug,
  Plus,
  RefreshCw,
  Search,
  Trash2,
} from "lucide-react";
import type {
  ActivateConnectorPayload,
  ArchiveSearchMatch,
  ConnectorBinding,
  ConnectorsView,
  DriverInfo,
  MemoryEntry,
  SessionListItemView,
  SessionSummaryView,
  TeamAgent,
} from "../types";
import { formatLocalDateTime } from "../lib/time";
import {
  driverCardQuotaSummary,
  driverIsAvailable,
  driverKind,
  driverLabel,
  driverStatusLabel,
} from "../lib/drivers";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  Input,
  PageHeader,
  SectionHeading,
  Select,
  Textarea,
} from "./ui";

interface MemoryToolsViewProps {
  entries: MemoryEntry[];
  drivers: DriverInfo[];
  sessions: SessionListItemView[];
  agents: TeamAgent[];
  connectors: ConnectorsView;
  onActivateConnector: (payload: ActivateConnectorPayload) => Promise<void>;
  onRevokeConnector: (id: string) => Promise<void>;
  onCheckConnector: (id: string) => Promise<ConnectorBinding | null>;
  onRefresh: () => Promise<void>;
  onSearch: (query: string, category: string) => Promise<void>;
  onCreateMemory: (
    category: string,
    content: string,
    source: string,
  ) => Promise<void>;
  onUpdateMemory: (
    id: number,
    category: string,
    content: string,
    source: string,
  ) => Promise<void>;
  onDeleteMemory: (id: number) => Promise<void>;
  onSearchArchive: (
    query?: string,
    session?: string,
    limit?: number,
  ) => Promise<ArchiveSearchMatch[]>;
  onFetchSessionSummary: (session: string) => Promise<SessionSummaryView | null>;
}

const CATEGORY_LABELS: Record<string, string> = {
  fact: "Préférence / Fait",
  lesson: "Leçon",
  rule: "Règle",
};

type SectionTab = "all" | "memory" | "tools" | "archive";

export function MemoryToolsView({
  entries,
  drivers,
  sessions,
  agents,
  connectors,
  onActivateConnector,
  onRevokeConnector,
  onCheckConnector,
  onRefresh,
  onSearch,
  onCreateMemory,
  onUpdateMemory,
  onDeleteMemory,
  onSearchArchive,
  onFetchSessionSummary,
}: MemoryToolsViewProps) {
  const [activeTab, setActiveTab] = useState<SectionTab>("all");
  const [query, setQuery] = useState("");
  const [filterCat, setFilterCat] = useState("");
  const [editingId, setEditingId] = useState<number | null>(null);
  const [category, setCategory] = useState("fact");
  const [content, setContent] = useState("");
  const [source, setSource] = useState("utilisateur");
  const [saving, setSaving] = useState(false);

  const [archiveQuery, setArchiveQuery] = useState("");
  const [archiveSession, setArchiveSession] = useState("");
  const [archiveMatches, setArchiveMatches] = useState<ArchiveSearchMatch[]>(
    [],
  );
  const [archiveSearched, setArchiveSearched] = useState(false);
  const [searchingArchive, setSearchingArchive] = useState(false);

  const [summarySessionId, setSummarySessionId] = useState("");
  const [sessionSummary, setSessionSummary] =
    useState<SessionSummaryView | null>(null);
  const [loadingSummary, setLoadingSummary] = useState(false);

  const [connectorWizardOpen, setConnectorWizardOpen] = useState(false);
  const [connectorStep, setConnectorStep] = useState<1 | 2 | 3>(1);
  const [selectedTemplateId, setSelectedTemplateId] = useState("");
  const [connectorName, setConnectorName] = useState("");
  const [connectorAgent, setConnectorAgent] = useState("");
  const [connectorFieldValues, setConnectorFieldValues] = useState<
    Record<string, string>
  >({});
  const [connectorError, setConnectorError] = useState<string | null>(null);
  const [activatingConnector, setActivatingConnector] = useState(false);
  const [revokingConnectorId, setRevokingConnectorId] = useState<string | null>(
    null,
  );
  const [checkingConnectorId, setCheckingConnectorId] = useState<string | null>(
    null,
  );

  const selectedTemplate = connectors.templates.find(
    (template) => template.id === selectedTemplateId,
  );

  const openConnectorWizard = () => {
    setConnectorWizardOpen(true);
    setConnectorStep(1);
    setSelectedTemplateId("");
    setConnectorName("");
    setConnectorAgent(agents[0]?.name ?? "");
    setConnectorFieldValues({});
    setConnectorError(null);
  };

  const chooseConnectorTemplate = (templateId: string) => {
    const template = connectors.templates.find((item) => item.id === templateId);
    if (!template) return;
    const defaults: Record<string, string> = {};
    for (const field of template.fields) {
      defaults[field.key] = field.default_value ?? "";
    }
    setSelectedTemplateId(template.id);
    setConnectorName(template.id);
    setConnectorFieldValues(defaults);
    setConnectorError(null);
    setConnectorStep(2);
  };

  const validateConnectorStepTwo = (): boolean => {
    if (!selectedTemplate) {
      setConnectorError("Choisissez un modèle de connecteur.");
      return false;
    }
    if (!connectorAgent.trim()) {
      setConnectorError("Indiquez l'agent qui recevra ce connecteur.");
      return false;
    }
    if (!connectorName.trim()) {
      setConnectorError("Indiquez un nom pour ce connecteur.");
      return false;
    }
    for (const field of selectedTemplate.fields) {
      if (!field.required) continue;
      if (!(connectorFieldValues[field.key] ?? "").trim()) {
        setConnectorError(`Le champ « ${field.label} » est obligatoire.`);
        return false;
      }
    }
    setConnectorError(null);
    return true;
  };

  const submitConnectorActivation = async () => {
    if (!selectedTemplate || activatingConnector) return;
    if (!validateConnectorStepTwo()) {
      setConnectorStep(2);
      return;
    }
    const config: Record<string, string> = {};
    const credentials: Record<string, string> = {};
    for (const field of selectedTemplate.fields) {
      const value = connectorFieldValues[field.key] ?? "";
      if (field.kind === "secret") {
        if (value.trim()) credentials[field.key] = value.trim();
      } else if (field.kind === "env_secret") {
        for (const rawLine of value.split("\n")) {
          const line = rawLine.trim();
          if (!line) continue;
          const separator = line.indexOf("=");
          if (separator <= 0) {
            setConnectorError(
              "Chaque variable secrète doit être au format KEY=VALUE.",
            );
            setConnectorStep(2);
            return;
          }
          const key = line.slice(0, separator).trim();
          const secret = line.slice(separator + 1).trim();
          if (!key || !secret) {
            setConnectorError(
              "Chaque variable secrète doit être au format KEY=VALUE.",
            );
            setConnectorStep(2);
            return;
          }
          credentials[key] = secret;
        }
      } else if (value.trim()) {
        config[field.key] = value.trim();
      }
    }
    setActivatingConnector(true);
    try {
      await onActivateConnector({
        template: selectedTemplate.id,
        name: connectorName.trim() || selectedTemplate.id,
        agent: connectorAgent.trim(),
        config,
        credentials,
      });
      setConnectorWizardOpen(false);
      setConnectorStep(1);
      setSelectedTemplateId("");
      setConnectorFieldValues({});
    } catch (err) {
      setConnectorError(String(err));
    } finally {
      setActivatingConnector(false);
    }
  };

  const handleRevokeConnector = async (id: string) => {
    if (revokingConnectorId) return;
    setRevokingConnectorId(id);
    try {
      await onRevokeConnector(id);
    } finally {
      setRevokingConnectorId(null);
    }
  };

  const handleCheckConnector = async (id: string) => {
    if (checkingConnectorId) return;
    setCheckingConnectorId(id);
    try {
      await onCheckConnector(id);
    } finally {
      setCheckingConnectorId(null);
    }
  };

  const handleArchiveSearch = async (e: React.FormEvent) => {
    e.preventDefault();
    if (searchingArchive) return;
    setSearchingArchive(true);
    try {
      const hits = await onSearchArchive(
        archiveQuery.trim() || undefined,
        archiveSession.trim() || undefined,
        20,
      );
      setArchiveMatches(hits);
      setArchiveSearched(true);
    } finally {
      setSearchingArchive(false);
    }
  };

  const inspectSummary = async (sessionId: string) => {
    const trimmed = sessionId.trim();
    if (!trimmed || loadingSummary) return;
    setSummarySessionId(trimmed);
    setLoadingSummary(true);
    try {
      const res = await onFetchSessionSummary(trimmed);
      setSessionSummary(res);
    } finally {
      setLoadingSummary(false);
    }
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!content.trim() || saving) return;
    setSaving(true);
    try {
      if (editingId !== null) {
        await onUpdateMemory(
          editingId,
          category,
          content.trim(),
          source.trim() || "utilisateur",
        );
      } else {
        await onCreateMemory(
          category,
          content.trim(),
          source.trim() || "utilisateur",
        );
      }
      setEditingId(null);
      setContent("");
      setSource("utilisateur");
    } finally {
      setSaving(false);
    }
  };

  const startEdit = (entry: MemoryEntry) => {
    setEditingId(entry.id);
    setCategory(entry.category);
    setContent(entry.content);
    setSource(entry.source || "utilisateur");
    if (activeTab !== "all" && activeTab !== "memory") {
      setActiveTab("memory");
    }
  };

  const showTools = activeTab === "all" || activeTab === "tools";
  const showMemory = activeTab === "all" || activeTab === "memory";
  const showArchive = activeTab === "all" || activeTab === "archive";

  return (
    <div className="h-full overflow-y-auto px-5 py-6 sm:px-8 lg:px-10">
      <div className="mx-auto max-w-4xl space-y-7">
        <PageHeader
          title="Mémoire & Outils"
          description="Gérez ce que Tacet retient de vous, vos abonnements IA connectés, vos connecteurs et vos archives."
          action={
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void onRefresh()}
            >
              <RefreshCw className="h-3.5 w-3.5" />
              Actualiser
            </Button>
          }
        />

        {/* Section filter tabs */}
        <div
          role="tablist"
          aria-label="Sections Mémoire et Outils"
          className="inline-flex flex-wrap gap-1 rounded-xl border border-border bg-surface-1 p-1"
        >
          {(
            [
              { id: "all", label: "Vue d'ensemble" },
              { id: "memory", label: `Mémoire (${entries.length})` },
              { id: "tools", label: "Abonnements & Outils" },
              { id: "archive", label: "Archives" },
            ] as const
          ).map((tab) => {
            const active = activeTab === tab.id;
            return (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={active}
                onClick={() => setActiveTab(tab.id)}
                className={
                  active
                    ? "rounded-lg bg-surface-3 px-3 py-1.5 text-xs font-medium text-ink shadow-xs transition-colors"
                    : "rounded-lg px-3 py-1.5 text-xs font-medium text-ink-secondary transition-colors hover:text-ink"
                }
              >
                {tab.label}
              </button>
            );
          })}
        </div>

        {/* Subscriptions / Drivers & Connectors */}
        {showTools && (
          <>
            <section className="space-y-3.5">
              <SectionHeading
                icon={<Cpu className="h-4 w-4" />}
                title="Vos abonnements IA détectés"
                description="Tacet réutilise vos abonnements existants sans clé API supplémentaire."
              />
              {drivers.length === 0 ? (
                <EmptyState
                  compact
                  icon={<Cpu className="h-5 w-5" />}
                  title="Aucun abonnement détecté"
                  description="Connectez le daemon pour afficher vos abonnements disponibles et leurs quotas."
                />
              ) : (
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  {drivers.map((drv, idx) => {
                    const name = driverLabel(drv, idx);
                    const available = driverIsAvailable(drv);
                    const exhausted = drv.quota?.status === "exhausted";
                    const quotaSummary = driverCardQuotaSummary(drv);
                    const statusLabel = driverStatusLabel(drv);
                    const resetsAt = drv.quota?.resets_at;
                    return (
                      <Card key={driverKind(drv, idx)} padding="sm">
                        <div className="flex items-center justify-between gap-2">
                          <div className="min-w-0">
                            <span className="text-sm font-medium text-ink">
                              {name}
                            </span>
                          </div>
                          <Badge
                            tone={
                              exhausted
                                ? "warning"
                                : drv.active
                                  ? "accent"
                                  : available
                                    ? "success"
                                    : "neutral"
                            }
                            dot
                          >
                            {available && !exhausted && (
                              <CheckCircle2 className="h-3 w-3" />
                            )}
                            {statusLabel}
                          </Badge>
                        </div>
                        {quotaSummary && (
                          <p className="mt-2 text-xs leading-relaxed text-ink-secondary">
                            {quotaSummary}
                          </p>
                        )}
                        {resetsAt && (
                          <p className="tabular-nums mt-1 text-[11px] text-ink-muted">
                            Renouvellement : {resetsAt}
                          </p>
                        )}
                      </Card>
                    );
                  })}
                </div>
              )}
            </section>

            <section className="space-y-3.5">
              <SectionHeading
                icon={<Globe className="h-4 w-4" />}
                title="Connecteurs guidés du quotidien"
                description="Activez Email, Calendrier, Fichiers ou un outil personnalisé avec des identifiants isolés par agent et une révocation en un clic."
                action={
                  <Button
                    variant="secondary"
                    size="sm"
                    onClick={openConnectorWizard}
                  >
                    <Plus className="h-3.5 w-3.5" />
                    Nouveau connecteur
                  </Button>
                }
              />

              <Card tone="subtle" className="space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="inline-flex items-center gap-2 text-sm font-medium text-ink">
                    <Plug className="h-4 w-4 text-ink-secondary" />
                    Connecteurs activés par agent
                  </span>
                  <Badge
                    tone={
                      connectors.bindings.some((binding) => binding.status === "active")
                        ? "success"
                        : "neutral"
                    }
                  >
                    {
                      connectors.bindings.filter((binding) => binding.status === "active")
                        .length
                    }{" "}
                    actif(s)
                  </Badge>
                </div>
                {connectors.bindings.length === 0 ? (
                  <EmptyState
                    compact
                    icon={<Plug className="h-5 w-5" />}
                    title="Aucun connecteur activé"
                    description="Choisissez un modèle pour le configurer pas à pas et l'attribuer à un coéquipier."
                  />
                ) : (
                  <div className="space-y-2">
                    {connectors.bindings.map((binding) => {
                      const template = connectors.templates.find(
                        (item) => item.id === binding.template,
                      );
                      const active = binding.status === "active";
                      return (
                        <div
                          key={binding.id}
                          className="flex flex-wrap items-start justify-between gap-3 rounded-xl border border-border-subtle bg-surface-1/80 p-3"
                        >
                          <div className="min-w-0 flex-1 space-y-1.5">
                            <div className="flex flex-wrap items-center gap-2">
                              <span className="text-sm font-medium text-ink">
                                {template?.name ?? binding.template}
                                <span className="ml-1.5 font-mono text-[11px] text-ink-muted">
                                  {binding.name}
                                </span>
                              </span>
                              <Badge tone={active ? "success" : "warning"} dot>
                                {active
                                  ? "Actif"
                                  : binding.status === "invalid"
                                    ? "Configuration invalide"
                                    : "Fichier manquant"}
                              </Badge>
                              <Badge tone="neutral">Agent {binding.agent}</Badge>
                              <Badge tone="neutral">
                                Réseau {binding.network}
                              </Badge>
                            </div>
                            <p className="text-[11px] leading-relaxed text-ink-secondary">
                              Identifiants isolés dans le dossier de cet agent uniquement.
                              {binding.credential_fields.length > 0
                                ? ` Champs secrets configurés : ${binding.credential_fields.join(", ")} (valeurs jamais exposées).`
                                : " Aucun identifiant requis."}
                            </p>
                          </div>
                          <div className="flex shrink-0 items-center gap-1.5">
                            <Button
                              variant="ghost"
                              size="xs"
                              loading={checkingConnectorId === binding.id}
                              onClick={() => void handleCheckConnector(binding.id)}
                            >
                              <RefreshCw className="h-3 w-3" />
                              Vérifier
                            </Button>
                            <Button
                              variant="danger"
                              size="xs"
                              loading={revokingConnectorId === binding.id}
                              onClick={() => void handleRevokeConnector(binding.id)}
                            >
                              <Trash2 className="h-3 w-3" />
                              Révoquer
                            </Button>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </Card>

              {connectorWizardOpen && (
                <Card tone="accent" className="space-y-4">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div>
                      <h3 className="text-sm font-semibold text-ink">
                        Connexion guidée
                      </h3>
                      <p className="text-xs text-ink-secondary">
                        Étape {connectorStep} sur 3
                        {selectedTemplate
                          ? ` · ${selectedTemplate.name}`
                          : " · Choisir un modèle"}
                      </p>
                    </div>
                    <Button
                      variant="ghost"
                      size="xs"
                      onClick={() => setConnectorWizardOpen(false)}
                    >
                      Fermer
                    </Button>
                  </div>

                  {connectorStep === 1 && (
                    <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                      {connectors.templates.length === 0 ? (
                        <p className="text-xs text-ink-muted">
                          Aucun modèle disponible depuis le daemon.
                        </p>
                      ) : (
                        connectors.templates.map((template) => (
                          <button
                            key={template.id}
                            type="button"
                            onClick={() => chooseConnectorTemplate(template.id)}
                            className="rounded-xl border border-border bg-surface-1/90 p-3 text-left transition-colors hover:border-accent-border hover:bg-surface-2"
                          >
                            <div className="flex items-center justify-between gap-2">
                              <span className="text-sm font-medium text-ink">
                                {template.name}
                              </span>
                              <Badge
                                tone={template.requires_credentials ? "warning" : "neutral"}
                              >
                                {template.requires_credentials
                                  ? "Identifiants requis"
                                  : "Sans identifiant"}
                              </Badge>
                            </div>
                            <p className="mt-1.5 text-xs leading-relaxed text-ink-secondary">
                              {template.description}
                            </p>
                            <p className="mt-1.5 text-[11px] text-ink-muted">
                              Réseau : {template.network}
                            </p>
                          </button>
                        ))
                      )}
                    </div>
                  )}

                  {connectorStep === 2 && selectedTemplate && (
                    <div className="space-y-3">
                      <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                        <label className="space-y-1 text-xs text-ink-secondary">
                          <span>Agent cible</span>
                          <Input
                            list="tacet-connector-agent-options"
                            value={connectorAgent}
                            onChange={(e) => setConnectorAgent(e.target.value)}
                            placeholder="ex. inbox-triager"
                          />
                          <datalist id="tacet-connector-agent-options">
                            {agents.map((agent) => (
                              <option key={agent.name} value={agent.name} />
                            ))}
                          </datalist>
                        </label>
                        <label className="space-y-1 text-xs text-ink-secondary">
                          <span>Nom du connecteur</span>
                          <Input
                            value={connectorName}
                            onChange={(e) => setConnectorName(e.target.value)}
                            placeholder={selectedTemplate.id}
                          />
                        </label>
                      </div>
                      {selectedTemplate.fields.map((field) => (
                        <label
                          key={field.key}
                          className="block space-y-1 text-xs text-ink-secondary"
                        >
                          <span>
                            {field.label}
                            {field.required ? " *" : ""}
                          </span>
                          {field.kind === "select" ? (
                            <Select
                              value={connectorFieldValues[field.key] ?? ""}
                              onChange={(e) =>
                                setConnectorFieldValues((prev) => ({
                                  ...prev,
                                  [field.key]: e.target.value,
                                }))
                              }
                            >
                              {(field.options ?? []).map((option) => (
                                <option key={option} value={option}>
                                  {option}
                                </option>
                              ))}
                            </Select>
                          ) : field.kind === "textarea" ||
                            field.kind === "env_secret" ? (
                            <Textarea
                              rows={3}
                              value={connectorFieldValues[field.key] ?? ""}
                              onChange={(e) =>
                                setConnectorFieldValues((prev) => ({
                                  ...prev,
                                  [field.key]: e.target.value,
                                }))
                              }
                              placeholder={field.placeholder ?? ""}
                              autoComplete="off"
                              spellCheck={false}
                            />
                          ) : (
                            <Input
                              type={field.kind === "secret" ? "password" : "text"}
                              value={connectorFieldValues[field.key] ?? ""}
                              onChange={(e) =>
                                setConnectorFieldValues((prev) => ({
                                  ...prev,
                                  [field.key]: e.target.value,
                                }))
                              }
                              placeholder={field.placeholder ?? ""}
                              autoComplete="off"
                              spellCheck={false}
                            />
                          )}
                        </label>
                      ))}
                      {connectorError && (
                        <p className="text-xs text-danger">{connectorError}</p>
                      )}
                      <div className="flex items-center justify-between gap-2">
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => setConnectorStep(1)}
                        >
                          Modèle précédent
                        </Button>
                        <Button
                          variant="primary"
                          size="sm"
                          onClick={() => {
                            if (validateConnectorStepTwo()) setConnectorStep(3);
                          }}
                        >
                          Vérifier avant activation
                        </Button>
                      </div>
                    </div>
                  )}

                  {connectorStep === 3 && selectedTemplate && (
                    <div className="space-y-3">
                      <div className="space-y-1.5 rounded-xl border border-border-subtle bg-surface-1/85 p-3 text-xs text-ink-secondary">
                        <p>
                          <span className="font-medium text-ink">Modèle :</span>{" "}
                          {selectedTemplate.name}
                        </p>
                        <p>
                          <span className="font-medium text-ink">Agent :</span>{" "}
                          {connectorAgent.trim() || "—"}
                        </p>
                        <p>
                          <span className="font-medium text-ink">Nom :</span>{" "}
                          {connectorName.trim() || selectedTemplate.id}
                        </p>
                        <p>
                          <span className="font-medium text-ink">Réseau :</span>{" "}
                          {connectorFieldValues.network ||
                            selectedTemplate.network}
                        </p>
                        <p className="leading-relaxed">
                          Les secrets sont écrits dans un fichier isolé par agent
                          (droits propriétaire uniquement, 0600), jamais dans les
                          réponses API, les événements SSE ou le journal d'audit.
                        </p>
                      </div>
                      {connectorError && (
                        <p className="text-xs text-danger">{connectorError}</p>
                      )}
                      <div className="flex items-center justify-between gap-2">
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => setConnectorStep(2)}
                        >
                          Modifier
                        </Button>
                        <Button
                          variant="primary"
                          size="sm"
                          loading={activatingConnector}
                          onClick={() => void submitConnectorActivation()}
                        >
                          <CheckCircle2 className="h-3.5 w-3.5" />
                          Activer le connecteur
                        </Button>
                      </div>
                    </div>
                  )}
                  {connectorError && connectorStep === 1 && (
                    <p className="text-xs text-danger">{connectorError}</p>
                  )}
                </Card>
              )}
            </section>
          </>
        )}

        {/* Personal Memory */}
        {showMemory && (
          <section className="space-y-4">
            <SectionHeading
              icon={<Brain className="h-4 w-4" />}
              title="Ma Mémoire personnelle"
              description="Préférences, règles et leçons que Tacet garde en tête d'une discussion à l'autre."
            />

            <Card tone={editingId !== null ? "accent" : "default"}>
              <form
                onSubmit={(e) => void handleSave(e)}
                className="space-y-3"
              >
                {editingId !== null && (
                  <div className="flex items-center justify-between text-xs text-accent">
                    <span className="font-medium">
                      Modification de l'entrée #{editingId}
                    </span>
                  </div>
                )}

                <div className="flex flex-wrap items-center gap-2.5">
                  <Select
                    aria-label="Catégorie"
                    value={category}
                    onChange={(e) => setCategory(e.target.value)}
                  >
                    <option value="fact">Préférence / Fait</option>
                    <option value="rule">Règle</option>
                    <option value="lesson">Leçon</option>
                  </Select>
                  <Input
                    type="text"
                    value={source}
                    onChange={(e) => setSource(e.target.value)}
                    placeholder="Origine (ex. préférence perso)"
                    className="min-w-[180px] flex-1 py-1.5 text-xs"
                  />
                </div>

                <Textarea
                  rows={2}
                  value={content}
                  onChange={(e) => setContent(e.target.value)}
                  placeholder="Ex. Réponds toujours en français, de manière concise et directe."
                  className="w-full resize-none"
                />

                <div className="flex items-center justify-end gap-2">
                  {editingId !== null && (
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => {
                        setEditingId(null);
                        setContent("");
                        setSource("utilisateur");
                      }}
                    >
                      Annuler
                    </Button>
                  )}
                  <Button
                    type="submit"
                    variant="primary"
                    size="sm"
                    loading={saving}
                    disabled={!content.trim()}
                  >
                    {!saving && <Plus className="h-3.5 w-3.5" />}
                    {editingId !== null ? "Mettre à jour" : "Mémoriser"}
                  </Button>
                </div>
              </form>
            </Card>

            {/* Filter bar */}
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void onSearch(query, filterCat);
              }}
              className="flex flex-wrap items-center gap-2"
            >
              <div className="relative min-w-[200px] flex-1">
                <Search className="pointer-events-none absolute top-2.5 left-3 h-4 w-4 text-ink-muted" />
                <Input
                  type="text"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="Rechercher dans ma mémoire…"
                  className="w-full pl-9"
                />
              </div>
              <Select
                aria-label="Filtrer par catégorie"
                value={filterCat}
                onChange={(e) => {
                  setFilterCat(e.target.value);
                  void onSearch(query, e.target.value);
                }}
                className="h-[38px]"
              >
                <option value="">Toutes les catégories</option>
                <option value="fact">Préférences / Faits</option>
                <option value="rule">Règles</option>
                <option value="lesson">Leçons</option>
              </Select>
              <Button type="submit" variant="secondary" size="md">
                Filtrer
              </Button>
            </form>

            {/* Entries list */}
            {entries.length === 0 ? (
              <EmptyState
                compact
                icon={<Brain className="h-5 w-5" />}
                title="Aucune information enregistrée"
                description="Ajoutez une préférence ou une règle ci-dessus pour personnaliser le comportement de Tacet."
              />
            ) : (
              <div className="space-y-2">
                {entries.map((entry) => (
                  <div
                    key={entry.id}
                    className="group flex items-start justify-between gap-4 rounded-2xl border border-border bg-surface-2/75 p-4 transition-colors hover:border-border-strong"
                  >
                    <div className="min-w-0 flex-1 space-y-1.5">
                      <div className="flex flex-wrap items-center gap-2 text-xs">
                        <Badge tone="accent">
                          {CATEGORY_LABELS[entry.category] ?? entry.category}
                        </Badge>
                        {entry.source && (
                          <span className="text-[11px] text-ink-muted">
                            {entry.source}
                          </span>
                        )}
                      </div>
                      <p className="whitespace-pre-wrap text-sm leading-relaxed text-ink">
                        {entry.content}
                      </p>
                    </div>
                    <div className="flex shrink-0 items-center gap-1">
                      <Button
                        variant="ghost"
                        size="icon"
                        onClick={() => startEdit(entry)}
                        title="Modifier"
                        aria-label="Modifier l'entrée"
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        variant="ghost"
                        size="icon"
                        onClick={() => void onDeleteMemory(entry.id)}
                        title="Supprimer"
                        aria-label="Supprimer l'entrée"
                        className="hover:bg-danger-soft hover:text-danger"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </section>
        )}

        {/* Archive Search & Session Summary */}
        {showArchive && (
          <section className="space-y-4">
            <SectionHeading
              icon={<Archive className="h-4 w-4" />}
              title="Archives & Résumé de session"
              description="Retrouvez un résultat d'outil archivé hors contexte ou inspectez le résumé déterministe d'une session."
            />

            <Card className="space-y-5">
              <form
                onSubmit={(e) => void handleArchiveSearch(e)}
                className="flex flex-wrap items-center gap-2"
              >
                <div className="relative min-w-[200px] flex-1">
                  <Search className="pointer-events-none absolute top-2.5 left-3 h-4 w-4 text-ink-muted" />
                  <Input
                    type="text"
                    value={archiveQuery}
                    onChange={(e) => setArchiveQuery(e.target.value)}
                    placeholder="Rechercher dans les archives d'outils…"
                    className="w-full pl-9"
                  />
                </div>
                <Input
                  type="text"
                  value={archiveSession}
                  onChange={(e) => setArchiveSession(e.target.value)}
                  list="tacet-archive-sessions"
                  placeholder="Session (optionnel)"
                  className="w-52"
                />
                <datalist id="tacet-archive-sessions">
                  {sessions.map((s) => (
                    <option key={s.id} value={s.id} />
                  ))}
                </datalist>
                <Button
                  type="submit"
                  variant="primary"
                  size="md"
                  loading={searchingArchive}
                >
                  {searchingArchive ? "Recherche…" : "Rechercher"}
                </Button>
              </form>

              {archiveSearched &&
                (archiveMatches.length === 0 ? (
                  <p className="text-xs text-ink-muted">
                    Aucun résultat trouvé dans les archives.
                  </p>
                ) : (
                  <div className="max-h-64 space-y-2 overflow-y-auto pr-1">
                    {archiveMatches.map((hit, idx) => (
                      <div
                        key={`${hit.session_id}-${hit.turn_index}-${idx}`}
                        className="space-y-1.5 rounded-xl border border-border-subtle bg-canvas/80 p-3"
                      >
                        <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="font-mono text-accent">
                              {hit.session_id}
                            </span>
                            <Badge tone="neutral" className="tabular-nums">
                              Tour #{hit.turn_index}
                            </Badge>
                            <span className="tabular-nums text-[11px] text-ink-muted">
                              {formatLocalDateTime(hit.created_at)}
                            </span>
                          </div>
                          <Button
                            variant="secondary"
                            size="xs"
                            onClick={() => void inspectSummary(hit.session_id)}
                          >
                            <FileText className="h-3 w-3" />
                            Résumer
                          </Button>
                        </div>
                        <p className="break-words whitespace-pre-wrap font-mono text-xs leading-relaxed text-ink-secondary">
                          {hit.snippet}
                        </p>
                      </div>
                    ))}
                  </div>
                ))}

              <div className="space-y-3 border-t border-border-subtle pt-4">
                <div className="flex items-center gap-2 text-xs font-semibold text-ink">
                  <FileText className="h-3.5 w-3.5 text-accent" />
                  <span>Résumé déterministe de session</span>
                </div>
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    void inspectSummary(summarySessionId);
                  }}
                  className="flex flex-wrap items-center gap-2"
                >
                  <Input
                    type="text"
                    value={summarySessionId}
                    onChange={(e) => setSummarySessionId(e.target.value)}
                    list="tacet-archive-sessions"
                    placeholder="Identifiant de session à résumer…"
                    className="min-w-[220px] flex-1"
                  />
                  <Button
                    type="submit"
                    variant="secondary"
                    size="md"
                    loading={loadingSummary}
                    disabled={!summarySessionId.trim()}
                  >
                    {loadingSummary ? "Chargement…" : "Inspecter le résumé"}
                  </Button>
                </form>

                {sessionSummary && (
                  <div className="space-y-2.5 rounded-xl border border-border-subtle bg-canvas/85 p-3.5">
                    <div className="flex flex-wrap items-center gap-2 text-[11px] text-ink-secondary">
                      <span className="font-mono text-accent">
                        {sessionSummary.session_id}
                      </span>
                      <span className="tabular-nums">
                        {sessionSummary.message_count ?? 0} message(s) (
                        {sessionSummary.user_messages ?? 0} utilisateur /{" "}
                        {sessionSummary.assistant_messages ?? 0} assistant)
                      </span>
                      {sessionSummary.truncated && (
                        <Badge tone="warning" className="tabular-nums">
                          Tronqué ({sessionSummary.omitted_messages ?? 0} omis)
                        </Badge>
                      )}
                    </div>
                    <pre className="max-h-60 overflow-y-auto break-words whitespace-pre-wrap font-mono text-xs leading-relaxed text-ink">
                      {sessionSummary.text || "(Résumé vide)"}
                    </pre>
                  </div>
                )}
              </div>
            </Card>
          </section>
        )}
      </div>
    </div>
  );
}

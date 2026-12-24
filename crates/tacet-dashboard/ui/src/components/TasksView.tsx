import { useState } from "react";
import {
  CalendarClock,
  CheckCircle2,
  Clock,
  GitBranch,
  History,
  ListChecks,
  Loader2,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  ShieldCheck,
  Trash2,
  X,
  XCircle,
} from "lucide-react";
import type {
  RoutineInput,
  RoutineItem,
  RoutineRunItem,
  RoutineStep,
  RoutineTriggerMode,
  TaskItem,
  TeamAgent,
  TriggerStatusView,
} from "../types";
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

interface TasksViewProps {
  tasks: TaskItem[];
  routines: RoutineItem[];
  triggers: TriggerStatusView | null;
  planning: Record<string, unknown> | null;
  agents: TeamAgent[];
  devMode: boolean;
  onRefresh: () => Promise<void>;
  onPollTriggers: () => Promise<void>;
  onLaunchTask: (
    input: string,
    options: { push: boolean; pr: boolean },
  ) => Promise<void>;
  onSelectTask: (id: string) => Promise<Record<string, unknown> | null>;
  onCreateRoutine: (payload: RoutineInput) => Promise<boolean>;
  onUpdateRoutine: (id: string, payload: RoutineInput) => Promise<boolean>;
  onDeleteRoutine: (id: string) => Promise<void>;
  onRunRoutine: (id: string) => Promise<void>;
  onFetchRoutineRuns: (id: string) => Promise<RoutineRunItem[]>;
}

const EMPTY_STEP: RoutineStep = {
  title: "",
  instruction: "",
  requires_approval: false,
};

function triggerLabel(mode: string, config: string): string {
  switch (mode) {
    case "schedule":
      return `Planifiée · ${config || "cron manquant"}`;
    case "event":
      return `Événement · ${config || "à définir"}`;
    default:
      return "Manuelle";
  }
}

function formatRunTime(value?: number | null): string {
  if (typeof value !== "number" || !Number.isFinite(value)) return "—";
  try {
    return new Date(value * 1000).toLocaleString("fr-FR");
  } catch {
    return String(value);
  }
}

function StatusBadge({ status }: { status?: string }) {
  const s = (status ?? "unknown").toLowerCase();
  if (s.includes("success") || s.includes("done") || s.includes("completed")) {
    return (
      <Badge tone="success">
        <CheckCircle2 className="h-3 w-3" />
        Terminée
      </Badge>
    );
  }
  if (s.includes("await") || s.includes("approval")) {
    return (
      <Badge tone="warning" dot pulse>
        <ShieldCheck className="h-3 w-3" />
        Approbation requise
      </Badge>
    );
  }
  if (s.includes("run") || s.includes("progress") || s.includes("pending")) {
    return (
      <Badge tone="warning" dot pulse>
        <Loader2 className="h-3 w-3 animate-spin" />
        En cours
      </Badge>
    );
  }
  if (
    s.includes("fail") ||
    s.includes("error") ||
    s.includes("cancel") ||
    s.includes("denied")
  ) {
    return (
      <Badge tone="danger">
        <XCircle className="h-3 w-3" />
        {s.includes("denied") ? "Refusée" : "Interrompue"}
      </Badge>
    );
  }
  return (
    <Badge tone="neutral">
      <Clock className="h-3 w-3" />
      {status || "En attente"}
    </Badge>
  );
}

export function TasksView({
  tasks,
  routines,
  triggers,
  planning,
  agents,
  devMode,
  onRefresh,
  onPollTriggers,
  onLaunchTask,
  onSelectTask,
  onCreateRoutine,
  onUpdateRoutine,
  onDeleteRoutine,
  onRunRoutine,
  onFetchRoutineRuns,
}: TasksViewProps) {
  const [input, setInput] = useState("");
  const [push, setPush] = useState(false);
  const [pr, setPr] = useState(false);
  const [launching, setLaunching] = useState(false);
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [selectedDetail, setSelectedDetail] = useState<Record<
    string,
    unknown
  > | null>(null);

  const [builderOpen, setBuilderOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [routineName, setRoutineName] = useState("");
  const [routineDescription, setRoutineDescription] = useState("");
  const [routineSteps, setRoutineSteps] = useState<RoutineStep[]>([
    { ...EMPTY_STEP },
  ]);
  const [triggerMode, setTriggerMode] = useState<RoutineTriggerMode>("manual");
  const [triggerConfig, setTriggerConfig] = useState("");
  const [routineAgent, setRoutineAgent] = useState("");
  const [savingRoutine, setSavingRoutine] = useState(false);
  const [runningRoutineId, setRunningRoutineId] = useState<string | null>(null);
  const [historyRoutineId, setHistoryRoutineId] = useState<string | null>(null);
  const [routineRuns, setRoutineRuns] = useState<
    Record<string, RoutineRunItem[]>
  >({});
  const [loadingHistoryId, setLoadingHistoryId] = useState<string | null>(null);
  const [deleteConfirmId, setDeleteConfirmId] = useState<string | null>(null);
  const [pollingTriggers, setPollingTriggers] = useState(false);

  const schedulesObj = (planning?.schedules as Record<string, unknown>) ?? null;
  const jobs = Array.isArray(schedulesObj?.jobs)
    ? (schedulesObj.jobs as Record<string, unknown>[])
    : [];

  const handleLaunch = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!input.trim() || launching) return;
    setLaunching(true);
    try {
      await onLaunchTask(input.trim(), {
        push: devMode ? push : false,
        pr: devMode ? pr : false,
      });
      setInput("");
    } finally {
      setLaunching(false);
    }
  };

  const handleInspect = async (id: string) => {
    setSelectedTaskId(id);
    const detail = await onSelectTask(id);
    setSelectedDetail(detail);
  };

  const resetBuilder = () => {
    setBuilderOpen(false);
    setEditingId(null);
    setRoutineName("");
    setRoutineDescription("");
    setRoutineSteps([{ ...EMPTY_STEP }]);
    setTriggerMode("manual");
    setTriggerConfig("");
    setRoutineAgent("");
  };

  const openCreateBuilder = () => {
    resetBuilder();
    setBuilderOpen(true);
  };

  const openEditBuilder = (routine: RoutineItem) => {
    setEditingId(routine.id);
    setRoutineName(routine.name);
    setRoutineDescription(routine.description ?? "");
    setRoutineSteps(
      routine.steps && routine.steps.length > 0
        ? routine.steps.map((step) => ({
            title: step.title ?? "",
            instruction: step.instruction ?? "",
            requires_approval: Boolean(step.requires_approval),
          }))
        : [{ ...EMPTY_STEP }],
    );
    const mode = routine.trigger_mode;
    setTriggerMode(
      mode === "schedule" || mode === "event" ? mode : "manual",
    );
    setTriggerConfig(routine.trigger_config ?? "");
    setRoutineAgent(routine.agent ?? "");
    setBuilderOpen(true);
  };

  const updateStep = (index: number, patch: Partial<RoutineStep>) => {
    setRoutineSteps((previous) =>
      previous.map((step, current) =>
        current === index ? { ...step, ...patch } : step,
      ),
    );
  };

  const addStep = () => {
    setRoutineSteps((previous) => [...previous, { ...EMPTY_STEP }]);
  };

  const removeStep = (index: number) => {
    setRoutineSteps((previous) =>
      previous.length <= 1
        ? previous
        : previous.filter((_, current) => current !== index),
    );
  };

  const canSaveRoutine =
    routineName.trim().length > 0 &&
    routineSteps.length > 0 &&
    routineSteps.every((step) => step.instruction.trim().length > 0) &&
    (triggerMode === "manual" ||
      (triggerMode === "schedule" && triggerConfig.trim().length > 0) ||
      (triggerMode === "event" && triggerConfig.trim().length > 0));

  const handleSaveRoutine = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!canSaveRoutine || savingRoutine) return;
    setSavingRoutine(true);
    const payload: RoutineInput = {
      name: routineName.trim(),
      description: routineDescription.trim(),
      steps: routineSteps.map((step) => ({
        title: step.title.trim(),
        instruction: step.instruction.trim(),
        requires_approval: Boolean(step.requires_approval),
      })),
      trigger_mode: triggerMode,
      trigger_config: triggerMode === "manual" ? "" : triggerConfig.trim(),
      ...(routineAgent.trim() ? { agent: routineAgent.trim() } : {}),
    };
    try {
      const saved = editingId
        ? await onUpdateRoutine(editingId, payload)
        : await onCreateRoutine(payload);
      if (saved) {
        resetBuilder();
      }
    } finally {
      setSavingRoutine(false);
    }
  };

  const loadRoutineRuns = async (id: string) => {
    setLoadingHistoryId(id);
    try {
      const runs = await onFetchRoutineRuns(id);
      setRoutineRuns((previous) => ({ ...previous, [id]: runs }));
    } finally {
      setLoadingHistoryId(null);
    }
  };

  const handleRunRoutine = async (id: string) => {
    if (runningRoutineId) return;
    setRunningRoutineId(id);
    try {
      await onRunRoutine(id);
      setHistoryRoutineId(id);
      await loadRoutineRuns(id);
    } finally {
      setRunningRoutineId(null);
    }
  };

  const handleToggleHistory = async (id: string) => {
    if (historyRoutineId === id) {
      setHistoryRoutineId(null);
      return;
    }
    setHistoryRoutineId(id);
    await loadRoutineRuns(id);
  };

  const handleDeleteRoutine = async (id: string) => {
    if (deleteConfirmId !== id) {
      setDeleteConfirmId(id);
      return;
    }
    setDeleteConfirmId(null);
    await onDeleteRoutine(id);
    if (historyRoutineId === id) {
      setHistoryRoutineId(null);
    }
    if (editingId === id) {
      resetBuilder();
    }
  };

  return (
    <div className="h-full overflow-y-auto px-5 py-6 sm:px-8 lg:px-10">
      <div className="mx-auto max-w-4xl space-y-7">
        <PageHeader
          title="Tâches & Routines"
          description="Confiez une mission en arrière-plan, créez vos routines guidées et suivez leurs validations humaines."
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

        {/* Quick task launcher */}
        <Card>
          <form onSubmit={(e) => void handleLaunch(e)} className="space-y-3.5">
            <div>
              <label
                htmlFor="new-task-input"
                className="block text-sm font-medium text-ink"
              >
                Nouvelle mission en arrière-plan
              </label>
              <p className="mt-0.5 text-xs text-ink-muted">
                {devMode
                  ? "Indiquez un numéro d'issue ou une consigne technique pour le dépôt."
                  : "Décrivez le résultat attendu : Tacet travaille en autonomie puis vous rend compte."}
              </p>
            </div>

            <Textarea
              id="new-task-input"
              rows={2}
              value={input}
              onChange={(e) => setInput(e.target.value)}
              placeholder={
                devMode
                  ? "Ex. #42 ou une instruction complète pour votre dépôt…"
                  : "Ex. Prépare une synthèse structurée des points clés du projet…"
              }
              className="w-full resize-none"
            />

            <div className="flex flex-wrap items-center justify-between gap-3 pt-0.5">
              <div className="flex flex-wrap items-center gap-4">
                {devMode && (
                  <>
                    <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-ink-secondary hover:text-ink">
                      <input
                        type="checkbox"
                        checked={push}
                        onChange={(e) => setPush(e.target.checked)}
                        className="rounded border-border bg-canvas accent-accent"
                      />
                      Pousser la branche Git
                    </label>
                    <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-ink-secondary hover:text-ink">
                      <input
                        type="checkbox"
                        checked={pr}
                        onChange={(e) => setPr(e.target.checked)}
                        className="rounded border-border bg-canvas accent-accent"
                      />
                      Ouvrir une Pull Request
                    </label>
                  </>
                )}
              </div>
              <Button
                type="submit"
                variant="primary"
                size="sm"
                loading={launching}
                disabled={!input.trim()}
              >
                {!launching && <Play className="h-3.5 w-3.5 fill-current" />}
                Lancer la mission
              </Button>
            </div>
          </form>
        </Card>

        {/* Guided routines */}
        <section className="space-y-3.5">
          <SectionHeading
            icon={<ShieldCheck className="h-4 w-4" />}
            title="Routines guidées"
            description="Décrivez un workflow réutilisable une seule fois : à chaque étape sensible, votre validation est requise avant toute action."
            action={
              <Button
                variant="primary"
                size="sm"
                onClick={openCreateBuilder}
              >
                <Plus className="h-3.5 w-3.5" />
                Créer une routine
              </Button>
            }
          />

          {builderOpen && (
            <Card tone="accent" className="space-y-4">
              <form onSubmit={(e) => void handleSaveRoutine(e)} className="space-y-4">
                <div className="flex items-center justify-between gap-2">
                  <h3 className="text-sm font-semibold text-ink">
                    {editingId
                      ? "Modifier la routine guidée"
                      : "Nouvelle routine guidée"}
                  </h3>
                  <Button variant="ghost" size="xs" onClick={resetBuilder}>
                    <X className="h-3.5 w-3.5" />
                    Fermer
                  </Button>
                </div>

                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <div className="space-y-1.5">
                    <label
                      htmlFor="routine-name-input"
                      className="block text-xs font-medium text-ink"
                    >
                      Nom de la routine
                    </label>
                    <Input
                      id="routine-name-input"
                      type="text"
                      value={routineName}
                      onChange={(e) => setRoutineName(e.target.value)}
                      placeholder="Ex. Briefing du matin"
                      className="w-full"
                    />
                  </div>
                  <div className="space-y-1.5">
                    <label
                      htmlFor="routine-agent-select"
                      className="block text-xs font-medium text-ink"
                    >
                      Coéquipier cible
                    </label>
                    <Select
                      id="routine-agent-select"
                      value={routineAgent}
                      onChange={(e) => setRoutineAgent(e.target.value)}
                      className="w-full"
                    >
                      <option value="">Assistant par défaut</option>
                      {agents.map((agent) => (
                        <option key={agent.name} value={agent.name}>
                          {agent.name}
                          {agent.model ? ` (${agent.model})` : ""}
                        </option>
                      ))}
                      {routineAgent &&
                        !agents.some((agent) => agent.name === routineAgent) && (
                          <option value={routineAgent}>{routineAgent}</option>
                        )}
                    </Select>
                  </div>
                </div>

                <div className="space-y-1.5">
                  <label
                    htmlFor="routine-description-input"
                    className="block text-xs font-medium text-ink"
                  >
                    Description
                  </label>
                  <Textarea
                    id="routine-description-input"
                    rows={2}
                    value={routineDescription}
                    onChange={(e) => setRoutineDescription(e.target.value)}
                    placeholder="Expliquez à quoi sert cette routine et quand la lancer…"
                    className="w-full resize-none"
                  />
                </div>

                <div className="space-y-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs font-semibold uppercase tracking-wider text-ink-muted">
                      Étapes ordonnées ({routineSteps.length})
                    </span>
                    <Button variant="secondary" size="xs" onClick={addStep}>
                      <Plus className="h-3.5 w-3.5" />
                      Ajouter une étape
                    </Button>
                  </div>
                  {routineSteps.map((step, index) => (
                    <div
                      key={index}
                      className="space-y-2.5 rounded-xl border border-border bg-surface-1/80 p-3.5"
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-xs font-medium text-ink">
                          Étape {index + 1}
                        </span>
                        <Button
                          variant="ghost"
                          size="xs"
                          onClick={() => removeStep(index)}
                          disabled={routineSteps.length <= 1}
                          aria-label={`Supprimer l'étape ${index + 1}`}
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                          Retirer
                        </Button>
                      </div>
                      <Input
                        type="text"
                        value={step.title}
                        onChange={(e) =>
                          updateStep(index, { title: e.target.value })
                        }
                        placeholder="Titre court (optionnel)"
                        className="w-full py-1.5 text-xs"
                        aria-label={`Titre de l'étape ${index + 1}`}
                      />
                      <Textarea
                        rows={2}
                        value={step.instruction}
                        onChange={(e) =>
                          updateStep(index, { instruction: e.target.value })
                        }
                        placeholder="Décrivez précisément ce que l'assistant doit faire pour cette étape…"
                        className="w-full resize-none text-xs"
                        aria-label={`Instruction de l'étape ${index + 1}`}
                      />
                      <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-ink-secondary hover:text-ink">
                        <input
                          type="checkbox"
                          checked={step.requires_approval}
                          onChange={(e) =>
                            updateStep(index, {
                              requires_approval: e.target.checked,
                            })
                          }
                          className="rounded border-border bg-canvas accent-accent"
                        />
                        Point d'arrêt : demander ma validation humaine avant cette étape
                      </label>
                    </div>
                  ))}
                </div>

                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <div className="space-y-1.5">
                    <label
                      htmlFor="routine-trigger-select"
                      className="block text-xs font-medium text-ink"
                    >
                      Déclencheur
                    </label>
                    <Select
                      id="routine-trigger-select"
                      value={triggerMode}
                      onChange={(e) =>
                        setTriggerMode(e.target.value as RoutineTriggerMode)
                      }
                      className="w-full"
                    >
                      <option value="manual">Lancement manuel</option>
                      <option value="schedule">Planification (cron UTC)</option>
                      <option value="event">Événement</option>
                    </Select>
                  </div>
                  {triggerMode !== "manual" && (
                    <div className="space-y-1.5">
                      <label
                        htmlFor="routine-trigger-config-input"
                        className="block text-xs font-medium text-ink"
                      >
                        {triggerMode === "schedule"
                          ? "Expression cron (5 champs, UTC)"
                          : "Nom de l'événement"}
                      </label>
                      <Input
                        id="routine-trigger-config-input"
                        type="text"
                        value={triggerConfig}
                        onChange={(e) => setTriggerConfig(e.target.value)}
                        placeholder={
                          triggerMode === "schedule"
                            ? "0 9 * * 1-5"
                            : "ex. issue.ready"
                        }
                        className="w-full font-mono text-xs"
                      />
                    </div>
                  )}
                </div>

                <div className="flex flex-wrap items-center justify-between gap-3 pt-1">
                  <p className="max-w-md text-[11px] leading-relaxed text-ink-muted">
                    Chaque étape marquée comme point d'arrêt passe par la file
                    d'approbations du daemon : sans accord humain, elle est
                    refusée par défaut à l'expiration.
                  </p>
                  <div className="flex items-center gap-2">
                    <Button variant="secondary" size="sm" onClick={resetBuilder}>
                      Annuler
                    </Button>
                    <Button
                      type="submit"
                      variant="primary"
                      size="sm"
                      loading={savingRoutine}
                      disabled={!canSaveRoutine}
                    >
                      {editingId
                        ? "Enregistrer les modifications"
                        : "Enregistrer la routine"}
                    </Button>
                  </div>
                </div>
              </form>
            </Card>
          )}

          {routines.length === 0 ? (
            <EmptyState
              compact
              icon={<ShieldCheck className="h-5 w-5" />}
              title="Aucune routine guidée enregistrée"
              description="Créez une routine étape par étape pour répéter un workflow quotidien avec validation humaine sur les actions sensibles."
            />
          ) : (
            <div className="space-y-3">
              {routines.map((routine) => {
                const approvalCount = (routine.steps ?? []).filter(
                  (step) => step.requires_approval,
                ).length;
                const isHistoryOpen = historyRoutineId === routine.id;
                const runs = routineRuns[routine.id] ?? [];
                const loadingRuns = loadingHistoryId === routine.id;
                const confirmingDelete = deleteConfirmId === routine.id;
                return (
                  <Card
                    key={routine.id}
                    padding="sm"
                    tone={editingId === routine.id ? "accent" : "default"}
                    className="space-y-3"
                  >
                    <div className="flex flex-wrap items-start justify-between gap-3">
                      <div className="min-w-0 flex-1 space-y-1.5">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="text-sm font-semibold text-ink">
                            {routine.name}
                          </span>
                          <Badge tone="neutral">
                            <CalendarClock className="h-3 w-3" />
                            {triggerLabel(
                              routine.trigger_mode,
                              routine.trigger_config,
                            )}
                          </Badge>
                          {routine.agent && (
                            <Badge tone="accent">{routine.agent}</Badge>
                          )}
                        </div>
                        {routine.description && (
                          <p className="text-xs leading-relaxed text-ink-secondary">
                            {routine.description}
                          </p>
                        )}
                        <div className="flex flex-wrap items-center gap-3 text-[11px] text-ink-muted">
                          <span>{(routine.steps ?? []).length} étape(s)</span>
                          <span className="inline-flex items-center gap-1">
                            <ShieldCheck className="h-3 w-3 text-accent" />
                            {approvalCount} point(s) de validation
                          </span>
                        </div>
                      </div>
                      <div className="flex flex-wrap items-center gap-1.5">
                        <Button
                          variant="primary"
                          size="xs"
                          loading={runningRoutineId === routine.id}
                          disabled={Boolean(runningRoutineId)}
                          onClick={() => void handleRunRoutine(routine.id)}
                        >
                          {runningRoutineId !== routine.id && (
                            <Play className="h-3 w-3 fill-current" />
                          )}
                          Lancer
                        </Button>
                        <Button
                          variant="secondary"
                          size="xs"
                          onClick={() => void handleToggleHistory(routine.id)}
                        >
                          <History className="h-3.5 w-3.5" />
                          {isHistoryOpen ? "Masquer" : "Historique"}
                        </Button>
                        <Button
                          variant="ghost"
                          size="xs"
                          onClick={() => openEditBuilder(routine)}
                        >
                          <Pencil className="h-3.5 w-3.5" />
                          Modifier
                        </Button>
                        <Button
                          variant={confirmingDelete ? "danger" : "ghost"}
                          size="xs"
                          onClick={() => void handleDeleteRoutine(routine.id)}
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                          {confirmingDelete ? "Confirmer" : "Supprimer"}
                        </Button>
                      </div>
                    </div>

                    {isHistoryOpen && (
                      <div className="space-y-2.5 border-t border-border-subtle pt-3">
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-xs font-medium text-ink">
                            Historique d'exécution
                          </span>
                          <Button
                            variant="ghost"
                            size="xs"
                            loading={loadingRuns}
                            onClick={() => void loadRoutineRuns(routine.id)}
                          >
                            <RefreshCw className="h-3 w-3" />
                            Actualiser
                          </Button>
                        </div>
                        {loadingRuns && runs.length === 0 ? (
                          <p className="text-xs text-ink-muted">
                            Chargement de l'historique…
                          </p>
                        ) : runs.length === 0 ? (
                          <p className="text-xs text-ink-muted">
                            Aucune exécution pour le moment. Lancez la routine
                            pour suivre son avancement ici.
                          </p>
                        ) : (
                          <div className="space-y-2">
                            {runs.map((run) => {
                              const runSteps = run.steps ?? [];
                              const awaiting =
                                run.status === "awaiting_approval" ||
                                runSteps.some(
                                  (step) => step.status === "awaiting_approval",
                                );
                              return (
                                <div
                                  key={run.id}
                                  className="space-y-2 rounded-xl border border-border-subtle bg-canvas/80 p-3"
                                >
                                  <div className="flex flex-wrap items-center justify-between gap-2">
                                    <div className="flex flex-wrap items-center gap-2 text-[11px] text-ink-muted">
                                      <span className="font-mono">{run.id}</span>
                                      <span>
                                        Étape {run.current_step}/
                                        {runSteps.length ||
                                          (routine.steps ?? []).length}
                                      </span>
                                      <span>
                                        {formatRunTime(
                                          run.started_at ?? run.created_at,
                                        )}
                                      </span>
                                    </div>
                                    <StatusBadge status={run.status} />
                                  </div>
                                  {awaiting && (
                                    <p className="rounded-lg border border-warning-border bg-warning-soft px-2.5 py-1.5 text-[11px] text-warning">
                                      En attente de votre validation : ouvrez le
                                      bandeau d'approbations dans Chat pour
                                      approuver ou refuser l'étape.
                                    </p>
                                  )}
                                  {run.error && (
                                    <p className="text-[11px] text-danger">
                                      {run.error_code
                                        ? `${run.error_code} — `
                                        : ""}
                                      {run.error}
                                    </p>
                                  )}
                                  {runSteps.length > 0 && (
                                    <ol className="space-y-1.5">
                                      {runSteps.map((step, index) => (
                                        <li
                                          key={`${run.id}-${step.index ?? index}`}
                                          className="flex flex-wrap items-start justify-between gap-2 rounded-lg border border-border-subtle bg-surface-1/70 px-2.5 py-1.5 text-[11px]"
                                        >
                                          <div className="min-w-0 flex-1 space-y-0.5">
                                            <div className="flex flex-wrap items-center gap-1.5 text-ink-secondary">
                                              <span className="font-medium text-ink">
                                                {step.index ?? index + 1}.{" "}
                                                {step.title ||
                                                  "Étape sans titre"}
                                              </span>
                                              {step.requires_approval && (
                                                <ShieldCheck className="h-3 w-3 text-accent" />
                                              )}
                                            </div>
                                            {step.answer && (
                                              <p className="whitespace-pre-wrap text-ink-secondary">
                                                {step.answer}
                                              </p>
                                            )}
                                            {step.error && (
                                              <p className="text-danger">
                                                {step.error}
                                              </p>
                                            )}
                                          </div>
                                          <StatusBadge status={step.status} />
                                        </li>
                                      ))}
                                    </ol>
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        )}
                      </div>
                    )}
                  </Card>
                );
              })}
            </div>
          )}
        </section>

        {/* Scheduled routines from planning */}
        <section className="space-y-3.5">
          <SectionHeading
            icon={<CalendarClock className="h-4 w-4" />}
            title="Routines automatiques"
            action={
              jobs.length > 0 ? (
                <Badge tone="neutral" className="tabular-nums">
                  {jobs.length} configurée{jobs.length > 1 ? "s" : ""}
                </Badge>
              ) : undefined
            }
          />
          {jobs.length === 0 ? (
            <EmptyState
              compact
              icon={<CalendarClock className="h-5 w-5" />}
              title="Aucune routine planifiée"
              description="Vous pourrez programmer ici vos briefings du matin, rappels récurrents ou veilles automatiques."
            />
          ) : (
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              {jobs.map((job, idx) => {
                const enabled = job.enabled !== false;
                return (
                  <Card key={String(job.id ?? idx)} padding="sm">
                    <div className="flex items-start justify-between gap-2">
                      <span className="text-sm font-medium text-ink">
                        {String(job.name ?? job.id ?? "Routine")}
                      </span>
                      <Badge tone={enabled ? "success" : "neutral"} dot>
                        {enabled ? "Active" : "En pause"}
                      </Badge>
                    </div>
                    <div className="mt-2 flex items-center gap-2 text-xs text-ink-secondary">
                      <span>Fréquence</span>
                      <code className="rounded-md border border-border-subtle bg-canvas px-1.5 py-0.5 font-mono text-[11px] text-ink">
                        {String(job.cron ?? job.schedule ?? "Planifiée")}
                      </code>
                    </div>
                  </Card>
                );
              })}
            </div>
          )}
        </section>

        {/* Recent tasks */}
        <section className="space-y-3.5">
          <SectionHeading
            icon={<ListChecks className="h-4 w-4" />}
            title="Missions récentes"
            action={
              tasks.length > 0 ? (
                <Badge tone="neutral" className="tabular-nums">
                  {tasks.length}
                </Badge>
              ) : undefined
            }
          />
          {tasks.length === 0 ? (
            <EmptyState
              compact
              icon={<ListChecks className="h-5 w-5" />}
              title="Aucune mission lancée"
              description="Vos missions en arrière-plan apparaîtront ici avec leur statut et leur rapport d'exécution."
            />
          ) : (
            <div className="space-y-2">
              {tasks.map((task) => {
                const selected = selectedTaskId === task.id && selectedDetail;
                return (
                  <button
                    key={task.id}
                    type="button"
                    onClick={() => void handleInspect(task.id)}
                    className={`flex w-full items-center justify-between gap-4 rounded-2xl border px-4 py-3.5 text-left transition-colors ${
                      selected
                        ? "border-accent-border bg-surface-3/80"
                        : "border-border bg-surface-2/75 hover:border-border-strong hover:bg-surface-2"
                    }`}
                  >
                    <div className="min-w-0 flex-1">
                      <div className="truncate text-sm font-medium text-ink">
                        {task.title || task.input || task.id}
                      </div>
                      <div className="mt-1 flex flex-wrap items-center gap-2 text-xs text-ink-muted">
                        <span className="font-mono text-[11px]">{task.id}</span>
                        {task.agent && (
                          <span className="rounded-md bg-surface-3 px-1.5 py-0.5 text-[11px] text-ink-secondary">
                            {task.agent}
                          </span>
                        )}
                        {task.branch && devMode && (
                          <span className="inline-flex items-center gap-1 font-mono text-[11px] text-ink-secondary">
                            <GitBranch className="h-3 w-3" />
                            {task.branch}
                          </span>
                        )}
                      </div>
                    </div>
                    <StatusBadge status={task.status} />
                  </button>
                );
              })}
            </div>
          )}
        </section>

        {/* Multi-source triggers status */}
        <section className="space-y-3.5">
          <SectionHeading
            icon={<Clock className="h-4 w-4" />}
            title="Déclencheurs multi-sources"
            description="Surveillance locale et polling borné (fichiers locaux, web, GitHub, e-mail, calendrier)."
            action={
              <Button
                variant="secondary"
                size="sm"
                disabled={pollingTriggers}
                onClick={async () => {
                  setPollingTriggers(true);
                  try {
                    await onPollTriggers();
                  } finally {
                    setPollingTriggers(false);
                  }
                }}
              >
                {pollingTriggers ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <RefreshCw className="h-3.5 w-3.5" />
                )}
                Vérifier maintenant
              </Button>
            }
          />
          {triggers ? (
            <Card tone="subtle" className="space-y-3">
              <div className="flex flex-wrap items-center gap-2 text-xs text-ink-secondary">
                <Badge tone="neutral">File : {triggers.queue_len}</Badge>
                <Badge tone="neutral">Vus : {triggers.seen_count}</Badge>
                <Badge tone="neutral">Observés : {triggers.observed_count}</Badge>
                {triggers.dropped_overflow > 0 && (
                  <Badge tone="warning">
                    Débordements : {triggers.dropped_overflow}
                  </Badge>
                )}
              </div>
              <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
                {(triggers.sources ?? []).map((src) => (
                  <div
                    key={src.source}
                    className="flex items-center justify-between gap-2 rounded-xl border border-border-subtle bg-surface-2/70 px-3 py-2 text-xs"
                  >
                    <div className="min-w-0">
                      <div className="truncate font-medium text-ink">
                        {src.label}
                      </div>
                      <div className="text-[11px] text-ink-muted">
                        {src.rules} règle(s)
                        {src.observed > 0 ? ` · ${src.observed} observé(s)` : ""}
                      </div>
                    </div>
                    <Badge tone={src.configured ? "success" : "neutral"} dot>
                      {src.configured ? "Actif" : "Inactif"}
                    </Badge>
                  </div>
                ))}
              </div>
            </Card>
          ) : (
            <EmptyState
              compact
              icon={<Clock className="h-5 w-5" />}
              title="Aucun statut de déclencheur"
              description="Cliquez sur « Vérifier maintenant » pour interroger les sources configurées."
            />
          )}
        </section>

        {/* Task detail inspector */}
        {selectedDetail && (
          <Card tone="subtle">
            <div className="flex items-center justify-between gap-2 border-b border-border-subtle pb-3">
              <div className="flex items-center gap-2">
                <h3 className="text-sm font-semibold text-ink">
                  Détail de la mission
                </h3>
                {selectedTaskId && (
                  <span className="font-mono text-xs text-ink-muted">
                    {selectedTaskId}
                  </span>
                )}
              </div>
              <Button
                variant="ghost"
                size="xs"
                onClick={() => {
                  setSelectedDetail(null);
                  setSelectedTaskId(null);
                }}
              >
                <X className="h-3.5 w-3.5" />
                Fermer
              </Button>
            </div>
            <pre className="mt-3 max-h-72 overflow-auto rounded-xl border border-border-subtle bg-canvas p-3.5 font-mono text-xs leading-relaxed text-ink-secondary">
              {JSON.stringify(selectedDetail, null, 2)}
            </pre>
          </Card>
        )}
      </div>
    </div>
  );
}

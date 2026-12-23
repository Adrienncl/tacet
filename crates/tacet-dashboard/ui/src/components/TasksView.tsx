import { useState } from "react";
import {
  CalendarClock,
  CheckCircle2,
  Clock,
  GitBranch,
  ListChecks,
  Loader2,
  Play,
  RefreshCw,
  X,
  XCircle,
} from "lucide-react";
import type { TaskItem } from "../types";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  PageHeader,
  SectionHeading,
  Textarea,
} from "./ui";

interface TasksViewProps {
  tasks: TaskItem[];
  planning: Record<string, unknown> | null;
  devMode: boolean;
  onRefresh: () => Promise<void>;
  onLaunchTask: (
    input: string,
    options: { push: boolean; pr: boolean },
  ) => Promise<void>;
  onSelectTask: (id: string) => Promise<Record<string, unknown> | null>;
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
  if (s.includes("run") || s.includes("progress") || s.includes("pending")) {
    return (
      <Badge tone="warning" dot pulse>
        <Loader2 className="h-3 w-3 animate-spin" />
        En cours
      </Badge>
    );
  }
  if (s.includes("fail") || s.includes("error") || s.includes("cancel")) {
    return (
      <Badge tone="danger">
        <XCircle className="h-3 w-3" />
        Interrompue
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
  planning,
  devMode,
  onRefresh,
  onLaunchTask,
  onSelectTask,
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

  return (
    <div className="h-full overflow-y-auto px-5 py-6 sm:px-8 lg:px-10">
      <div className="mx-auto max-w-4xl space-y-7">
        <PageHeader
          title="Tâches & Routines"
          description="Confiez une mission en arrière-plan à votre assistant ou suivez vos routines automatiques."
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

        {/* Routines */}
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

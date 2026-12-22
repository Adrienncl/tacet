import { useState } from "react";
import {
  CalendarClock,
  CheckCircle2,
  Clock,
  Loader2,
  Play,
  RefreshCw,
  XCircle,
} from "lucide-react";
import type { TaskItem } from "../types";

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
      <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2.5 py-0.5 text-xs font-medium text-emerald-300">
        <CheckCircle2 className="h-3 w-3" /> Terminée
      </span>
    );
  }
  if (s.includes("run") || s.includes("progress") || s.includes("pending")) {
    return (
      <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2.5 py-0.5 text-xs font-medium text-amber-300">
        <Loader2 className="h-3 w-3 animate-spin" /> En cours
      </span>
    );
  }
  if (s.includes("fail") || s.includes("error") || s.includes("cancel")) {
    return (
      <span className="inline-flex items-center gap-1 rounded-full bg-red-500/15 px-2.5 py-0.5 text-xs font-medium text-red-300">
        <XCircle className="h-3 w-3" /> Interrompue
      </span>
    );
  }
  return (
    <span className="inline-flex items-center gap-1 rounded-full bg-zinc-800 px-2.5 py-0.5 text-xs font-medium text-zinc-300">
      <Clock className="h-3 w-3" /> {status || "En attente"}
    </span>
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
    const detail = await onSelectTask(id);
    setSelectedDetail(detail);
  };

  return (
    <div className="h-full overflow-y-auto px-6 py-6 sm:px-10">
      <div className="mx-auto max-w-4xl space-y-6">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h1 className="text-xl font-semibold text-white">
              Tâches &amp; Routines
            </h1>
            <p className="mt-1 text-sm text-zinc-400">
              Confiez une mission en arrière-plan à votre assistant ou consultez
              vos routines automatiques.
            </p>
          </div>
          <button
            type="button"
            onClick={() => void onRefresh()}
            className="inline-flex items-center gap-1.5 rounded-xl border border-zinc-800 bg-zinc-900 px-3.5 py-2 text-xs font-medium text-zinc-200 transition hover:bg-zinc-800"
          >
            <RefreshCw className="h-3.5 w-3.5" />
            Actualiser
          </button>
        </div>

        {/* Launch a background task */}
        <form
          onSubmit={(e) => void handleLaunch(e)}
          className="rounded-2xl border border-zinc-800 bg-zinc-900/70 p-5"
        >
          <label
            htmlFor="new-task-input"
            className="block text-sm font-medium text-zinc-200"
          >
            Nouvelle mission en arrière-plan
          </label>
          <textarea
            id="new-task-input"
            rows={2}
            value={input}
            onChange={(e) => setInput(e.target.value)}
            placeholder={
              devMode
                ? "Ex. #42 ou une instruction complète pour votre dépôt…"
                : "Ex. Prépare une synthèse structurée des points clés du projet…"
            }
            className="mt-2 w-full resize-none rounded-xl border border-zinc-800 bg-zinc-950 px-3.5 py-2.5 text-sm text-zinc-100 placeholder-zinc-500 outline-none focus:border-amber-500/50"
          />

          <div className="mt-3 flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-wrap items-center gap-4">
              {devMode && (
                <>
                  <label className="inline-flex items-center gap-2 text-xs text-zinc-300">
                    <input
                      type="checkbox"
                      checked={push}
                      onChange={(e) => setPush(e.target.checked)}
                      className="rounded border-zinc-700 bg-zinc-950 accent-amber-500"
                    />
                    Pousser la branche Git
                  </label>
                  <label className="inline-flex items-center gap-2 text-xs text-zinc-300">
                    <input
                      type="checkbox"
                      checked={pr}
                      onChange={(e) => setPr(e.target.checked)}
                      className="rounded border-zinc-700 bg-zinc-950 accent-amber-500"
                    />
                    Ouvrir une Pull Request
                  </label>
                </>
              )}
            </div>
            <button
              type="submit"
              disabled={!input.trim() || launching}
              className="inline-flex items-center gap-1.5 rounded-xl bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-amber-400 disabled:opacity-40"
            >
              {launching ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Play className="h-3.5 w-3.5 fill-current" />
              )}
              Lancer la mission
            </button>
          </div>
        </form>

        {/* Routines */}
        <section className="space-y-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-zinc-200">
            <CalendarClock className="h-4 w-4 text-amber-400" />
            <span>Routines automatiques</span>
          </div>
          {jobs.length === 0 ? (
            <div className="rounded-2xl border border-dashed border-zinc-800 bg-zinc-900/30 p-5 text-sm text-zinc-400">
              Aucune routine planifiée pour le moment. Vous pourrez bientôt
              programmer ici vos briefings du matin, rappels ou veilles
              automatiques.
            </div>
          ) : (
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              {jobs.map((job, idx) => (
                <div
                  key={String(job.id ?? idx)}
                  className="rounded-2xl border border-zinc-800 bg-zinc-900/60 p-4"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-medium text-zinc-100">
                      {String(job.name ?? job.id ?? "Routine")}
                    </span>
                    <span className="rounded-full bg-zinc-800 px-2 py-0.5 text-[11px] text-zinc-300">
                      {job.enabled === false ? "En pause" : "Active"}
                    </span>
                  </div>
                  <p className="mt-1 text-xs text-zinc-400">
                    Fréquence : {String(job.cron ?? job.schedule ?? "Planifiée")}
                  </p>
                </div>
              ))}
            </div>
          )}
        </section>

        {/* Recent tasks */}
        <section className="space-y-3">
          <h2 className="text-sm font-semibold text-zinc-200">
            Missions récentes
          </h2>
          {tasks.length === 0 ? (
            <div className="rounded-2xl border border-zinc-800 bg-zinc-900/40 p-6 text-center text-sm text-zinc-500">
              Aucune mission lancée pour le moment.
            </div>
          ) : (
            <div className="space-y-2.5">
              {tasks.map((task) => (
                <button
                  key={task.id}
                  type="button"
                  onClick={() => void handleInspect(task.id)}
                  className="flex w-full items-center justify-between gap-4 rounded-2xl border border-zinc-800 bg-zinc-900/60 px-4 py-3.5 text-left transition hover:border-zinc-700 hover:bg-zinc-900"
                >
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-sm font-medium text-zinc-100">
                      {task.title || task.input || task.id}
                    </div>
                    <div className="mt-0.5 flex items-center gap-3 text-xs text-zinc-500">
                      <span>{task.id}</span>
                      {task.agent && <span>· {task.agent}</span>}
                      {task.branch && devMode && <span>· {task.branch}</span>}
                    </div>
                  </div>
                  <StatusBadge status={task.status} />
                </button>
              ))}
            </div>
          )}
        </section>

        {selectedDetail && (
          <section className="rounded-2xl border border-zinc-800 bg-zinc-900/80 p-5">
            <div className="flex items-center justify-between">
              <h3 className="text-sm font-semibold text-white">
                Détail de la mission
              </h3>
              <button
                type="button"
                onClick={() => setSelectedDetail(null)}
                className="text-xs text-zinc-400 hover:text-white"
              >
                Fermer
              </button>
            </div>
            <pre className="mt-3 max-h-72 overflow-auto rounded-xl bg-zinc-950 p-3 font-mono text-xs text-zinc-300">
              {JSON.stringify(selectedDetail, null, 2)}
            </pre>
          </section>
        )}
      </div>
    </div>
  );
}

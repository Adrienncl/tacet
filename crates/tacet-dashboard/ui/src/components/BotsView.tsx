import { Bot, Plus, RefreshCw } from "lucide-react";
import type { DriverInfo, TeamAgent } from "../types";
import {
  botEverydayRole,
  driverLabelForKind,
  isDriverActive,
} from "../lib/botTemplates";
import { deriveBotAvatarState } from "../lib/botAvatar";
import { effectiveAgentModelLabel } from "../lib/modelCatalog";
import { AgentAvatar } from "./AgentAvatar";
import { Badge, Button, EmptyState, PageHeader } from "./ui";

interface BotsViewProps {
  agents: TeamAgent[];
  drivers: DriverInfo[];
  connected: boolean;
  emergencyStopped?: boolean;
  onAddBot: () => void;
  onRefresh: () => void;
  onOpenBot: (name: string) => void;
  onConfigureBot: (name: string) => void;
}

export function BotsView({
  agents,
  drivers,
  connected,
  emergencyStopped = false,
  onAddBot,
  onRefresh,
  onOpenBot,
  onConfigureBot,
}: BotsViewProps) {
  return (
    <div className="h-full overflow-y-auto px-5 py-6 sm:px-8 lg:px-10">
      <div className="mx-auto max-w-4xl space-y-6">
        <PageHeader
          title="Mes Agents"
          description="Chaque assistant a son rôle, sa mémoire et ses limites."
          action={
            <>
              <Button variant="secondary" size="sm" onClick={onRefresh}>
                <RefreshCw className="h-3.5 w-3.5" />
                Actualiser
              </Button>
              <Button variant="primary" size="sm" onClick={onAddBot}>
                <Plus className="h-3.5 w-3.5" />
                Ajouter
              </Button>
            </>
          }
        />

        {!connected && (
          <div className="rounded-xl border border-warning-border bg-warning-soft px-3.5 py-2.5 text-xs text-warning">
            Serveur hors ligne : les assistants restent visibles, les modifications
            seront appliquées dès la reconnexion.
          </div>
        )}

        {agents.length === 0 ? (
          <EmptyState
            icon={<Bot className="h-4 w-4" />}
            title="Aucun assistant pour le moment"
            description="Ajoute un modèle prêt à l'emploi en un clic : notes, voyages, recherche web ou assistant code."
            action={
              <Button variant="primary" size="sm" onClick={onAddBot}>
                <Plus className="h-3.5 w-3.5" />
                Ajouter un assistant
              </Button>
            }
          />
        ) : (
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            {agents.map((agent) => {
              const driverKind = agent.driver ?? "opencode";
              const driverActive = isDriverActive(agent.driver, drivers);
              return (
                <article
                  key={agent.name}
                  className="flex flex-col justify-between gap-4 rounded-2xl border border-border bg-surface-2/80 p-4 transition-colors hover:border-border-strong"
                >
                  <div className="flex items-start gap-3">
                    <AgentAvatar
                      name={agent.name}
                      memoryScope={agent.memory_scope}
                      avatar={agent.avatar}
                      state={deriveBotAvatarState({
                        agentStatus: agent.status,
                        emergencyStopped,
                      })}
                      size="lg"
                    />
                    <div className="min-w-0 flex-1">
                      <h3 className="truncate text-sm font-semibold tracking-tight text-ink">
                        {agent.name}
                      </h3>
                      <p className="truncate text-xs text-ink-secondary">
                        {botEverydayRole(agent)}
                      </p>
                      {agent.description && (
                        <p className="mt-1 line-clamp-2 text-[11px] leading-relaxed text-ink-muted">
                          {agent.description}
                        </p>
                      )}
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <Badge tone={driverActive ? "accent" : "neutral"} dot>
                      {driverLabelForKind(driverKind, drivers)} ·{" "}
                      {effectiveAgentModelLabel(agent, drivers)}
                    </Badge>
                    <div className="flex items-center gap-1.5">
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() => onConfigureBot(agent.name)}
                      >
                        Réglages
                      </Button>
                      <Button
                        variant="primary"
                        size="xs"
                        onClick={() => onOpenBot(agent.name)}
                      >
                        Ouvrir ›
                      </Button>
                    </div>
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}

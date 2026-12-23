import { Bot, CheckCircle2, Files, Home, Settings } from "lucide-react";
import type { PrimaryNavTarget } from "../types";

interface MobileTabBarProps {
  active: PrimaryNavTarget;
  pendingCount: number;
  onNavigate: (target: PrimaryNavTarget) => void;
}

const TABS: {
  id: PrimaryNavTarget;
  label: string;
  icon: React.ComponentType<{ className?: string }>;
}[] = [
  { id: "chat", label: "Accueil", icon: Home },
  { id: "agents", label: "Bots", icon: Bot },
  { id: "tasks", label: "Tâches", icon: CheckCircle2 },
  { id: "memory", label: "Fichiers", icon: Files },
  { id: "settings", label: "Réglages", icon: Settings },
];

export function MobileTabBar({
  active,
  pendingCount,
  onNavigate,
}: MobileTabBarProps) {
  return (
    <nav
      aria-label="Navigation mobile"
      className="safe-bottom safe-x flex shrink-0 items-stretch border-t border-border bg-surface-1/95 backdrop-blur-xl md:hidden"
    >
      {TABS.map((tab) => {
        const Icon = tab.icon;
        const isActive = active === tab.id;
        const showDot = tab.id === "tasks" && pendingCount > 0;
        return (
          <button
            key={tab.id}
            type="button"
            onClick={() => onNavigate(tab.id)}
            aria-current={isActive ? "page" : undefined}
            className={
              isActive
                ? "relative flex min-h-[56px] flex-1 flex-col items-center justify-center gap-0.5 px-1 py-1.5 text-[10px] font-semibold text-accent transition-colors"
                : "relative flex min-h-[56px] flex-1 flex-col items-center justify-center gap-0.5 px-1 py-1.5 text-[10px] font-medium text-ink-muted transition-colors active:bg-surface-2"
            }
          >
            {isActive && (
              <span className="absolute top-0 right-5 left-5 h-0.5 rounded-b-full bg-accent" />
            )}
            <span className="relative">
              <Icon className="h-[19px] w-[19px]" />
              {showDot && (
                <span
                  aria-hidden="true"
                  className="absolute -top-1 -right-1.5 h-1.5 w-1.5 rounded-full bg-warning ring-2 ring-surface-1"
                />
              )}
            </span>
            <span className="truncate">{tab.label}</span>
          </button>
        );
      })}
    </nav>
  );
}

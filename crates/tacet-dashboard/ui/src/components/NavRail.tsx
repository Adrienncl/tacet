import {
  Bot,
  Brain,
  CheckCircle2,
  Files,
  Home,
  Settings,
} from "lucide-react";
import type { PrimaryNavTarget } from "../types";

export function TacetMark({ className = "h-4 w-4" }: { className?: string }) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      className={className}
      aria-hidden="true"
    >
      <path
        d="M5 7.5H19M12 7.5V17.5M8.5 17.5H15.5"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

type IconComponent = React.ComponentType<{ className?: string }>;

interface RailItem {
  id: PrimaryNavTarget;
  label: string;
  shortLabel?: string;
  icon: IconComponent;
}

const TOP_ITEMS: RailItem[] = [
  { id: "chat", label: "Accueil", icon: Home },
  { id: "agents", label: "Agents", icon: Bot },
  { id: "tasks", label: "Tâches & Approbations", shortLabel: "Tâches", icon: CheckCircle2 },
  { id: "files", label: "Fichiers", icon: Files },
  { id: "memory", label: "Mémoire & Outils", shortLabel: "Mémoire", icon: Brain },
];

const SETTINGS_ITEM: RailItem = {
  id: "settings",
  label: "Réglages",
  icon: Settings,
};

interface NavRailProps {
  active: PrimaryNavTarget;
  pendingCount: number;
  onNavigate: (target: PrimaryNavTarget) => void;
}

function RailButton({
  item,
  active,
  dot,
  onClick,
}: {
  item: RailItem;
  active: boolean;
  dot?: boolean;
  onClick: () => void;
}) {
  const Icon = item.icon;
  return (
    <button
      type="button"
      title={item.label}
      aria-label={item.label}
      aria-current={active ? "page" : undefined}
      onClick={onClick}
      className={
        active
          ? "relative flex h-[54px] w-[70px] flex-col items-center justify-center gap-1 rounded-[11px] bg-accent-soft px-2 text-accent transition-colors"
          : "relative flex h-[54px] w-[70px] flex-col items-center justify-center gap-1 rounded-[11px] px-2 text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
      }
    >
      <Icon className="h-[18px] w-[18px] shrink-0" />
      <span className="max-w-full truncate text-[10.5px] leading-none font-medium tracking-[0.01em]">
        {item.shortLabel ?? item.label}
      </span>
      {dot && (
        <span
          aria-hidden="true"
          className="absolute top-1.5 right-2 h-[7px] w-[7px] rounded-full bg-warning ring-2 ring-rail"
        />
      )}
    </button>
  );
}

export function NavRail({ active, pendingCount, onNavigate }: NavRailProps) {
  return (
    <nav
      aria-label="Navigation principale"
      className="hidden w-[82px] shrink-0 flex-col items-center gap-0.5 border-r border-border-subtle bg-rail py-3.5 md:flex"
    >
      <div
        className="mb-3 flex h-[30px] w-[30px] shrink-0 items-center justify-center rounded-[9px] bg-ink text-canvas"
        title="Tacet"
      >
        <TacetMark className="h-[17px] w-[17px]" />
      </div>

      {TOP_ITEMS.map((item) => (
        <RailButton
          key={item.id}
          item={item}
          active={active === item.id}
          dot={item.id === "tasks" && pendingCount > 0}
          onClick={() => onNavigate(item.id)}
        />
      ))}

      <div className="flex-1" />

      <RailButton
        item={SETTINGS_ITEM}
        active={active === "settings"}
        onClick={() => onNavigate("settings")}
      />
    </nav>
  );
}

import type { WorkflowStepView } from "../../lib/workflow";

export interface WorkflowStepperProps {
  steps: WorkflowStepView[];
  className?: string;
}

function StepGlyph({ state }: { state: WorkflowStepView["state"] }) {
  if (state === "done") return <span aria-hidden="true">✓</span>;
  if (state === "active") return <span aria-hidden="true">●</span>;
  return <span aria-hidden="true">○</span>;
}

export function WorkflowStepper({ steps, className = "" }: WorkflowStepperProps) {
  if (steps.length === 0) return null;
  return (
    <div
      aria-label="Étapes du travail en cours"
      className={`flex items-center justify-between gap-1.5 overflow-x-auto border-t border-border-subtle bg-surface-1/55 px-4 py-1.5 text-[10.5px] text-ink-secondary sm:px-8 ${className}`}
    >
      {steps.map((step, index) => (
        <div key={step.label} className="flex min-w-0 flex-1 items-center gap-1.5">
          <span
            className={
              step.state === "active"
                ? "inline-flex shrink-0 items-center gap-1 font-semibold text-accent"
                : step.state === "done"
                  ? "inline-flex shrink-0 items-center gap-1 font-medium text-ink"
                  : "inline-flex shrink-0 items-center gap-1 text-ink-secondary"
            }
          >
            <StepGlyph state={step.state} />
            <span className="truncate">{step.label}</span>
          </span>
          {index < steps.length - 1 && (
            <span
              aria-hidden="true"
              className="h-px min-w-2 flex-1 bg-border"
            />
          )}
        </div>
      ))}
    </div>
  );
}

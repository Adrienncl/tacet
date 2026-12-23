export type WorkflowStepState = "done" | "active" | "pending";

export interface WorkflowStepView {
  label: string;
  state: WorkflowStepState;
}

export interface WorkflowInput {
  sending: boolean;
  eventTypes: string[];
  pendingApprovals: number;
  activeTaskCount: number;
}

export function isTerminalTaskStatus(status?: string): boolean {
  const normalized = (status ?? "").toLowerCase();
  return [
    "success",
    "done",
    "completed",
    "fail",
    "error",
    "cancel",
    "interrupt",
    "stop",
  ].some((marker) => normalized.includes(marker));
}

export function computeTurnProgress(eventCount: number): number {
  const bounded = Math.max(0, Math.min(eventCount, 5));
  return Math.min(90, 15 + bounded * 15);
}

export function deriveWorkflowSteps(input: WorkflowInput): WorkflowStepView[] | null {
  const { sending, eventTypes, pendingApprovals, activeTaskCount } = input;
  const hasWork = sending || pendingApprovals > 0 || activeTaskCount > 0;
  if (!hasWork) return null;

  const hasToolActivity = eventTypes.some(
    (type) => type === "tool_started" || type === "tool_completed",
  );
  const hasApprovalEvent = eventTypes.some(
    (type) => type === "tool_approval_requested" || type === "tool_approval_resolved",
  );

  if (pendingApprovals > 0 || hasApprovalEvent) {
    return [
      { label: "Recherche", state: "done" },
      { label: "Rédaction", state: "done" },
      { label: "Vérification", state: "done" },
      { label: "Validation", state: "active" },
    ];
  }

  if (sending) {
    if (hasToolActivity) {
      return [
        { label: "Recherche", state: "done" },
        { label: "Rédaction", state: "active" },
        { label: "Vérification", state: "pending" },
        { label: "Validation", state: "pending" },
      ];
    }
    return [
      { label: "Recherche", state: "active" },
      { label: "Rédaction", state: "pending" },
      { label: "Vérification", state: "pending" },
      { label: "Validation", state: "pending" },
    ];
  }

  return [
    { label: "Recherche", state: "done" },
    { label: "Rédaction", state: "done" },
    { label: "Vérification", state: "active" },
    { label: "Validation", state: "pending" },
  ];
}

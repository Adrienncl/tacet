export type NavSection = "chat" | "tasks" | "memory" | "settings" | "dev";

export interface DashboardConfigView {
  api_url: string;
  valid: boolean;
  error: string | null;
}

export interface AuthStatus {
  authenticated: boolean;
  mode: "paired" | "token" | "none" | string;
}

export interface HealthView {
  pid: number;
  state: string;
  state_label: string;
  started_at: string;
  last_turn_at: string;
  turns_completed: number;
  turns_failed: number;
  scheduler_enabled_jobs: number;
  scheduler_next_due_at: string;
  scheduler_last_run: string;
  scheduler_limits: string;
}

export interface SessionListItemView {
  id: string;
  updated_at: string;
  created_at: string;
  message_count: number;
  archived_count: number;
}

export interface SessionsPageView {
  sessions: SessionListItemView[];
  next_before: string | null;
}

export interface MessageView {
  position: number;
  role: "system" | "user" | "assistant";
  role_label: string;
  content: string;
  created_at: string;
}

export interface SessionDetailView {
  id: string;
  created_at: string;
  updated_at: string;
  messages: MessageView[];
}

export interface LiveEventView {
  cursor: number;
  timestamp: string;
  session_id: string;
  event_type: string;
  event_label: string;
  summary: string;
  metrics: string | null;
}

export interface LiveStatusView {
  state: string;
  state_label: string;
  last_cursor: number | null;
  dropped_events: number;
  last_error: string | null;
}

export interface LiveUpdate {
  status: LiveStatusView;
  event: LiveEventView | null;
}

export interface PendingApproval {
  id: string;
  session_id?: string;
  agent?: string;
  tool_name?: string;
  tool?: string;
  summary?: string;
  arguments_preview?: string;
  created_at?: number;
  expires_at?: number;
}

export interface TaskItem {
  id: string;
  status?: string;
  input?: string;
  title?: string;
  agent?: string;
  created_at?: number;
  updated_at?: number;
  pr_url?: string;
  pr_number?: number;
  branch?: string;
  error?: string;
  report?: Record<string, unknown>;
}

export type RoutineTriggerMode = "manual" | "schedule" | "event";

export interface RoutineStep {
  title: string;
  instruction: string;
  requires_approval: boolean;
}

export interface RoutineItem {
  id: string;
  name: string;
  description: string;
  steps: RoutineStep[];
  trigger_mode: RoutineTriggerMode | string;
  trigger_config: string;
  agent?: string;
  created_at?: number;
  updated_at?: number;
}

export interface RoutineInput {
  name: string;
  description: string;
  steps: RoutineStep[];
  trigger_mode: RoutineTriggerMode;
  trigger_config: string;
  agent?: string;
}

export interface RoutineRunStep {
  index: number;
  title?: string;
  requires_approval?: boolean;
  status: string;
  answer?: string | null;
  error?: string | null;
}

export interface RoutineRunItem {
  id: string;
  routine_id: string;
  status: string;
  trigger: string;
  current_step: number;
  session_id?: string | null;
  started_at?: number;
  finished_at?: number | null;
  steps?: RoutineRunStep[];
  error_code?: string | null;
  error?: string | null;
  created_at?: number;
  updated_at?: number;
}

export interface MemoryEntry {
  id: number;
  category: "fact" | "lesson" | "rule" | string;
  content: string;
  source: string;
  created_at?: number;
  updated_at?: number;
}

export interface DriverInfo {
  name?: string;
  id?: string;
  available?: boolean;
  authenticated?: boolean;
  status?: string;
  model?: string;
  quota?: Record<string, unknown>;
  quota_summary?: string;
  reset_at?: string;
  detail?: string;
}

export interface TeamAgent {
  name: string;
  role?: string;
  driver?: string;
  model?: string;
  active?: boolean;
  status?: string;
  usage?: {
    turns?: number;
    tasks?: number;
    tokens?: number;
  };
}

export interface PairedSessionInfo {
  id: string;
  created_at?: number;
  last_seen_at?: number;
  expires_at?: number;
}

export interface ArchiveSearchMatch {
  session_id: string;
  turn_index: number;
  created_at?: number;
  snippet: string;
}

export interface SessionSummaryView {
  session_id: string;
  max_chars?: number;
  message_count?: number;
  system_messages?: number;
  user_messages?: number;
  assistant_messages?: number;
  included_messages?: number;
  omitted_messages?: number;
  truncated?: boolean;
  text: string;
}

export interface AuditIntegrityView {
  valid?: boolean;
  ok?: boolean;
  checked?: number;
  checked_events?: number;
  events_checked?: number;
  total_events?: number;
  first_bad_id?: number | null;
  first_broken_id?: number | null;
  reason?: string | null;
  error?: string | null;
  detail?: string | null;
}

export interface ToastMessage {
  id: number;
  kind: "info" | "success" | "error";
  text: string;
}

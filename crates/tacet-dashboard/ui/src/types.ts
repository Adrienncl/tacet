export type NavSection = "chat" | "agents" | "tasks" | "memory" | "files" | "settings" | "dev";
export type PrimaryNavTarget =
  | "chat"
  | "agents"
  | "tasks"
  | "memory"
  | "files"
  | "settings";

export interface DashboardConfigView {
  api_url: string;
  valid: boolean;
  error: string | null;
}

export interface AuthStatus {
  authenticated: boolean;
  mode: "local_ipc" | "local" | "paired" | "token" | "none" | string;
}

export interface MintedPairingCode {
  ok: boolean;
  code: string;
  expires_at: number;
  ttl_secs: number;
  magic_path: string;
  public_url?: string;
  magic_url?: string;
}

/** Nested scheduler health returned by Tauri `fetch_health` (`view::HealthView`). */
export interface DesktopSchedulerHealthView {
  enabled_jobs?: number;
  enabled_jobs_label?: string;
  next_due_at?: number | null;
  next_due_at_label?: string;
  last_run_at?: number | null;
  last_run_at_label?: string;
  last_run_job_id?: string;
  last_run_outcome?: string;
  last_run_tokens?: number;
  last_run_tokens_label?: string;
  max_turns_per_day?: number;
  max_turns_per_day_label?: string;
  max_tokens_per_day?: number;
  max_tokens_per_day_label?: string;
}

/**
 * Raw desktop health view returned by Tauri `fetch_health`: numeric
 * timestamps corrected by formatted labels and a nested scheduler object.
 * It is normalized to `HealthView` before reaching UI components.
 */
export interface DesktopHealthView {
  state?: string;
  state_label?: string;
  pid?: number;
  started_at?: number;
  started_at_label?: string;
  turns_completed?: number;
  turns_completed_label?: string;
  turns_failed?: number;
  turns_failed_label?: string;
  last_turn_at?: number | null;
  last_turn_at_label?: string;
  scheduler?: DesktopSchedulerHealthView;
  refresh_hint_seconds?: number;
}

/** Normalized health view consumed by UI components (web and desktop). */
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
  refresh_hint_seconds?: number;
}

export interface SessionListItemView {
  id: string;
  title?: string | null;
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
  agent?: string | null;
  content: string;
  created_at: string;
}

export interface TurnAttachment {
  name: string;
  mime_type: string;
  text?: string;
  size_bytes?: number;
}

export interface SessionDetailView {
  id: string;
  title?: string | null;
  created_at: string;
  updated_at: string;
  members?: string[];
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

export interface BrowserTab {
  id: string;
  url: string;
  title: string;
  permitted: boolean;
  active: boolean;
  created_at?: number;
}

export interface BrowserDownload {
  id: string;
  filename: string;
  url?: string | null;
  created_at?: number;
}

export interface BrowserPreviewFrame {
  tab_id: string;
  mime: string;
  data_uri: string;
  width: number;
  height: number;
  captured_at?: number;
  sequence?: number;
}

export interface BrowserSession {
  agent: string;
  backend_mode?: "cdp" | "simulated" | string;
  control: "agent" | "human" | string;
  active_tab_id?: string | null;
  tabs: BrowserTab[];
  downloads: BrowserDownload[];
  preview?: BrowserPreviewFrame | null;
  created_at?: number;
  updated_at?: number;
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

export interface TriggerSourceStatus {
  source: string;
  label: string;
  configured: boolean;
  rules: number;
  observed: number;
  detail?: string;
}

export interface TriggerStatusView {
  schema_version?: number;
  generated_at?: number;
  rules_path?: string;
  state_path?: string;
  sources: TriggerSourceStatus[];
  queue_len: number;
  seen_count: number;
  audit_len: number;
  dropped_overflow: number;
  observed_count: number;
}

export interface MemoryEntry {
  id: number;
  category: "fact" | "lesson" | "rule" | string;
  content: string;
  source: string;
  scope?: string;
  created_at?: number;
  updated_at?: number;
}

export interface ConnectorFieldTemplate {
  key: string;
  label: string;
  kind: "text" | "secret" | "textarea" | "select" | "env_secret" | string;
  required: boolean;
  default_value?: string | null;
  placeholder?: string | null;
  options?: string[];
}

export interface ConnectorTemplate {
  id: string;
  name: string;
  description: string;
  network: "none" | "host" | string;
  requires_credentials: boolean;
  skill_filename?: string | null;
  fields: ConnectorFieldTemplate[];
}

export interface ConnectorBinding {
  id: string;
  template: string;
  name: string;
  agent: string;
  network: string;
  status: "active" | "missing" | "invalid" | string;
  credential_fields: string[];
  created_at: number;
  updated_at: number;
}

export interface ConnectorsView {
  templates: ConnectorTemplate[];
  bindings: ConnectorBinding[];
}

export interface ActivateConnectorPayload {
  template: string;
  name?: string;
  agent: string;
  config: Record<string, string>;
  credentials: Record<string, string>;
}

export interface LocalDaemonStartResult {
  status: "already_running" | "started" | "not_installed" | "not_loopback" | "failed" | string;
  spawned: boolean;
  authenticated: boolean;
  binary_path?: string | null;
  error_code?: string | null;
  message: string;
}

export interface ActiveDriverConfig {
  active: string | null;
  model: string | null;
}

export type DriverQuotaStatus =
  | "available"
  | "exhausted"
  | "unknown"
  | "not_applicable";

export type DriverTransport = "auto" | "acp" | "cli";

export interface DriverQuotaInfo {
  status: DriverQuotaStatus;
  remaining_percent: number | null;
  resets_at: string | null;
  message: string | null;
}

/** Mirrors one entry of the `GET /v1/drivers` response (`drivers[]`). */
export type DriverModelSource = "detected" | "fallback";

export interface DriverInfo {
  kind: string;
  label: string;
  binary?: string;
  detected: boolean;
  configured: boolean;
  active: boolean;
  transport: DriverTransport | null;
  quota: DriverQuotaInfo;
  /** Auto-detected models, or curated fallback suggestions when unavailable. */
  models?: string[];
  /** Where `models` came from: live CLI detection or Tacet's fallback list. */
  models_source?: DriverModelSource;
  /** Saved default model for this provider; null/absent means automatic. */
  default_model?: string | null;
}

export type BotAvatarShape =
  | "squircle"
  | "beanie"
  | "pebble"
  | "dome"
  | "capsule";

export interface BotAvatarSpec {
  shape: BotAvatarShape;
  yarn_color: string;
  eye_color: string;
}

export type BotAvatarState =
  | "idle"
  | "thinking"
  | "approval"
  | "approval_required"
  | "stopped";

export interface TeamAgent {
  name: string;
  role?: string;
  driver?: string;
  model?: string;
  allowed_tools?: string[];
  quota_budget?: number;
  description?: string;
  memory_scope?: string;
  permissions?: TeammatePermissionsView;
  avatar?: BotAvatarSpec;
  active?: boolean;
  status?: string;
  usage?: {
    turns?: number;
    tasks?: number;
    tokens?: number;
  };
}

export interface PermissionRuleView {
  tool: string;
  prefix?: string;
}

export interface TeammatePermissionsView {
  allow?: PermissionRuleView[];
  deny?: PermissionRuleView[];
}

export interface TeammateProfile {
  name: string;
  role: string;
  driver: string;
  model?: string;
  allowed_tools?: string[];
  quota_budget?: number;
  description?: string;
  memory_scope?: string;
  permissions?: TeammatePermissionsView;
  avatar?: BotAvatarSpec;
}

export interface GeneralistPreset {
  role: string;
  label: string;
  description: string;
  memory_scope: string;
  allowed_tools: string[];
}

export interface HandoffArtifactView {
  kind: string;
  location: string;
  summary?: string;
}

export interface HandoffView {
  id: number;
  session_id: string;
  created_at: number;
  from_agent: string;
  to_agent: string;
  summary: string;
  artifacts: HandoffArtifactView[];
  report?: string | null;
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

export interface DesktopUpdateView {
  current_version: string;
  available: boolean;
  version?: string | null;
  notes?: string | null;
}

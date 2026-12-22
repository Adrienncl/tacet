"use strict";

// Every daemon-provided or LLM-provided string is rendered with DOM text nodes
// (`textContent` / `createElement`). This file never builds markup from data.
// The panel never stores the API token in the browser: it exchanges a
// short-lived single-use pairing code for an HttpOnly/SameSite session cookie.
// The static API token stays on the server/CLI side for API clients.

const MAX_ACTIVITY_EVENTS = 100;
const MAX_TURN_EVENTS = 200;
const HEALTH_REFRESH_MS = 15000;
const TASK_REFRESH_DEBOUNCE_MS = 150;

class ApiError extends Error {
  constructor(status, code, message) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
  }
}

const state = {
  view: "chat",
  paired: false,
  authSessions: [],
  authCurrentSessionId: null,
  authSessionsError: null,
  sessions: [],
  sessionsNextBefore: null,
  sessionsLoaded: false,
  sessionsLoadedOnce: false,
  selectedSessionId: null,
  sessionDetail: null,
  sessionDetailError: null,
  sessionDetailLoading: false,
  sessionTab: "messages",
  archive: { sessionId: null, turns: [], nextBefore: null, loaded: false, loading: false, error: null },
  metrics: { sessionId: null, rows: null, loading: false, error: null },
  activeTurns: new Map(),
  turnNotice: null,
  tasks: [],
  tasksLoaded: false,
  selectedTaskId: null,
  selectedTask: null,
  taskDetailLoading: false,
  taskDetailError: null,
  health: null,
  healthError: null,
  emergencyStopped: false,
  emergencyStoppedAt: null,
  emergencyNotice: null,
  auditEvents: [],
  auditLoading: false,
  auditError: null,
  auditIntegrity: null,
  auditIntegrityLoading: false,
  auditIntegrityError: null,
  activity: [],
  eventSource: null,
  sseState: "connecting",
  permissions: null,
  drivers: null,
  driversError: null,
  driversLoading: false,
  memory: { entries: [], loading: false, error: null, editingId: null },
  archiveSearch: { matches: [], loading: false, error: null },
  sessionSummary: { digest: null, loading: false, error: null },
  team: null,
  teamError: null,
  planning: null,
  planningError: null,
  settings: null,
  settingsError: null,
  approvals: { items: [], maxPending: null, timeoutSecs: null, loading: false, loaded: false, error: null },
  approvalsDeciding: new Set(),
};

let detailRequestSeq = 0;
let archiveRequestSeq = 0;
let metricsRequestSeq = 0;
let taskDetailRequestSeq = 0;
let taskRefreshTimer = null;
let teamRefreshTimer = null;

const els = {
  globalStatus: document.getElementById("global-status"),
  sseStatus: document.getElementById("sse-status"),
  authBadge: document.getElementById("auth-badge"),
  authOpen: document.getElementById("auth-open"),
  quickTask: document.getElementById("quick-task"),
  authDialog: document.getElementById("pair-dialog"),
  pairForm: document.getElementById("pair-form"),
  pairInput: document.getElementById("pair-code-input"),
  pairSubmit: document.getElementById("pair-submit"),
  pairError: document.getElementById("pair-error"),
  authLogout: document.getElementById("auth-logout"),
  authNotice: document.getElementById("auth-notice"),
  authSessionsRefresh: document.getElementById("auth-sessions-refresh"),
  authSessionsRevokeAll: document.getElementById("auth-sessions-revoke-all"),
  authSessionsList: document.getElementById("auth-sessions-list"),
  authClose: document.getElementById("auth-close"),
  viewTabs: Array.from(document.querySelectorAll("[data-view]")),
  views: {
    chat: document.getElementById("view-chat"),
    tasks: document.getElementById("view-tasks"),
    team: document.getElementById("view-team"),
    planning: document.getElementById("view-planning"),
    settings: document.getElementById("view-settings"),
    health: document.getElementById("view-health"),
    permissions: document.getElementById("view-permissions"),
    quota: document.getElementById("view-quota"),
    memory: document.getElementById("view-memory"),
  },
  sessionsList: document.getElementById("sessions-list"),
  sessionsRefresh: document.getElementById("sessions-refresh"),
  sessionsMore: document.getElementById("sessions-more"),
  newSessionForm: document.getElementById("new-session-form"),
  newSessionTitle: document.getElementById("new-session-title"),
  newSessionSubmit: document.getElementById("new-session-submit"),
  sessionDetailTitle: document.getElementById("session-detail-title"),
  sessionMeta: document.getElementById("session-meta"),
  sessionTabs: Array.from(document.querySelectorAll("[data-session-tab]")),
  sessionPanels: {
    messages: document.getElementById("session-panel-messages"),
    archive: document.getElementById("session-panel-archive"),
    metrics: document.getElementById("session-panel-metrics"),
  },
  sessionMessages: document.getElementById("session-messages"),
  liveTurn: document.getElementById("live-turn"),
  liveTurnStatus: document.getElementById("live-turn-status"),
  liveTurnEvents: document.getElementById("live-turn-events"),
  liveTurnAnswerWrap: document.getElementById("live-turn-answer-wrap"),
  liveTurnAnswer: document.getElementById("live-turn-answer"),
  turnNotice: document.getElementById("turn-notice"),
  promptForm: document.getElementById("prompt-form"),
  promptInput: document.getElementById("prompt-input"),
  promptSubmit: document.getElementById("prompt-submit"),
  promptStop: document.getElementById("prompt-stop"),
  turnHint: document.getElementById("turn-hint"),
  archiveContent: document.getElementById("archive-content"),
  archiveMore: document.getElementById("archive-more"),
  metricsContent: document.getElementById("metrics-content"),
  taskForm: document.getElementById("task-form"),
  taskInput: document.getElementById("task-input"),
  taskPush: document.getElementById("task-push"),
  taskPr: document.getElementById("task-pr"),
  taskSubmit: document.getElementById("task-submit"),
  tasksRefresh: document.getElementById("tasks-refresh"),
  taskNotice: document.getElementById("task-notice"),
  taskLaunchError: document.getElementById("task-launch-error"),
  validatePrForm: document.getElementById("validate-pr-form"),
  validatePrNumber: document.getElementById("validate-pr-number"),
  validatePrSubmit: document.getElementById("validate-pr-submit"),
  tasksList: document.getElementById("tasks-list"),
  taskDetail: document.getElementById("task-detail"),
  approvalsRefresh: document.getElementById("approvals-refresh"),
  approvalsSummary: document.getElementById("approvals-summary"),
  approvalsNotice: document.getElementById("approvals-notice"),
  approvalsList: document.getElementById("approvals-list"),
  healthRefresh: document.getElementById("health-refresh"),
  healthContent: document.getElementById("health-content"),
  emergencyBadge: document.getElementById("emergency-badge"),
  emergencyStatus: document.getElementById("emergency-status"),
  emergencyStop: document.getElementById("emergency-stop"),
  emergencyReset: document.getElementById("emergency-reset"),
  emergencyNotice: document.getElementById("emergency-notice"),
  auditRefresh: document.getElementById("audit-refresh"),
  auditExport: document.getElementById("audit-export"),
  auditVerify: document.getElementById("audit-verify"),
  auditIntegrity: document.getElementById("audit-integrity"),
  auditNotice: document.getElementById("audit-notice"),
  auditList: document.getElementById("audit-list"),
  activityClear: document.getElementById("activity-clear"),
  activityList: document.getElementById("activity-list"),
  permissionsEditor: document.getElementById("permissions-editor"),
  permissionsForm: document.getElementById("permissions-form"),
  permissionsSave: document.getElementById("permissions-save"),
  permissionsRefresh: document.getElementById("permissions-refresh"),
  permissionsNotice: document.getElementById("permissions-notice"),
  quotaList: document.getElementById("quota-list"),
  quotaRefresh: document.getElementById("quota-refresh"),
  memoryId: document.getElementById("memory-id"),
  memoryForm: document.getElementById("memory-form"),
  memoryCategory: document.getElementById("memory-category"),
  memoryContent: document.getElementById("memory-content"),
  memorySource: document.getElementById("memory-source"),
  memorySubmit: document.getElementById("memory-submit"),
  memoryCancelEdit: document.getElementById("memory-cancel-edit"),
  memoryNotice: document.getElementById("memory-notice"),
  memoryFilterForm: document.getElementById("memory-filter-form"),
  memoryQuery: document.getElementById("memory-query"),
  memoryFilterCategory: document.getElementById("memory-filter-category"),
  memoryRefresh: document.getElementById("memory-refresh"),
  memoryPurge: document.getElementById("memory-purge"),
  memoryList: document.getElementById("memory-list"),
  archiveSearchForm: document.getElementById("archive-search-form"),
  archiveSearchQuery: document.getElementById("archive-search-query"),
  archiveSearchSession: document.getElementById("archive-search-session"),
  archiveSearchFrom: document.getElementById("archive-search-from"),
  archiveSearchTo: document.getElementById("archive-search-to"),
  archiveSearchLimit: document.getElementById("archive-search-limit"),
  archiveSearchSubmit: document.getElementById("archive-search-submit"),
  archiveSearchNotice: document.getElementById("archive-search-notice"),
  archiveSearchResults: document.getElementById("archive-search-results"),
  sessionSummaryForm: document.getElementById("session-summary-form"),
  sessionSummaryId: document.getElementById("session-summary-id"),
  sessionSummaryMaxChars: document.getElementById("session-summary-max-chars"),
  sessionSummarySubmit: document.getElementById("session-summary-submit"),
  sessionSummaryNotice: document.getElementById("session-summary-notice"),
  sessionSummaryOutput: document.getElementById("session-summary-output"),
  teamRefresh: document.getElementById("team-refresh"),
  teamStop: document.getElementById("team-stop"),
  teamNotice: document.getElementById("team-notice"),
  teamSummary: document.getElementById("team-summary"),
  teamAgents: document.getElementById("team-agents"),
  teamActive: document.getElementById("team-active"),
  planningRefresh: document.getElementById("planning-refresh"),
  planningSummary: document.getElementById("planning-summary"),
  planningNotice: document.getElementById("planning-notice"),
  planningContent: document.getElementById("planning-content"),
  settingsRefresh: document.getElementById("settings-refresh"),
  settingsSummary: document.getElementById("settings-summary"),
  settingsNotice: document.getElementById("settings-notice"),
  settingsContent: document.getElementById("settings-content"),
};

/* Small DOM helpers: text nodes only, never markup. */

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) {
    node.className = className;
  }
  if (text !== undefined && text !== null) {
    node.textContent = String(text);
  }
  return node;
}

function clear(node) {
  while (node.firstChild) {
    node.removeChild(node.firstChild);
  }
}

function appendNotice(container, text, className) {
  container.appendChild(el("p", className || "muted", text));
}

function setHidden(node, hidden) {
  node.hidden = Boolean(hidden);
}

function formatTime(seconds) {
  if (typeof seconds !== "number" || !Number.isFinite(seconds)) {
    return "—";
  }
  try {
    return new Date(seconds * 1000).toLocaleString("fr-FR");
  } catch (_err) {
    return String(seconds);
  }
}

function formatDuration(ms) {
  if (typeof ms !== "number" || !Number.isFinite(ms)) {
    return "—";
  }
  if (ms < 1000) {
    return String(Math.round(ms)) + " ms";
  }
  return (ms / 1000).toFixed(2) + " s";
}

function stringifyValue(value) {
  if (value === undefined || value === null) {
    return "";
  }
  if (typeof value === "string") {
    return value;
  }
  if (typeof value === "number" || typeof value === "boolean") {
    return String(value);
  }
  try {
    return JSON.stringify(value, null, 2);
  } catch (_err) {
    return String(value);
  }
}

function truncate(text, max) {
  const value = String(text === undefined || text === null ? "" : text);
  if (value.length <= max) {
    return value;
  }
  return value.slice(0, max) + "…";
}

function roleClass(role) {
  if (role === "system" || role === "user" || role === "assistant") {
    return role;
  }
  return "other";
}

function roleLabel(role) {
  if (role === "system") {
    return "Système";
  }
  if (role === "user") {
    return "Utilisateur";
  }
  if (role === "assistant") {
    return "Assistant";
  }
  return String(role || "Message");
}

function statusClass(status) {
  if (status === "success" || status === "ok" || status === "completed" || status === "ready") {
    return "status-ok";
  }
  if (status === "failed" || status === "error" || status === "error_step") {
    return "status-error";
  }
  return "status-warn";
}

function statusBadge(status, extraClass) {
  const label = status === undefined || status === null || status === "" ? "inconnu" : String(status);
  return el("span", "badge " + statusClass(label) + (extraClass ? " " + extraClass : ""), label);
}

/* Session pairing and revocation: HttpOnly cookie only, no browser storage. */

function renderAuthBadge() {
  clear(els.authBadge);
  els.authBadge.className = "badge " + (state.paired ? "status-ok" : "status-warn");
  els.authBadge.textContent = state.paired ? "Session appairée" : "Session non appairée";
  renderApprovals();
}

function showPairError(message) {
  if (!message) {
    els.pairError.hidden = true;
    els.pairError.textContent = "";
    return;
  }
  els.pairError.hidden = false;
  els.pairError.textContent = message;
}

function showAuthNotice(kind, text) {
  els.authNotice.hidden = !text;
  els.authNotice.className = "notice " + (kind === "error" ? "notice-error" : "notice-ok");
  els.authNotice.textContent = text || "";
}

function openAuthDialog(message) {
  showPairError(message || "");
  if (!els.authDialog.open) {
    if (typeof els.authDialog.showModal === "function") {
      els.authDialog.showModal();
    } else {
      els.authDialog.setAttribute("open", "");
    }
  }
  els.pairInput.focus();
}

function closeAuthDialog() {
  if (els.authDialog.open) {
    if (typeof els.authDialog.close === "function") {
      els.authDialog.close();
    } else {
      els.authDialog.removeAttribute("open");
    }
  }
}

function renderAuthSessions() {
  clear(els.authSessionsList);
  if (state.authSessionsError) {
    appendNotice(els.authSessionsList, state.authSessionsError, "error-box");
    return;
  }
  if (!state.authSessions.length) {
    appendNotice(els.authSessionsList, "Aucune session active.", "muted");
    return;
  }
  for (const session of state.authSessions) {
    const current = session.id === state.authCurrentSessionId;
    const item = el("div", "auth-session-item");
    item.appendChild(el("p", "auth-session-id", "Session " + String(session.id) + (current ? " (courante)" : "")));
    item.appendChild(
      el(
        "p",
        "muted small",
        "Créée " + formatTime(session.created_at) +
          " · dernière activité " + formatTime(session.last_seen_at) +
          " · expire " + formatTime(session.expires_at)
      )
    );
    const revoke = el("button", "secondary small", "Révoquer");
    revoke.type = "button";
    revoke.addEventListener("click", function () {
      revokeAuthSession(session.id);
    });
    item.appendChild(revoke);
    els.authSessionsList.appendChild(item);
  }
}

async function loadAuthSessions() {
  try {
    const data = await apiGet("/v1/auth/sessions");
    state.authSessions = Array.isArray(data.sessions) ? data.sessions : [];
    state.authCurrentSessionId = typeof data.current_session_id === "string" ? data.current_session_id : null;
    state.paired = Boolean(state.authCurrentSessionId);
    state.authSessionsError = null;
  } catch (error) {
    state.authSessionsError = formatApiError(error);
  }
  renderAuthBadge();
  renderTurnControls();
  renderAuthSessions();
}

async function pairSession(event) {
  event.preventDefault();
  const code = els.pairInput.value.trim();
  if (!code) {
    showPairError("Le code d'appairage ne peut pas être vide.");
    return;
  }
  if (code.length > 256 || !/^[\x21-\x7e]+$/.test(code)) {
    showPairError("Code d'appairage invalide.");
    return;
  }
  els.pairSubmit.disabled = true;
  showPairError("");
  try {
    await apiRequest("/v1/auth/pair", { method: "POST", body: { code }, handleUnauthorized: false });
    els.pairInput.value = "";
    state.paired = true;
    renderAuthBadge();
    renderTurnControls();
    showPairError("");
    showAuthNotice("ok", "Session appairée : cookie HttpOnly actif pour cet onglet.");
    setGlobalStatus("Session appairée via code à usage unique. Le jeton local n'est jamais stocké dans le navigateur.", "ok");
    await loadAuthSessions();
  } catch (error) {
    showPairError("Appairage impossible : " + formatApiError(error));
  } finally {
    els.pairSubmit.disabled = false;
  }
}

async function logoutSession() {
  els.authLogout.disabled = true;
  try {
    await apiRequest("/v1/auth/logout", { method: "POST", body: {}, handleUnauthorized: false });
    showAuthNotice("ok", "Session déconnectée : cookie de session révoqué.");
    setGlobalStatus("Session déconnectée. Les lectures restent disponibles.", "ok");
  } catch (error) {
    showAuthNotice("error", "Déconnexion impossible : " + formatApiError(error));
  } finally {
    els.authLogout.disabled = false;
    await loadAuthSessions();
  }
}

async function revokeAuthSession(sessionId) {
  if (!window.confirm("Révoquer la session " + String(sessionId) + " ?")) {
    return;
  }
  try {
    const result = await apiRequest("/v1/auth/sessions/revoke", {
      method: "POST",
      body: { session_id: sessionId },
    });
    const revoked = result && typeof result.revoked === "number" ? result.revoked : 0;
    showAuthNotice("ok", revoked > 0 ? "Session révoquée." : "Session déjà absente.");
    await loadAuthSessions();
  } catch (error) {
    showAuthNotice("error", "Révocation impossible : " + formatApiError(error));
  }
}

async function revokeAllAuthSessions() {
  if (!window.confirm("Révoquer toutes les sessions du panneau ? Vous devrez vous réappairer.")) {
    return;
  }
  try {
    const result = await apiRequest("/v1/auth/sessions/revoke", {
      method: "POST",
      body: { all: true },
    });
    const revoked = result && typeof result.revoked === "number" ? result.revoked : 0;
    showAuthNotice("ok", "Sessions révoquées : " + String(revoked) + ".");
    await loadAuthSessions();
  } catch (error) {
    showAuthNotice("error", "Révocation impossible : " + formatApiError(error));
  }
}

/* API client */

async function apiRequest(path, options) {
  const opts = options || {};
  const method = opts.method || "GET";
  const headers = { Accept: "application/json" };
  if (method !== "GET") {
    headers["Content-Type"] = "application/json";
  }
  let response;
  try {
    response = await fetch(path, {
      method,
      headers,
      cache: "no-store",
      credentials: "same-origin",
      body: method !== "GET" ? JSON.stringify(opts.body === undefined ? {} : opts.body) : undefined,
    });
  } catch (networkError) {
    throw new ApiError(0, "network_error", "Daemon injoignable : " + (networkError && networkError.message ? networkError.message : "erreur réseau"));
  }
  let payload = null;
  const text = await response.text();
  if (text) {
    try {
      payload = JSON.parse(text);
    } catch (_err) {
      payload = null;
    }
  }
  if (!response.ok) {
    let code = "http_error";
    let message = "Erreur HTTP " + response.status;
    if (payload && payload.error && typeof payload.error === "object") {
      if (typeof payload.error.code === "string") {
        code = payload.error.code;
      }
      if (typeof payload.error.message === "string") {
        message = payload.error.message;
      }
    }
    const error = new ApiError(response.status, code, message);
    if (response.status === 401 && opts.handleUnauthorized !== false) {
      handleUnauthorized(error);
    }
    throw error;
  }
  if (payload === null) {
    throw new ApiError(response.status, "invalid_response", "Réponse JSON invalide du daemon.");
  }
  return payload;
}

function apiGet(path) {
  return apiRequest(path, { method: "GET" });
}

async function apiGetText(path) {
  let response;
  try {
    response = await fetch(path, {
      method: "GET",
      headers: { Accept: "application/json" },
      cache: "no-store",
      credentials: "same-origin",
    });
  } catch (networkError) {
    throw new ApiError(0, "network_error", "Daemon injoignable : " + (networkError && networkError.message ? networkError.message : "erreur réseau"));
  }
  const text = await response.text();
  if (!response.ok) {
    let code = "http_error";
    let message = "Erreur HTTP " + response.status;
    if (text) {
      try {
        const payload = JSON.parse(text);
        if (payload && payload.error && typeof payload.error === "object") {
          if (typeof payload.error.code === "string") {
            code = payload.error.code;
          }
          if (typeof payload.error.message === "string") {
            message = payload.error.message;
          }
        }
      } catch (_err) {
        // Keep the generic HTTP message when the error body is not JSON.
      }
    }
    throw new ApiError(response.status, code, message);
  }
  return text;
}

function apiPost(path, body) {
  return apiRequest(path, { method: "POST", body, auth: true });
}

function apiPut(path, body) {
  return apiRequest(path, { method: "PUT", body, auth: true });
}

function apiDelete(path, body) {
  return apiRequest(path, { method: "DELETE", body, auth: true });
}

function formatApiError(error) {
  if (error instanceof ApiError) {
    if (error.status === 0) {
      return error.message;
    }
    return "Erreur " + error.status + " (" + error.code + ") : " + error.message;
  }
  if (error && typeof error.message === "string") {
    return error.message;
  }
  return String(error);
}

function handleUnauthorized(error) {
  state.paired = false;
  renderAuthBadge();
  renderTurnControls();
  const detail = error && error.message ? " (" + error.message + ")" : "";
  const message = "Session non appairée ou expirée (401)" + detail +
    ". Ouvrez « Session » et saisissez un code d'appairage à usage unique.";
  setGlobalStatus(message, "error");
  openAuthDialog(message);
}

function setGlobalStatus(message, kind) {
  els.globalStatus.textContent = message;
  els.globalStatus.className = "banner" + (kind === "error" ? " banner-error" : kind === "ok" ? " banner-ok" : "");
}

/* Bounded interactive tool approvals */

function showApprovalsNotice(kind, text) {
  if (!text) {
    els.approvalsNotice.className = "notice";
    els.approvalsNotice.textContent = "";
    setHidden(els.approvalsNotice, true);
    return;
  }
  els.approvalsNotice.className = "notice" + (kind === "ok" ? " notice-ok" : kind === "error" ? " notice-error" : "");
  els.approvalsNotice.textContent = text;
  setHidden(els.approvalsNotice, false);
}

function formatApprovalCountdown(expiresAt) {
  if (typeof expiresAt !== "number" || !Number.isFinite(expiresAt)) {
    return "expiration inconnue";
  }
  const remaining = Math.max(0, Math.floor(expiresAt - Date.now() / 1000));
  if (remaining <= 0) {
    return "expire maintenant";
  }
  const minutes = Math.floor(remaining / 60);
  const seconds = remaining % 60;
  if (minutes > 0) {
    return "expire dans " + String(minutes) + " min " + String(seconds) + " s";
  }
  return "expire dans " + String(seconds) + " s";
}

function approvalDecisionLabel(decision) {
  if (decision === "approved") {
    return "approuvée";
  }
  if (decision === "expired") {
    return "expirée";
  }
  if (decision === "denied") {
    return "refusée";
  }
  return String(decision || "résolue");
}

function updateApprovalCountdowns() {
  const nodes = els.approvalsList.querySelectorAll("[data-expires-at]");
  for (const node of nodes) {
    const expiresAt = Number(node.dataset.expiresAt);
    if (Number.isFinite(expiresAt)) {
      node.textContent = formatApprovalCountdown(expiresAt);
    }
  }
}

function renderApprovals() {
  if (!els.approvalsList || !els.approvalsSummary) {
    return;
  }
  clear(els.approvalsList);
  const approvals = state.approvals;
  if (approvals.error) {
    els.approvalsSummary.textContent = "Approbations en attente indisponibles.";
  } else if (approvals.loaded) {
    const limit = approvals.maxPending ? " / max " + String(approvals.maxPending) : "";
    els.approvalsSummary.textContent = approvals.items.length
      ? String(approvals.items.length) + " demande(s) en attente" + limit + "."
      : "Aucune approbation en attente.";
  } else {
    els.approvalsSummary.textContent = "Chargement des approbations…";
  }
  if (approvals.error) {
    appendNotice(els.approvalsList, approvals.error, "error-box");
    return;
  }
  if (!approvals.loaded && approvals.loading) {
    appendNotice(els.approvalsList, "Chargement des approbations…", "muted");
    return;
  }
  if (!approvals.items.length) {
    appendNotice(els.approvalsList, "Aucune demande d'approbation en attente.", "muted");
    return;
  }
  for (const item of approvals.items) {
    const card = el("article", "approval-card");
    const head = el("div", "approval-card-head");
    const toolName = typeof item.tool_name === "string" && item.tool_name ? item.tool_name : "?";
    head.appendChild(el("h3", "", "Outil « " + toolName + " »"));
    head.appendChild(el("span", "badge status-warn", "En attente"));
    card.appendChild(head);
    card.appendChild(el("p", "approval-meta", "Session : " + (typeof item.session_id === "string" && item.session_id ? item.session_id : "—")));
    const rawArgs = typeof item.arguments_json === "string" ? item.arguments_json : stringifyValue(item.arguments_json);
    card.appendChild(el("pre", "text-block approval-args", truncate(rawArgs, 600)));
    const meta = el("p", "approval-meta");
    meta.appendChild(document.createTextNode("Créée " + formatTime(item.created_at) + " · "));
    const countdown = el("span", "approval-countdown", formatApprovalCountdown(item.expires_at));
    countdown.dataset.expiresAt = String(item.expires_at);
    meta.appendChild(countdown);
    card.appendChild(meta);
    const actions = el("div", "form-actions approval-actions");
    const deciding = state.approvalsDeciding.has(item.id);
    const approveButton = el("button", "", "Approuver");
    approveButton.type = "button";
    approveButton.disabled = !state.paired || deciding;
    approveButton.setAttribute("aria-label", "Approuver l'outil " + toolName);
    approveButton.addEventListener("click", function () {
      decideApproval(item.id, "approve");
    });
    const denyButton = el("button", "danger", "Refuser");
    denyButton.type = "button";
    denyButton.disabled = !state.paired || deciding;
    denyButton.setAttribute("aria-label", "Refuser l'outil " + toolName);
    denyButton.addEventListener("click", function () {
      decideApproval(item.id, "deny");
    });
    actions.appendChild(approveButton);
    actions.appendChild(denyButton);
    card.appendChild(actions);
    if (!state.paired) {
      card.appendChild(el("p", "muted small", "Appairage requis pour approuver ou refuser."));
    }
    els.approvalsList.appendChild(card);
  }
  updateApprovalCountdowns();
}

async function loadApprovals(quiet) {
  state.approvals.loading = true;
  renderApprovals();
  try {
    const data = await apiGet("/v1/approvals");
    const rows = Array.isArray(data.approvals) ? data.approvals : [];
    state.approvals.items = rows.filter(function (item) {
      return item && typeof item.id === "string";
    });
    state.approvals.maxPending = typeof data.max_pending === "number" ? data.max_pending : null;
    state.approvals.timeoutSecs = typeof data.timeout_secs === "number" ? data.timeout_secs : null;
    state.approvals.loading = false;
    state.approvals.loaded = true;
    state.approvals.error = null;
    renderApprovals();
    if (!quiet && !state.approvals.items.length) {
      showApprovalsNotice("", "");
    }
  } catch (error) {
    state.approvals.loading = false;
    state.approvals.loaded = true;
    state.approvals.error = formatApiError(error);
    renderApprovals();
    if (!quiet) {
      showApprovalsNotice("error", "Chargement des approbations impossible : " + state.approvals.error);
    }
  }
}

async function decideApproval(id, decision) {
  if (!id) {
    return;
  }
  if (!state.paired) {
    showApprovalsNotice("error", "Une session appairée est requise pour approuver ou refuser un outil.");
    renderApprovals();
    return;
  }
  if (state.approvalsDeciding.has(id)) {
    return;
  }
  const item = state.approvals.items.find(function (entry) { return entry.id === id; });
  const toolName = item && typeof item.tool_name === "string" && item.tool_name ? item.tool_name : "outil";
  const action = decision === "approve" ? "approve" : "deny";
  state.approvalsDeciding.add(id);
  renderApprovals();
  try {
    const result = await apiPost("/v1/approvals/" + encodeURIComponent(id) + "/" + action, {});
    const label = result && result.decision === "approved" ? "approuvée" : "refusée";
    state.approvals.items = state.approvals.items.filter(function (entry) { return entry.id !== id; });
    showApprovalsNotice("ok", "Demande pour « " + toolName + " » " + label + ".");
  } catch (error) {
    showApprovalsNotice("error", "Décision impossible : " + formatApiError(error));
    await loadApprovals(true);
  } finally {
    state.approvalsDeciding.delete(id);
    renderApprovals();
  }
}

function handleApprovalStreamEvent(event) {
  if (event.type === "tool_approval_requested") {
    const id = typeof event.approval_id === "string" ? event.approval_id : "";
    if (!id) {
      return;
    }
    const exists = state.approvals.items.some(function (item) { return item.id === id; });
    if (!exists) {
      state.approvals.items.push({
        id,
        session_id: typeof event.session_id === "string" ? event.session_id : "",
        tool_name: typeof event.tool_name === "string" ? event.tool_name : "",
        arguments_json: typeof event.arguments_json === "string" ? event.arguments_json : "",
        created_at: typeof event.created_at === "number" ? event.created_at : Math.floor(Date.now() / 1000),
        expires_at: typeof event.expires_at === "number" ? event.expires_at : Math.floor(Date.now() / 1000) + 120,
      });
      state.approvals.items.sort(function (left, right) {
        return (left.created_at || 0) - (right.created_at || 0) || String(left.id).localeCompare(String(right.id));
      });
    }
    state.approvals.loaded = true;
    state.approvals.error = null;
    renderApprovals();
    return;
  }
  if (event.type === "tool_approval_resolved") {
    const id = typeof event.approval_id === "string" ? event.approval_id : "";
    if (!id) {
      return;
    }
    const item = state.approvals.items.find(function (entry) { return entry.id === id; });
    state.approvals.items = state.approvals.items.filter(function (entry) { return entry.id !== id; });
    state.approvalsDeciding.delete(id);
    const toolName = item && typeof item.tool_name === "string" && item.tool_name
      ? item.tool_name
      : (typeof event.tool_name === "string" && event.tool_name ? event.tool_name : "outil");
    const decision = typeof event.decision === "string" ? event.decision : "denied";
    showApprovalsNotice(decision === "approved" ? "ok" : "", "Demande pour « " + toolName + " » " + approvalDecisionLabel(decision) + ".");
    renderApprovals();
  }
}

/* View and session tab switching */

function setView(view) {
  if (!els.views[view]) {
    return;
  }
  state.view = view;
  for (const tab of els.viewTabs) {
    const selected = tab.dataset.view === view;
    tab.setAttribute("aria-selected", selected ? "true" : "false");
    tab.tabIndex = selected ? 0 : -1;
  }
  for (const name of Object.keys(els.views)) {
    els.views[name].hidden = name !== view;
  }
  if (view === "tasks") {
    loadTasks();
    if (state.selectedTaskId) {
      loadTaskDetail(state.selectedTaskId);
    }
  } else if (view === "health") {
    loadHealth();
    loadAudit();
  } else if (view === "team") {
    loadTeam();
  } else if (view === "planning") {
    loadPlanning();
  } else if (view === "settings") {
    loadSettings();
  } else if (view === "permissions") {
    loadPermissions();
  } else if (view === "quota") {
    loadDrivers();
  } else if (view === "memory") {
    loadMemory();
  }
}

function setSessionTab(tab) {
  if (!els.sessionPanels[tab]) {
    return;
  }
  state.sessionTab = tab;
  for (const button of els.sessionTabs) {
    const selected = button.dataset.sessionTab === tab;
    button.setAttribute("aria-selected", selected ? "true" : "false");
    button.tabIndex = selected ? 0 : -1;
  }
  for (const name of Object.keys(els.sessionPanels)) {
    els.sessionPanels[name].hidden = name !== tab;
  }
  if (!state.selectedSessionId) {
    return;
  }
  if (tab === "archive") {
    ensureArchiveLoaded();
  } else if (tab === "metrics") {
    ensureMetricsLoaded();
  }
}

/* Sessions and chat */

async function loadSessions(reset, quiet) {
  if (reset) {
    state.sessions = [];
    state.sessionsNextBefore = null;
  }
  let path = "/v1/sessions?limit=50";
  if (!reset && state.sessionsNextBefore) {
    path += "&before=" + encodeURIComponent(state.sessionsNextBefore);
  }
  try {
    const data = await apiGet(path);
    const rows = Array.isArray(data.sessions) ? data.sessions : [];
    if (reset) {
      state.sessions = rows;
    } else {
      const known = new Set(state.sessions.map(function (item) { return item.id; }));
      for (const row of rows) {
        if (!known.has(row.id)) {
          state.sessions.push(row);
        }
      }
    }
    state.sessionsNextBefore = data.next_before || null;
    state.sessionsLoaded = true;
    renderSessions();
    if (!quiet) {
      setGlobalStatus(rows.length ? "Sessions chargées." : "Aucune session enregistrée.", "ok");
    }
    if (!state.selectedSessionId && state.sessions.length > 0 && !state.sessionsLoadedOnce) {
      state.sessionsLoadedOnce = true;
      selectSession(state.sessions[0].id);
    }
  } catch (error) {
    state.sessionsLoaded = true;
    clear(els.sessionsList);
    appendNotice(els.sessionsList, formatApiError(error), "error-box");
    if (!quiet) {
      setGlobalStatus("Impossible de charger les sessions : " + formatApiError(error), "error");
    }
  }
}

function sessionDisplayTitle(session) {
  if (session && typeof session.title === "string" && session.title.trim()) {
    return session.title;
  }
  return session && session.id ? session.id : "Session sans identifiant";
}

function renderSessions() {
  clear(els.sessionsList);
  if (!state.sessions.length) {
    appendNotice(els.sessionsList, state.sessionsLoaded ? "Aucune session enregistrée." : "Chargement…", "muted");
  }
  for (const session of state.sessions) {
    const button = el("button", "session-item");
    button.type = "button";
    button.setAttribute("aria-pressed", session.id === state.selectedSessionId ? "true" : "false");
    const title = sessionDisplayTitle(session);
    button.appendChild(el("span", "session-item-title", title));
    if (typeof session.title === "string" && session.title.trim() && session.id) {
      button.appendChild(el("span", "session-item-meta", session.id));
    }
    const meta = String(session.message_count === undefined ? 0 : session.message_count) +
      " message(s) · " + String(session.archived_count === undefined ? 0 : session.archived_count) +
      " archivé(s) · " + formatTime(session.updated_at);
    button.appendChild(el("span", "session-item-meta", meta));
    button.addEventListener("click", function () {
      selectSession(session.id);
    });
    els.sessionsList.appendChild(button);
  }
  setHidden(els.sessionsMore, !state.sessionsNextBefore);
}

function selectSession(sessionId) {
  if (!sessionId) {
    return;
  }
  state.selectedSessionId = sessionId;
  state.sessionDetail = null;
  state.sessionDetailError = null;
  state.sessionDetailLoading = true;
  state.turnNotice = null;
  state.archive = { sessionId: null, turns: [], nextBefore: null, loaded: false, loading: false, error: null };
  state.metrics = { sessionId: null, rows: null, loading: false, error: null };
  renderSessions();
  renderSessionHeader();
  renderMessages();
  renderArchive();
  renderMetrics();
  renderLiveTurn();
  renderTurnNotice();
  renderTurnControls();
  setSessionTab("messages");
  loadSessionDetail(sessionId);
}

function renderSessionHeader() {
  const sessionId = state.selectedSessionId;
  clear(els.sessionDetailTitle);
  clear(els.sessionMeta);
  if (!sessionId) {
    els.sessionDetailTitle.textContent = "Session";
    els.sessionMeta.textContent = "Aucune session sélectionnée";
    return;
  }
  const detail = state.sessionDetail;
  const meta = detail && detail.session ? detail.session : null;
  const title = meta && typeof meta.title === "string" && meta.title.trim() ? meta.title : sessionId;
  els.sessionDetailTitle.textContent = title;
  let text = "id : " + sessionId;
  if (meta) {
    text += " · créée " + formatTime(meta.created_at) + " · mise à jour " + formatTime(meta.updated_at);
  }
  els.sessionMeta.textContent = text;
}

async function loadSessionDetail(sessionId) {
  const seq = ++detailRequestSeq;
  if (state.selectedSessionId === sessionId) {
    state.sessionDetailLoading = true;
    state.sessionDetailError = null;
    renderMessages();
  }
  try {
    const detail = await apiGet("/v1/sessions/" + encodeURIComponent(sessionId));
    if (seq !== detailRequestSeq || state.selectedSessionId !== sessionId) {
      return null;
    }
    state.sessionDetail = detail;
    state.sessionDetailError = null;
    state.sessionDetailLoading = false;
    renderSessionHeader();
    renderMessages();
    return null;
  } catch (error) {
    if (seq !== detailRequestSeq || state.selectedSessionId !== sessionId) {
      return null;
    }
    state.sessionDetail = null;
    state.sessionDetailError = formatApiError(error);
    state.sessionDetailLoading = false;
    renderMessages();
    return state.sessionDetailError;
  }
}

function renderMessages() {
  clear(els.sessionMessages);
  if (!state.selectedSessionId) {
    appendNotice(els.sessionMessages, "Sélectionnez une session ou créez-en une nouvelle.", "muted");
    return;
  }
  if (state.sessionDetailLoading) {
    appendNotice(els.sessionMessages, "Chargement des messages…", "muted");
    return;
  }
  if (state.sessionDetailError) {
    appendNotice(els.sessionMessages, state.sessionDetailError, "error-box");
    return;
  }
  const detail = state.sessionDetail;
  if (!detail || !detail.session || detail.session.id !== state.selectedSessionId) {
    appendNotice(els.sessionMessages, "Chargement des messages…", "muted");
    return;
  }
  const messages = Array.isArray(detail.messages) ? detail.messages : [];
  if (!messages.length) {
    appendNotice(els.sessionMessages, "Aucun message dans cette session.", "muted");
    return;
  }
  for (const message of messages) {
    const article = el("article", "message message-" + roleClass(message.role));
    article.appendChild(el("span", "message-role", roleLabel(message.role) + " · " + formatTime(message.created_at)));
    article.appendChild(el("p", "message-content", typeof message.content === "string" ? message.content : stringifyValue(message.content)));
    els.sessionMessages.appendChild(article);
  }
}

function activeTurnForSelected() {
  if (!state.selectedSessionId) {
    return null;
  }
  return state.activeTurns.get(state.selectedSessionId) || null;
}

function renderLiveTurn() {
  const turn = activeTurnForSelected();
  if (!turn) {
    setHidden(els.liveTurn, true);
    clear(els.liveTurnEvents);
    els.liveTurnStatus.textContent = "";
    els.liveTurnAnswer.textContent = "";
    setHidden(els.liveTurnAnswerWrap, true);
    return;
  }
  setHidden(els.liveTurn, false);
  els.liveTurnStatus.textContent = turn.status;
  clear(els.liveTurnEvents);
  for (const line of turn.events) {
    els.liveTurnEvents.appendChild(el("li", "", line));
  }
  const hasAnswer = typeof turn.answer === "string" && turn.answer.length > 0;
  setHidden(els.liveTurnAnswerWrap, !hasAnswer);
  els.liveTurnAnswer.textContent = hasAnswer ? turn.answer : "";
}

function renderTurnNotice() {
  const notice = state.turnNotice;
  if (!notice || notice.sessionId !== state.selectedSessionId) {
    els.turnNotice.hidden = true;
    els.turnNotice.textContent = "";
    els.turnNotice.className = "notice";
    return;
  }
  els.turnNotice.hidden = false;
  els.turnNotice.className = "notice" + (notice.kind === "ok" ? " notice-ok" : notice.kind === "error" ? " notice-error" : "");
  els.turnNotice.textContent = notice.text;
}

function setTurnNotice(sessionId, kind, text) {
  state.turnNotice = { sessionId, kind, text };
  renderTurnNotice();
}

function renderTurnControls() {
  const hasSession = Boolean(state.selectedSessionId);
  const turn = activeTurnForSelected();
  const stopped = Boolean(state.emergencyStopped);
  els.promptInput.disabled = !hasSession || stopped;
  els.promptSubmit.disabled = !hasSession || Boolean(turn) || stopped;
  els.promptStop.disabled = !hasSession || !turn || Boolean(turn.interrupting);
  els.taskSubmit.disabled = stopped;
  if (stopped) {
    els.turnHint.textContent = "Arrêt d'urgence actif : les nouveaux tours et tâches sont refusés jusqu'à réinitialisation.";
  } else if (!hasSession) {
    els.turnHint.textContent = "Sélectionnez ou créez une session pour discuter.";
  } else if (!state.paired) {
    els.turnHint.textContent = "Une session appairée (cookie HttpOnly) est requise pour envoyer un message ou arrêter un tour ; la lecture reste ouverte.";
  } else if (turn) {
    els.turnHint.textContent = "Tour en cours : « Arrêter » demande l'interruption immédiate.";
  } else {
    els.turnHint.textContent = "Entrée pour envoyer, Maj+Entrée pour un saut de ligne.";
  }
}

async function submitNewSession(event) {
  event.preventDefault();
  const title = els.newSessionTitle.value.trim();
  els.newSessionSubmit.disabled = true;
  try {
    const body = title ? { title } : {};
    const data = await apiPost("/v1/sessions", body);
    const session = data && data.session ? data.session : null;
    if (!session || !session.id) {
      throw new ApiError(200, "invalid_response", "Réponse de création de session invalide.");
    }
    els.newSessionTitle.value = "";
    setGlobalStatus("Session créée : " + session.id, "ok");
    await loadSessions(true, true);
    selectSession(session.id);
  } catch (error) {
    setGlobalStatus("Création de session impossible : " + formatApiError(error), "error");
  } finally {
    els.newSessionSubmit.disabled = false;
  }
}

function appendTurnEvent(turn, line) {
  turn.events.push(line);
  if (turn.events.length > MAX_TURN_EVENTS) {
    turn.events.splice(0, turn.events.length - MAX_TURN_EVENTS);
  }
}

function applyTurnEvent(turn, event) {
  if (!turn || !event || typeof event !== "object") {
    return;
  }
  const toolName = typeof event.tool_name === "string" ? event.tool_name : "outil";
  switch (event.type) {
    case "turn_started":
      turn.status = "Tour démarré, en attente du modèle…";
      appendTurnEvent(turn, "Tour démarré");
      break;
    case "tool_started":
      turn.status = "Outil « " + toolName + " » en cours…";
      appendTurnEvent(turn, "Outil « " + toolName + " » démarré · arguments : " + truncate(event.arguments_json, 400));
      break;
    case "tool_completed": {
      const vault = event.vault_id ? " · vault " + String(event.vault_id) : "";
      appendTurnEvent(
        turn,
        "Outil « " + toolName + " » terminé en " + formatDuration(event.duration_ms) +
          " · " + String(event.sent_chars) + "/" + String(event.raw_chars) + " caractères envoyés au LLM" + vault
      );
      turn.status = "Outil « " + toolName + " » terminé";
      break;
    }
    case "scratchpad_purged":
      appendTurnEvent(turn, "Scratchpad purgé (" + String(event.entries_cleared) + " entrée(s))");
      break;
    case "history_compacted":
      appendTurnEvent(turn, "Historique compacté (" + String(event.removed) + " retiré(s), " + String(event.kept) + " conservé(s))");
      break;
    case "tool_budget_exhausted":
      appendTurnEvent(turn, "Budget d'outils épuisé (" + String(event.calls_used) + " appel(s)) : synthèse forcée");
      turn.status = "Budget d'outils épuisé, synthèse en cours…";
      break;
    case "turn_completed":
      turn.answer = typeof event.final_answer === "string" ? event.final_answer : "";
      turn.completed = true;
      turn.status = "Tour terminé.";
      appendTurnEvent(turn, "Tour terminé (réponse reçue)");
      break;
    case "turn_interrupted":
      turn.interrupted = true;
      turn.status = "Tour interrompu.";
      appendTurnEvent(turn, "Tour interrompu");
      break;
    case "tool_approval_requested":
      turn.status = "Approbation requise pour « " + toolName + " »…";
      appendTurnEvent(turn, "Approbation demandée pour « " + toolName + " » · arguments : " + truncate(event.arguments_json, 200));
      break;
    case "tool_approval_resolved":
      turn.status = "Approbation « " + toolName + " » " + approvalDecisionLabel(event.decision) + "";
      appendTurnEvent(turn, "Approbation « " + toolName + " » " + approvalDecisionLabel(event.decision) + (event.reason ? " · " + truncate(event.reason, 160) : ""));
      break;
    default:
      appendTurnEvent(turn, "Événement : " + String(event.type));
      break;
  }
  if (state.selectedSessionId === turn.sessionId) {
    renderLiveTurn();
  }
}

async function submitPrompt(event) {
  if (event) {
    event.preventDefault();
  }
  const sessionId = state.selectedSessionId;
  if (!sessionId) {
    return;
  }
  if (state.activeTurns.has(sessionId)) {
    return;
  }
  const prompt = els.promptInput.value;
  if (!prompt.trim()) {
    setTurnNotice(sessionId, "error", "Le message ne peut pas être vide.");
    return;
  }
  if (!state.paired) {
    handleUnauthorized(new ApiError(0, "missing_session", "Session non appairée."));
    renderTurnControls();
    return;
  }
  const turn = {
    sessionId,
    prompt,
    status: "Envoi du tour…",
    events: [],
    answer: null,
    completed: false,
    interrupted: false,
    interrupting: false,
  };
  state.activeTurns.set(sessionId, turn);
  state.turnNotice = null;
  els.promptInput.value = "";
  renderLiveTurn();
  renderTurnNotice();
  renderTurnControls();
  try {
    const result = await apiPost("/v1/sessions/" + encodeURIComponent(sessionId) + "/turns", { prompt });
    if (turn.answer === null && result && typeof result.answer === "string") {
      turn.answer = result.answer;
    }
    if (!turn.completed) {
      turn.status = "Tour terminé.";
    }
    const summary = result && result.metrics ? result.metrics : null;
    const tokenText = summary ? " · " + String(summary.prompt_tokens) + "+" + String(summary.completion_tokens) + " tokens" : "";
    setTurnNotice(sessionId, "ok", "Réponse reçue" + tokenText + ".");
    const detailError = await loadSessionDetail(sessionId);
    if (detailError && typeof turn.answer === "string" && turn.answer.length > 0) {
      setTurnNotice(sessionId, "error", detailError + " — Réponse reçue : " + turn.answer);
    }
    await loadSessions(false, true);
    if (state.selectedSessionId === sessionId && state.sessionTab === "archive") {
      loadArchive(sessionId, null, true);
    }
    if (state.selectedSessionId === sessionId && state.sessionTab === "metrics") {
      loadMetrics(sessionId);
    }
  } catch (error) {
    if (error instanceof ApiError && error.code === "interrupted") {
      turn.status = "Tour interrompu.";
      setTurnNotice(sessionId, "warn", "Tour interrompu (" + error.status + " " + error.code + ") : " + error.message);
    } else {
      turn.status = "Échec du tour.";
      setTurnNotice(sessionId, "error", "Échec du tour : " + formatApiError(error));
    }
    await loadSessionDetail(sessionId);
  } finally {
    if (state.activeTurns.get(sessionId) === turn) {
      state.activeTurns.delete(sessionId);
    }
    renderLiveTurn();
    renderTurnControls();
  }
}

async function stopActiveTurn() {
  const sessionId = state.selectedSessionId;
  const turn = activeTurnForSelected();
  if (!sessionId || !turn || turn.interrupting) {
    return;
  }
  turn.status = "Arrêt demandé…";
  turn.interrupting = true;
  appendTurnEvent(turn, "Arrêt demandé par l'utilisateur");
  setTurnNotice(sessionId, "warn", "Arrêt demandé, en attente de l'interruption…");
  renderLiveTurn();
  renderTurnControls();
  try {
    const result = await apiPost("/v1/sessions/" + encodeURIComponent(sessionId) + "/interrupt", {});
    if (result && result.interrupted) {
      turn.status = "Interruption demandée…";
      setTurnNotice(sessionId, "warn", "Interruption demandée : le tour va s'arrêter.");
    } else {
      turn.status = "Tour en cours…";
      setTurnNotice(sessionId, "warn", "Aucun tour actif à interrompre pour cette session.");
    }
  } catch (error) {
    turn.status = state.activeTurns.has(sessionId) ? "Tour en cours…" : turn.status;
    setTurnNotice(sessionId, "error", "Arrêt impossible : " + formatApiError(error));
  } finally {
    turn.interrupting = false;
    renderLiveTurn();
    renderTurnControls();
  }
}

/* Archive and metrics read views */

function ensureArchiveLoaded() {
  const sessionId = state.selectedSessionId;
  if (!sessionId) {
    renderArchive();
    return;
  }
  if (state.archive.sessionId !== sessionId || !state.archive.loaded) {
    loadArchive(sessionId, null, true);
  } else {
    renderArchive();
  }
}

async function loadArchive(sessionId, before, replace) {
  if (!sessionId) {
    return;
  }
  const seq = ++archiveRequestSeq;
  if (replace) {
    state.archive = { sessionId, turns: [], nextBefore: null, loaded: false, loading: true, error: null };
  } else {
    state.archive = {
      sessionId,
      turns: state.archive.sessionId === sessionId ? state.archive.turns : [],
      nextBefore: state.archive.sessionId === sessionId ? state.archive.nextBefore : null,
      loaded: state.archive.sessionId === sessionId ? state.archive.loaded : false,
      loading: true,
      error: null,
    };
  }
  renderArchive();
  let path = "/v1/sessions/" + encodeURIComponent(sessionId) + "/archive?limit=20";
  if (before !== null && before !== undefined) {
    path += "&before=" + encodeURIComponent(String(before));
  }
  try {
    const data = await apiGet(path);
    if (seq !== archiveRequestSeq || state.selectedSessionId !== sessionId) {
      return;
    }
    const rows = Array.isArray(data.archived_turns) ? data.archived_turns : [];
    const base = replace || state.archive.sessionId !== sessionId ? [] : state.archive.turns;
    state.archive = {
      sessionId,
      turns: base.concat(rows),
      nextBefore: data.next_before === undefined ? null : data.next_before,
      loaded: true,
      loading: false,
      error: null,
    };
    renderArchive();
  } catch (error) {
    if (seq !== archiveRequestSeq || state.selectedSessionId !== sessionId) {
      return;
    }
    state.archive = { sessionId, turns: [], nextBefore: null, loaded: true, loading: false, error: formatApiError(error) };
    renderArchive();
  }
}

function renderArchive() {
  clear(els.archiveContent);
  if (!state.selectedSessionId) {
    appendNotice(els.archiveContent, "Sélectionnez une session pour lire ses archives.", "muted");
    setHidden(els.archiveMore, true);
    return;
  }
  const archive = state.archive;
  if (archive.sessionId !== state.selectedSessionId) {
    appendNotice(els.archiveContent, "Ouvrez l'onglet Archives pour charger les tours archivés.", "muted");
    setHidden(els.archiveMore, true);
    return;
  }
  if (archive.error) {
    appendNotice(els.archiveContent, archive.error, "error-box");
    setHidden(els.archiveMore, true);
    return;
  }
  if (archive.loading && !archive.turns.length) {
    appendNotice(els.archiveContent, "Chargement des archives…", "muted");
    setHidden(els.archiveMore, true);
    return;
  }
  if (!archive.turns.length) {
    appendNotice(els.archiveContent, "Aucun tour archivé pour cette session.", "muted");
    setHidden(els.archiveMore, true);
    return;
  }
  for (const turn of archive.turns) {
    const card = el("article", "step-item");
    const head = el("div", "step-head");
    head.appendChild(el("span", "", "Tour archivé #" + String(turn.turn_index)));
    head.appendChild(el("span", "muted small", formatTime(turn.created_at)));
    card.appendChild(head);
    const details = el("details");
    details.appendChild(el("summary", "", "Payload archivé (hors contexte)"));
    details.appendChild(el("pre", "text-block", stringifyValue(turn.payload)));
    card.appendChild(details);
    els.archiveContent.appendChild(card);
  }
  if (archive.loading) {
    appendNotice(els.archiveContent, "Chargement de la suite…", "muted");
  }
  setHidden(els.archiveMore, archive.nextBefore === null || archive.nextBefore === undefined || archive.loading);
}

function ensureMetricsLoaded() {
  const sessionId = state.selectedSessionId;
  if (!sessionId) {
    renderMetrics();
    return;
  }
  if (state.metrics.sessionId !== sessionId || state.metrics.rows === null) {
    loadMetrics(sessionId);
  } else {
    renderMetrics();
  }
}

async function loadMetrics(sessionId) {
  if (!sessionId) {
    return;
  }
  const seq = ++metricsRequestSeq;
  state.metrics = { sessionId, rows: null, loading: true, error: null };
  renderMetrics();
  try {
    const data = await apiGet("/v1/sessions/" + encodeURIComponent(sessionId) + "/metrics?limit=50");
    if (seq !== metricsRequestSeq || state.selectedSessionId !== sessionId) {
      return;
    }
    state.metrics = { sessionId, rows: Array.isArray(data.metrics) ? data.metrics : [], loading: false, error: null };
    renderMetrics();
  } catch (error) {
    if (seq !== metricsRequestSeq || state.selectedSessionId !== sessionId) {
      return;
    }
    state.metrics = { sessionId, rows: null, loading: false, error: formatApiError(error) };
    renderMetrics();
  }
}

function metricValue(summary, key) {
  if (!summary || typeof summary !== "object") {
    return "—";
  }
  const value = summary[key];
  return value === undefined || value === null ? "—" : String(value);
}

function renderMetrics() {
  clear(els.metricsContent);
  if (!state.selectedSessionId) {
    appendNotice(els.metricsContent, "Sélectionnez une session pour lire ses métriques.", "muted");
    return;
  }
  const metrics = state.metrics;
  if (metrics.sessionId !== state.selectedSessionId) {
    appendNotice(els.metricsContent, "Ouvrez l'onglet Métriques pour charger les métriques.", "muted");
    return;
  }
  if (metrics.error) {
    appendNotice(els.metricsContent, metrics.error, "error-box");
    return;
  }
  if (metrics.loading) {
    appendNotice(els.metricsContent, "Chargement des métriques…", "muted");
    return;
  }
  const rows = Array.isArray(metrics.rows) ? metrics.rows : [];
  if (!rows.length) {
    appendNotice(els.metricsContent, "Aucune métrique persistée pour cette session.", "muted");
    return;
  }
  const scroll = el("div", "table-scroll");
  const table = el("table", "data-table");
  const thead = el("thead");
  const headerRow = el("tr");
  for (const label of ["Tour", "Date", "Tokens P/C/T", "Cache", "Outils", "Chars envoyés/bruts", "Rust", "LLM", "Compactions"]) {
    headerRow.appendChild(el("th", "", label));
  }
  thead.appendChild(headerRow);
  table.appendChild(thead);
  const tbody = el("tbody");
  for (const row of rows) {
    const summary = row.summary;
    const tr = el("tr");
    tr.appendChild(el("td", "", "#" + String(row.turn_index)));
    tr.appendChild(el("td", "", formatTime(row.created_at)));
    tr.appendChild(el("td", "", metricValue(summary, "prompt_tokens") + " / " + metricValue(summary, "completion_tokens") + " / " + metricValue(summary, "total_tokens")));
    tr.appendChild(el("td", "", metricValue(summary, "cached_tokens")));
    tr.appendChild(el("td", "", metricValue(summary, "tool_calls_count")));
    tr.appendChild(el("td", "", metricValue(summary, "sent_tool_chars") + " / " + metricValue(summary, "raw_tool_chars")));
    tr.appendChild(el("td", "", formatDuration(summary ? summary.tool_rust_ms : null)));
    tr.appendChild(el("td", "", formatDuration(summary ? summary.llm_ms : null)));
    tr.appendChild(el("td", "", metricValue(summary, "history_compactions")));
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  scroll.appendChild(table);
  els.metricsContent.appendChild(scroll);
}

/* Tasks view */

// Mobile entry point: one gesture opens the tasks view and focuses the launch
// form, so task creation stays reachable in at most two gestures on small screens.
function openTaskLaunch() {
  setView("tasks");
  if (els.taskForm && typeof els.taskForm.scrollIntoView === "function") {
    els.taskForm.scrollIntoView({ block: "start", behavior: "smooth" });
  }
  if (els.taskInput && typeof els.taskInput.focus === "function") {
    els.taskInput.focus();
  }
}

async function loadTasks() {
  try {
    const data = await apiGet("/v1/tasks?limit=50");
    state.tasks = Array.isArray(data.tasks) ? data.tasks : [];
    state.tasksLoaded = true;
    renderTasksList();
    if (state.selectedTaskId) {
      const found = state.tasks.find(function (task) { return task.task_id === state.selectedTaskId; });
      if (found && state.selectedTask && state.selectedTask.task_id === found.task_id) {
        // Keep the detailed report already displayed; the next detail load refreshes it.
      }
    }
  } catch (error) {
    state.tasksLoaded = true;
    clear(els.tasksList);
    appendNotice(els.tasksList, formatApiError(error), "error-box");
  }
}

function renderTasksList() {
  clear(els.tasksList);
  if (!state.tasks.length) {
    appendNotice(els.tasksList, state.tasksLoaded ? "Aucune tâche enregistrée." : "Chargement…", "muted");
    return;
  }
  for (const task of state.tasks) {
    const button = el("button", "task-item");
    button.type = "button";
    button.setAttribute("aria-pressed", task.task_id === state.selectedTaskId ? "true" : "false");
    const titleRow = el("span", "task-item-title");
    titleRow.appendChild(document.createTextNode(String(task.task_id || "tâche sans id") + " "));
    titleRow.appendChild(statusBadge(task.status));
    button.appendChild(titleRow);
    button.appendChild(el("span", "task-item-meta", "session " + String(task.session_id || "—") + " · maj " + formatTime(task.updated_at)));
    button.addEventListener("click", function () {
      selectTask(task.task_id);
    });
    els.tasksList.appendChild(button);
  }
}

function selectTask(taskId) {
  if (!taskId) {
    return;
  }
  state.selectedTaskId = taskId;
  state.selectedTask = null;
  state.taskDetailError = null;
  renderTasksList();
  loadTaskDetail(taskId);
}

async function loadTaskDetail(taskId) {
  const seq = ++taskDetailRequestSeq;
  state.taskDetailLoading = true;
  state.taskDetailError = null;
  if (!state.selectedTask || state.selectedTask.task_id !== taskId) {
    state.selectedTask = null;
  }
  renderTaskDetail();
  try {
    const data = await apiGet("/v1/tasks/" + encodeURIComponent(taskId));
    if (seq !== taskDetailRequestSeq || state.selectedTaskId !== taskId) {
      return;
    }
    state.selectedTask = data && data.task ? data.task : null;
    state.taskDetailError = state.selectedTask ? null : "Réponse de tâche invalide.";
    state.taskDetailLoading = false;
    renderTaskDetail();
  } catch (error) {
    if (seq !== taskDetailRequestSeq || state.selectedTaskId !== taskId) {
      return;
    }
    state.selectedTask = null;
    state.taskDetailError = formatApiError(error);
    state.taskDetailLoading = false;
    renderTaskDetail();
  }
}

function appendKv(grid, label, value) {
  grid.appendChild(el("dt", "", label));
  grid.appendChild(el("dd", "", value === undefined || value === null || value === "" ? "—" : String(value)));
}

function safeHttpUrl(value) {
  if (typeof value !== "string" || !value.trim()) {
    return null;
  }
  try {
    const parsed = new URL(value);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") {
      return parsed.href;
    }
  } catch (_err) {
    return null;
  }
  return null;
}

function renderTaskDetail() {
  clear(els.taskDetail);
  if (state.taskDetailError) {
    appendNotice(els.taskDetail, state.taskDetailError, "error-box");
    return;
  }
  if (state.taskDetailLoading && !state.selectedTask) {
    appendNotice(els.taskDetail, "Chargement de la tâche…", "muted");
    return;
  }
  const task = state.selectedTask;
  if (!task) {
    appendNotice(els.taskDetail, "Sélectionnez une tâche pour suivre ses étapes, ses tests et sa PR.", "muted");
    return;
  }
  const report = task.report && typeof task.report === "object" ? task.report : {};
  const errorStep = report.error_step;
  const errorText = report.error;
  const effectiveStatus = report.status || task.status;

  const head = el("div", "form-actions");
  head.appendChild(statusBadge(effectiveStatus));
  if (task.status && task.status !== effectiveStatus) {
    head.appendChild(statusBadge(task.status));
  }
  if (state.taskDetailLoading) {
    head.appendChild(el("span", "muted small", "Actualisation…"));
  }
  els.taskDetail.appendChild(head);

  if (errorStep || errorText) {
    const box = el("div", "error-box");
    box.setAttribute("role", "alert");
    let text = "Échec";
    if (errorStep) {
      text += " à l'étape « " + String(errorStep) + " »";
    }
    if (errorText) {
      text += " : " + String(errorText);
    } else {
      text += ".";
    }
    box.textContent = text;
    els.taskDetail.appendChild(box);
  }

  const grid = el("dl", "kv-grid");
  appendKv(grid, "Identifiant", task.task_id);
  appendKv(grid, "Session", task.session_id);
  appendKv(grid, "Statut", effectiveStatus);
  appendKv(grid, "Créée", formatTime(task.created_at));
  appendKv(grid, "Mise à jour", formatTime(task.updated_at));
  if (report.schema_version !== undefined) {
    appendKv(grid, "Schéma", report.schema_version);
  }
  if (report.duration_ms !== undefined) {
    appendKv(grid, "Durée", formatDuration(report.duration_ms));
  }
  if (report.tokens && typeof report.tokens === "object") {
    const tokens = report.tokens;
    appendKv(
      grid,
      "Tokens",
      "prompt " + String(tokens.prompt === undefined ? "—" : tokens.prompt) +
        " · complétion " + String(tokens.completion === undefined ? "—" : tokens.completion) +
        " · cache " + String(tokens.cached === undefined ? "—" : tokens.cached) +
        " · total " + String(tokens.total === undefined ? "—" : tokens.total)
    );
  }
  if (report.diff_summary && typeof report.diff_summary === "object") {
    const diff = report.diff_summary;
    appendKv(
      grid,
      "Diff",
      String(diff.files_changed === undefined ? 0 : diff.files_changed) + " fichier(s) · +" +
        String(diff.insertions === undefined ? 0 : diff.insertions) + " / -" +
        String(diff.deletions === undefined ? 0 : diff.deletions)
    );
  }
  if (Array.isArray(report.changed_files)) {
    appendKv(grid, "Fichiers modifiés", report.changed_files.length ? report.changed_files.join(", ") : "aucun");
  }
  els.taskDetail.appendChild(grid);

  const stepsTitle = el("h3", "", "Étapes");
  els.taskDetail.appendChild(stepsTitle);
  const steps = Array.isArray(report.steps) ? report.steps : [];
  if (!steps.length) {
    appendNotice(els.taskDetail, "Aucune étape rapportée pour le moment.", "muted");
  } else {
    const list = el("ol", "step-list");
    for (const step of steps) {
      if (!step || typeof step !== "object") {
        continue;
      }
      const item = el("li", "step-item");
      const row = el("div", "step-head");
      row.appendChild(el("span", "", String(step.name || "étape")));
      row.appendChild(statusBadge(step.status));
      item.appendChild(row);
      if (step.detail) {
        item.appendChild(el("p", "muted small", String(step.detail)));
      }
      list.appendChild(item);
    }
    els.taskDetail.appendChild(list);
  }

  const checksTitle = el("h3", "", "Tests et vérifications");
  els.taskDetail.appendChild(checksTitle);
  const checks = Array.isArray(report.checks) ? report.checks : [];
  if (!checks.length) {
    const steps = Array.isArray(report.steps) ? report.steps : [];
    const checksStep = steps.find((step) => step && step.name === "checks");
    const skippedReason = typeof report.checks_skipped_reason === "string" && report.checks_skipped_reason
      ? report.checks_skipped_reason
      : checksStep && checksStep.status === "skipped" && checksStep.detail
        ? String(checksStep.detail)
        : "";
    if (skippedReason) {
      appendNotice(els.taskDetail, "Vérifications ignorées : " + skippedReason, "muted");
    } else {
      appendNotice(els.taskDetail, "Aucun résultat de test rapporté.", "muted");
    }
  } else {
    const scroll = el("div", "table-scroll");
    const table = el("table", "data-table");
    const thead = el("thead");
    const headerRow = el("tr");
    for (const label of ["Nom", "Commande", "Statut", "Code", "Durée", "Sortie"]) {
      headerRow.appendChild(el("th", "", label));
    }
    thead.appendChild(headerRow);
    table.appendChild(thead);
    const tbody = el("tbody");
    for (const check of checks) {
      if (!check || typeof check !== "object") {
        continue;
      }
      const tr = el("tr");
      tr.appendChild(el("td", "", String(check.name || "—")));
      tr.appendChild(el("td", "", String(check.command || "—")));
      const statusCell = el("td");
      statusCell.appendChild(statusBadge(check.status));
      tr.appendChild(statusCell);
      tr.appendChild(el("td", "", check.exit_code === undefined || check.exit_code === null ? "—" : String(check.exit_code)));
      tr.appendChild(el("td", "", formatDuration(check.duration_ms)));
      const outputCell = el("td");
      if (check.output) {
        const details = el("details");
        details.appendChild(el("summary", "", "Afficher la sortie"));
        details.appendChild(el("pre", "text-block", String(check.output)));
        outputCell.appendChild(details);
      } else {
        outputCell.textContent = "—";
      }
      tr.appendChild(outputCell);
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
    scroll.appendChild(table);
    els.taskDetail.appendChild(scroll);
  }

  if (report.commit && typeof report.commit === "object") {
    const commitTitle = el("h3", "", "Commit");
    els.taskDetail.appendChild(commitTitle);
    const commitGrid = el("dl", "kv-grid");
    appendKv(commitGrid, "SHA", report.commit.sha);
    appendKv(commitGrid, "Branche", report.commit.branch);
    appendKv(commitGrid, "Message", report.commit.message);
    els.taskDetail.appendChild(commitGrid);
  }

  const prTitle = el("h3", "", "Pull request");
  els.taskDetail.appendChild(prTitle);
  const prUrl = report.pr && typeof report.pr === "object" ? report.pr.url : null;
  if (prUrl) {
    const safeUrl = safeHttpUrl(prUrl);
    if (safeUrl) {
      const link = el("a", "", safeUrl);
      link.href = safeUrl;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      els.taskDetail.appendChild(link);
    } else {
      appendNotice(els.taskDetail, String(prUrl), "muted");
    }
  } else {
    appendNotice(els.taskDetail, "Aucune PR associée.", "muted");
  }
}

async function launchTask(event) {
  event.preventDefault();
  const input = els.taskInput.value.trim();
  setHidden(els.taskLaunchError, true);
  els.taskLaunchError.textContent = "";
  setHidden(els.taskNotice, true);
  if (!input) {
    els.taskLaunchError.textContent = "Indiquez une référence d'issue ou un prompt.";
    setHidden(els.taskLaunchError, false);
    return;
  }
  els.taskSubmit.disabled = true;
  try {
    const result = await apiPost("/v1/tasks", {
      input,
      push: Boolean(els.taskPush.checked),
      pr: Boolean(els.taskPr.checked),
    });
    const task = result && result.task ? result.task : null;
    if (!task || !task.task_id) {
      throw new ApiError(202, "invalid_response", "Réponse de lancement de tâche invalide.");
    }
    els.taskNotice.textContent = "Tâche lancée : " + task.task_id + " (statut " + String(task.status || "running") + ").";
    els.taskNotice.className = "notice notice-ok";
    setHidden(els.taskNotice, false);
    await loadTasks();
    selectTask(task.task_id);
  } catch (error) {
    els.taskLaunchError.textContent = "Lancement impossible : " + formatApiError(error);
    setHidden(els.taskLaunchError, false);
  } finally {
    els.taskSubmit.disabled = Boolean(state.emergencyStopped);
  }
}

function scheduleTaskRefresh() {
  if (taskRefreshTimer) {
    return;
  }
  taskRefreshTimer = window.setTimeout(function () {
    taskRefreshTimer = null;
    loadTasks();
    if (state.selectedTaskId) {
      loadTaskDetail(state.selectedTaskId);
    }
  }, TASK_REFRESH_DEBOUNCE_MS);
}

/* Explicit human PR validation gate (never automatic) */

async function validatePr(event) {
  event.preventDefault();
  const number = els.validatePrNumber.value.trim();
  if (!/^[1-9][0-9]*$/.test(number)) {
    setGlobalStatus("Numéro de PR invalide.", "error");
    return;
  }
  if (!state.paired) {
    handleUnauthorized(new ApiError(0, "missing_session", "Session non appairée."));
    return;
  }
  if (!window.confirm("Valider et fusionner la PR #" + number + " ?")) {
    return;
  }
  if (!window.confirm("Valider et fusionner la PR #" + number + " ?")) {
    return;
  }
  try {
    const result = await apiPost("/v1/prs/" + encodeURIComponent(number) + "/validate", {});
    const status = result && result.merge_status ? String(result.merge_status) : "inconnu";
    setGlobalStatus("PR #" + number + " validée par un humain (fusion : " + status + ").", "ok");
  } catch (error) {
    setGlobalStatus("Validation impossible : " + formatApiError(error), "error");
  }
}

/* Permissions and quota views */

function showPermissionsNotice(kind, text) {
  els.permissionsNotice.hidden = !text;
  els.permissionsNotice.className = "notice " + (kind === "error" ? "notice-error" : "notice-ok");
  els.permissionsNotice.textContent = text || "";
}

function permissionsFrom(data) {
  return {
    exists: Boolean(data && data.exists),
    allow: Array.isArray(data && data.allow) ? data.allow : [],
    deny: Array.isArray(data && data.deny) ? data.deny : [],
    agents: data && data.agents && typeof data.agents === "object" && !Array.isArray(data.agents) ? data.agents : {},
    roles: data && data.roles && typeof data.roles === "object" && !Array.isArray(data.roles) ? data.roles : {},
  };
}

function permissionsDocument(permissions) {
  const doc = { allow: permissions.allow, deny: permissions.deny };
  if (Object.keys(permissions.agents || {}).length > 0) {
    doc.agents = permissions.agents;
  }
  if (Object.keys(permissions.roles || {}).length > 0) {
    doc.roles = permissions.roles;
  }
  return doc;
}

async function loadPermissions() {
  els.permissionsSave.disabled = true;
  try {
    state.permissions = permissionsFrom(await apiGet("/v1/permissions"));
    els.permissionsEditor.value = JSON.stringify(permissionsDocument(state.permissions), null, 2);
    showPermissionsNotice("ok", state.permissions.exists ? "Règles chargées." : "Aucun fichier : valeurs vides par défaut.");
  } catch (error) {
    showPermissionsNotice("error", "Chargement impossible : " + formatApiError(error));
  } finally {
    els.permissionsSave.disabled = false;
  }
}

async function savePermissions(event) {
  event.preventDefault();
  let parsed;
  try {
    parsed = JSON.parse(els.permissionsEditor.value || "{}");
  } catch (_err) {
    showPermissionsNotice("error", "JSON invalide : corrigez le document.");
    return;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    showPermissionsNotice("error", "Les règles doivent être un objet JSON.");
    return;
  }
  els.permissionsSave.disabled = true;
  try {
    state.permissions = permissionsFrom(await apiRequest("/v1/permissions", { method: "PUT", body: parsed, auth: true }));
    els.permissionsEditor.value = JSON.stringify(permissionsDocument(state.permissions), null, 2);
    showPermissionsNotice("ok", "Règles de permissions enregistrées.");
  } catch (error) {
    showPermissionsNotice("error", "Enregistrement impossible : " + formatApiError(error));
  } finally {
    els.permissionsSave.disabled = false;
  }
}

async function loadDrivers() {
  state.driversLoading = true;
  state.driversError = null;
  renderDrivers();
  try {
    const data = await apiGet("/v1/drivers");
    state.drivers = Array.isArray(data.drivers) ? data.drivers : [];
  } catch (error) {
    state.drivers = null;
    state.driversError = formatApiError(error);
  } finally {
    state.driversLoading = false;
    renderDrivers();
  }
}

function renderDrivers() {
  clear(els.quotaList);
  if (state.driversError) {
    appendNotice(els.quotaList, state.driversError, "error-box");
    return;
  }
  if (state.driversLoading && !state.drivers) {
    appendNotice(els.quotaList, "Chargement des drivers…", "muted");
    return;
  }
  const drivers = Array.isArray(state.drivers) ? state.drivers : [];
  if (!drivers.length) {
    appendNotice(els.quotaList, "Aucun driver signalé.", "muted");
    return;
  }
  for (const driver of drivers) {
    const quota = driver.quota && typeof driver.quota === "object" ? driver.quota : {};
    const card = el("article", "step-item");
    const head = el("div", "step-head");
    head.appendChild(el("span", "", String(driver.label || driver.kind || "driver")));
    head.appendChild(statusBadge(driver.detected ? "detected" : "missing"));
    card.appendChild(head);
    const rest = quota.remaining_percent === null || quota.remaining_percent === undefined ? "—" : String(quota.remaining_percent) + " %";
    const reset = quota.resets_at === null || quota.resets_at === undefined ? "—" : formatTime(quota.resets_at);
    card.appendChild(el("p", "muted small", "type " + String(driver.kind || "?") + " · configuré : " + (driver.configured ? "oui" : "non") + " · quota : " + String(quota.status || "inconnu") + " · restant : " + rest + " · reset : " + reset));
    els.quotaList.appendChild(card);
  }
}

/* Long-term memory view */

function memoryCategoryLabel(category) {
  if (category === "fact") {
    return "Fait";
  }
  if (category === "lesson") {
    return "Leçon";
  }
  if (category === "rule") {
    return "Règle";
  }
  return String(category || "—");
}

function showMemoryNotice(kind, text) {
  els.memoryNotice.hidden = !text;
  els.memoryNotice.className = "notice " + (kind === "error" ? "notice-error" : "notice-ok");
  els.memoryNotice.textContent = text || "";
}

async function loadMemory() {
  const memory = state.memory;
  memory.loading = true;
  memory.error = null;
  renderMemory();
  let path = "/v1/memory?limit=100";
  const query = els.memoryQuery.value.trim();
  const category = els.memoryFilterCategory.value;
  if (query) {
    path += "&query=" + encodeURIComponent(query);
  }
  if (category) {
    path += "&category=" + encodeURIComponent(category);
  }
  try {
    const data = await apiGet(path);
    memory.entries = Array.isArray(data.entries) ? data.entries : [];
    memory.error = null;
  } catch (error) {
    memory.entries = [];
    memory.error = formatApiError(error);
  } finally {
    memory.loading = false;
    renderMemory();
  }
}

function renderMemory() {
  clear(els.memoryList);
  const memory = state.memory;
  if (memory.error) {
    appendNotice(els.memoryList, memory.error, "error-box");
    return;
  }
  if (memory.loading && !memory.entries.length) {
    appendNotice(els.memoryList, "Chargement de la mémoire…", "muted");
    return;
  }
  if (!memory.entries.length) {
    appendNotice(els.memoryList, "Aucune entrée mémoire pour ces critères.", "muted");
    return;
  }
  for (const entry of memory.entries) {
    const card = el("article", "step-item");
    const head = el("div", "step-head");
    head.appendChild(el("span", "badge", memoryCategoryLabel(entry.category)));
    head.appendChild(el("span", "muted small", "id " + String(entry.id) + " · " + formatTime(entry.created_at)));
    card.appendChild(head);
    card.appendChild(el("p", "memory-item-content", typeof entry.content === "string" ? entry.content : stringifyValue(entry.content)));
    card.appendChild(el("p", "memory-item-meta", "source : " + (typeof entry.source === "string" && entry.source ? entry.source : "—")));
    const actions = el("div", "form-actions");
    const editButton = el("button", "secondary small", "Modifier");
    editButton.type = "button";
    editButton.addEventListener("click", function () {
      startMemoryEdit(entry);
    });
    const deleteButton = el("button", "danger small", "Supprimer");
    deleteButton.type = "button";
    deleteButton.addEventListener("click", function () {
      deleteMemoryEntry(entry);
    });
    actions.appendChild(editButton);
    actions.appendChild(deleteButton);
    card.appendChild(actions);
    els.memoryList.appendChild(card);
  }
  if (memory.loading) {
    appendNotice(els.memoryList, "Actualisation…", "muted");
  }
}

function startMemoryEdit(entry) {
  state.memory.editingId = entry.id;
  els.memoryId.value = String(entry.id);
  els.memoryCategory.value = entry.category === "lesson" || entry.category === "rule" ? entry.category : "fact";
  els.memoryContent.value = typeof entry.content === "string" ? entry.content : "";
  els.memorySource.value = typeof entry.source === "string" ? entry.source : "";
  els.memorySubmit.textContent = "Enregistrer";
  els.memoryCancelEdit.hidden = false;
  showMemoryNotice("", "");
  els.memoryContent.focus();
}

function resetMemoryForm() {
  state.memory.editingId = null;
  els.memoryId.value = "";
  els.memoryForm.reset();
  els.memorySubmit.textContent = "Ajouter";
  els.memoryCancelEdit.hidden = true;
}

async function submitMemoryForm(event) {
  event.preventDefault();
  const category = els.memoryCategory.value;
  const content = els.memoryContent.value.trim();
  const source = els.memorySource.value.trim();
  if (!content) {
    showMemoryNotice("error", "Le contenu ne peut pas être vide.");
    return;
  }
  if (!source) {
    showMemoryNotice("error", "La source ne peut pas être vide.");
    return;
  }
  if (!state.paired) {
    handleUnauthorized(new ApiError(0, "missing_session", "Session non appairée."));
    return;
  }
  const id = state.memory.editingId;
  els.memorySubmit.disabled = true;
  try {
    if (id === null || id === undefined) {
      await apiPost("/v1/memory", { category, content, source });
      showMemoryNotice("ok", "Entrée mémoire ajoutée.");
    } else {
      await apiPut("/v1/memory/" + encodeURIComponent(String(id)), { category, content, source });
      showMemoryNotice("ok", "Entrée mémoire mise à jour.");
    }
    resetMemoryForm();
    await loadMemory();
  } catch (error) {
    showMemoryNotice("error", "Enregistrement impossible : " + formatApiError(error));
  } finally {
    els.memorySubmit.disabled = false;
  }
}

async function deleteMemoryEntry(entry) {
  if (!state.paired) {
    handleUnauthorized(new ApiError(0, "missing_session", "Session non appairée."));
    return;
  }
  if (!window.confirm("Supprimer l'entrée mémoire #" + String(entry.id) + " ? Cette action est irréversible.")) {
    return;
  }
  try {
    await apiDelete("/v1/memory/" + encodeURIComponent(String(entry.id)), {});
    if (state.memory.editingId === entry.id) {
      resetMemoryForm();
    }
    showMemoryNotice("ok", "Entrée mémoire supprimée.");
    await loadMemory();
  } catch (error) {
    showMemoryNotice("error", "Suppression impossible : " + formatApiError(error));
  }
}

async function purgeMemory() {
  if (!state.paired) {
    handleUnauthorized(new ApiError(0, "missing_session", "Session non appairée."));
    return;
  }
  const category = els.memoryFilterCategory.value;
  const scope = category ? "la catégorie « " + memoryCategoryLabel(category) + " »" : "toute la mémoire";
  if (!window.confirm("Purger " + scope + " ? Cette action est irréversible.")) {
    return;
  }
  els.memoryPurge.disabled = true;
  try {
    const result = await apiPost("/v1/memory/purge", category ? { category } : {});
    const deleted = result && typeof result.deleted === "number" ? result.deleted : 0;
    showMemoryNotice("ok", "Purge effectuée : " + String(deleted) + " entrée(s) supprimée(s).");
    resetMemoryForm();
    await loadMemory();
  } catch (error) {
    showMemoryNotice("error", "Purge impossible : " + formatApiError(error));
  } finally {
    els.memoryPurge.disabled = false;
  }
}

/* Archive search and session summary view */

function showArchiveNotice(node, kind, text) {
  node.hidden = !text;
  node.className = "notice " + (kind === "error" ? "notice-error" : "notice-ok");
  node.textContent = text || "";
}
function archiveQueryString(pairs) {
  const encoded = pairs.filter(function (pair) { return pair[1]; }).map(function (pair) {
    return pair[0] + "=" + encodeURIComponent(pair[1]);
  }).join("&");
  return encoded ? "?" + encoded : "";
}

function buildArchiveSearchPath() {
  return "/v1/archive/search" + archiveQueryString([
    ["query", els.archiveSearchQuery.value.trim()],
    ["session_id", els.archiveSearchSession.value.trim()],
    ["from", els.archiveSearchFrom.value.trim()],
    ["to", els.archiveSearchTo.value.trim()],
    ["limit", els.archiveSearchLimit.value.trim()],
  ]);
}

async function loadArchiveSearch(event) {
  if (event) {
    event.preventDefault();
  }
  const search = state.archiveSearch;
  search.loading = true;
  search.error = null;
  showArchiveNotice(els.archiveSearchNotice, "", "");
  els.archiveSearchSubmit.disabled = true;
  try {
    const data = await apiGet(buildArchiveSearchPath());
    search.matches = Array.isArray(data.matches) ? data.matches : [];
    search.error = null;
    showArchiveNotice(els.archiveSearchNotice, "ok", search.matches.length + " résultat(s) borné(s).");
  } catch (error) {
    search.matches = [];
    search.error = formatApiError(error);
    showArchiveNotice(els.archiveSearchNotice, "error", "Recherche impossible : " + search.error);
  } finally {
    search.loading = false;
    els.archiveSearchSubmit.disabled = false;
    renderArchiveSearch();
  }
}

function renderArchiveSearch() {
  clear(els.archiveSearchResults);
  const search = state.archiveSearch;
  if (search.loading) {
    appendNotice(els.archiveSearchResults, "Recherche en cours…", "muted");
    return;
  }
  if (search.error) {
    appendNotice(els.archiveSearchResults, search.error, "error-box");
    return;
  }
  if (!search.matches.length) {
    appendNotice(els.archiveSearchResults, "Aucun tour archivé pour ces critères.", "muted");
    return;
  }
  for (const hit of search.matches) {
    const card = el("article", "step-item");
    const head = el("div", "step-head");
    head.appendChild(el("span", "badge", "tour " + String(hit.turn_index)));
    head.appendChild(el("span", "muted small", String(hit.session_id || "—") + " · " + formatTime(hit.created_at)));
    card.appendChild(head);
    card.appendChild(el("p", "archive-result-snippet", typeof hit.snippet === "string" ? hit.snippet : ""));
    const summaryButton = el("button", "secondary small", "Résumer cette session");
    summaryButton.type = "button";
    summaryButton.addEventListener("click", function () {
      els.sessionSummaryId.value = typeof hit.session_id === "string" ? hit.session_id : "";
      loadSessionSummary(null);
    });
    card.appendChild(summaryButton);
    els.archiveSearchResults.appendChild(card);
  }
}

function buildSessionSummaryPath(sessionId) {
  return "/v1/sessions/" + encodeURIComponent(sessionId) + "/summary" +
    archiveQueryString([["max_chars", els.sessionSummaryMaxChars.value.trim()]]);
}

async function loadSessionSummary(event) {
  if (event) {
    event.preventDefault();
  }
  const sessionId = els.sessionSummaryId.value.trim();
  if (!sessionId) {
    showArchiveNotice(els.sessionSummaryNotice, "error", "L'identifiant de session est requis.");
    return;
  }
  const summary = state.sessionSummary;
  summary.loading = true;
  summary.error = null;
  showArchiveNotice(els.sessionSummaryNotice, "", "");
  els.sessionSummarySubmit.disabled = true;
  try {
    const data = await apiGet(buildSessionSummaryPath(sessionId));
    summary.digest = data && typeof data === "object" ? data : null;
    summary.error = null;
    showArchiveNotice(els.sessionSummaryNotice, "ok", "Résumé borné chargé.");
  } catch (error) {
    summary.digest = null;
    summary.error = formatApiError(error);
    showArchiveNotice(els.sessionSummaryNotice, "error", "Résumé impossible : " + summary.error);
  } finally {
    summary.loading = false;
    els.sessionSummarySubmit.disabled = false;
    renderSessionSummary();
  }
}

function renderSessionSummary() {
  const summary = state.sessionSummary;
  if (summary.loading) {
    els.sessionSummaryOutput.textContent = "Résumé en cours…";
    return;
  }
  if (summary.error || !summary.digest) {
    els.sessionSummaryOutput.textContent = summary.error || "";
    return;
  }
  const digest = summary.digest;
  const count = function (value) { return String(value === undefined || value === null ? "?" : value); };
  const header = "Session " + String(digest.session_id || "—") + ": " + count(digest.message_count) +
    " messages (system=" + count(digest.system_messages) + ", user=" + count(digest.user_messages) +
    ", assistant=" + count(digest.assistant_messages) + ")";
  const bounds = "Inclus : " + count(digest.included_messages) + " · Omis : " + count(digest.omitted_messages) +
    " · Tronqué : " + (digest.truncated ? "oui" : "non");
  els.sessionSummaryOutput.textContent = header + "\n" + bounds + "\n\n" + (typeof digest.text === "string" ? digest.text : "");
}

/* Team activity view */

function showTeamNotice(kind, text) {
  if (!text) {
    els.teamNotice.hidden = true;
    els.teamNotice.textContent = "";
    return;
  }
  els.teamNotice.hidden = false;
  els.teamNotice.className = "notice" + (kind === "ok" ? " notice-ok" : kind === "error" ? " notice-error" : "");
  els.teamNotice.textContent = text;
}

function teamAgentLabel(agent) {
  return agent === undefined || agent === null || String(agent).trim() === "" ? "non attribué" : String(agent);
}

function appendTeamWorkItem(list, text) {
  list.appendChild(el("li", "", text));
}

async function loadTeam() {
  try {
    const data = await apiGet("/v1/team");
    state.team = data;
    state.teamError = null;
    renderTeam();
  } catch (error) {
    state.teamError = formatApiError(error);
    renderTeam();
  }
}

function renderTeamWork(turns, tasks) {
  const list = el("ul", "work-list");
  for (const turn of turns) {
    appendTeamWorkItem(list, "Tour actif · session " + String(turn.session_id || "—") + " · agent " + teamAgentLabel(turn.agent));
  }
  for (const task of tasks) {
    appendTeamWorkItem(list, "Tâche active · " + String(task.task_id || "—") + " · agent " + teamAgentLabel(task.agent) + " · statut " + String(task.status || "running"));
  }
  return list;
}

function renderTeam() {
  clear(els.teamSummary);
  clear(els.teamAgents);
  clear(els.teamActive);
  if (state.teamError) {
    els.teamSummary.textContent = "Équipe indisponible";
    els.teamAgents.appendChild(el("p", "error-box", "Erreur de chargement : " + state.teamError));
    els.teamActive.appendChild(el("p", "error-box", "Erreur de chargement : " + state.teamError));
    return;
  }
  const data = state.team;
  if (!data || typeof data !== "object") {
    els.teamSummary.textContent = "Chargement de l'équipe…";
    return;
  }
  const agents = Array.isArray(data.agents) ? data.agents : [];
  const activeTurns = Array.isArray(data.active_turns) ? data.active_turns : [];
  const activeTasks = Array.isArray(data.active_tasks) ? data.active_tasks : [];
  const budget = data.task_budget && typeof data.task_budget === "object" ? data.task_budget : {};
  const runsUsed = budget.runs_used === undefined ? 0 : budget.runs_used;
  const runsLimit = budget.runs_limit === undefined ? "?" : budget.runs_limit;
  const tokensUsed = budget.tokens_used === undefined ? 0 : budget.tokens_used;
  const tokensLimit = budget.tokens_limit === undefined ? "?" : budget.tokens_limit;
  els.teamSummary.textContent = String(agents.length) + " agent(s) configuré(s) · " + String(activeTurns.length) + " tour(s) actif(s) · " + String(activeTasks.length) + " tâche(s) active(s) · tâches du jour " + String(runsUsed) + "/" + String(runsLimit) + " · tokens " + String(tokensUsed) + "/" + String(tokensLimit);

  if (!agents.length) {
    els.teamAgents.appendChild(el("p", "muted", data.usage && data.usage.skipped_profiles ? "Aucun agent valide chargé (" + String(data.usage.skipped_profiles) + " fichier(s) ignoré(s))." : "Aucun agent configuré dans .tacet/agents."));
  }
  for (const agent of agents) {
    const name = agent && agent.name !== undefined ? String(agent.name) : "agent";
    const card = el("article", "team-card");
    card.setAttribute("role", "listitem");
    card.setAttribute("aria-label", "Agent " + name);
    const head = el("div", "team-card-head");
    head.appendChild(el("h3", "", name));
    head.appendChild(statusBadge(agent.status || "idle"));
    card.appendChild(head);
    const usage = agent.usage && typeof agent.usage === "object" ? agent.usage : {};
    const turns = usage.turns === undefined || usage.turns === null ? 0 : usage.turns;
    const tasks = usage.tasks === undefined || usage.tasks === null ? 0 : usage.tasks;
    const tokens = usage.tokens === undefined || usage.tokens === null ? 0 : usage.tokens;
    const quotaBudget = agent.quota_budget === undefined || agent.quota_budget === null ? null : agent.quota_budget;
    const usedBudget = usage.used_budget === undefined || usage.used_budget === null ? 0 : usage.used_budget;
    const remainingBudget = usage.remaining_budget === undefined || usage.remaining_budget === null ? null : usage.remaining_budget;
    const meta = el("dl", "team-meta team-usage");
    meta.setAttribute("aria-label", "Profil et consommation de l'agent " + name);
    const addMeta = function (label, value) {
      meta.appendChild(el("dt", "", label));
      meta.appendChild(el("dd", "", value));
    };
    addMeta("Rôle", agent.role || "—");
    addMeta("Driver", agent.driver || "—");
    addMeta("Modèle", agent.model || "—");
    addMeta("Outils autorisés", Array.isArray(agent.allowed_tools) && agent.allowed_tools.length ? agent.allowed_tools.join(", ") : "—");
    addMeta("Consommation du jour", "Tours " + String(turns) + " · Tâches " + String(tasks) + " · Tokens " + String(tokens));
    addMeta("Budget quota", quotaBudget === null ? "non défini" : String(usedBudget) + " / " + String(quotaBudget) + (remainingBudget === null ? " · restant inconnu" : " · restant " + String(remainingBudget)));
    card.appendChild(meta);
    const turns = Array.isArray(agent.active_turns) ? agent.active_turns : [];
    const tasks = Array.isArray(agent.active_tasks) ? agent.active_tasks : [];
    card.appendChild(el("h4", "", "Travail actif"));
    if (turns.length || tasks.length) {
      card.appendChild(renderTeamWork(turns, tasks));
    } else {
      card.appendChild(el("p", "muted", "Aucun travail actif pour cet agent."));
    }
    const button = el("button", "danger small", "Arrêter");
    button.type = "button";
    button.setAttribute("aria-label", "Arrêter l'agent " + name);
    button.addEventListener("click", function () {
      stopTeamAgent(name);
    });
    const actions = el("div", "form-actions");
    actions.appendChild(button);
    card.appendChild(actions);
    els.teamAgents.appendChild(card);
  }

  if (!activeTurns.length && !activeTasks.length) {
    els.teamActive.appendChild(el("p", "muted", "Aucun travail actif."));
    return;
  }
  els.teamActive.appendChild(renderTeamWork(activeTurns, activeTasks));
}

async function stopTeamAgent(name) {
  if (!state.paired) {
    handleUnauthorized(new ApiError(0, "missing_session", "Session non appairée."));
    return;
  }
  showTeamNotice("", "Arrêt de l'agent " + name + "…");
  try {
    const result = await apiPost("/v1/agents/" + encodeURIComponent(String(name)) + "/stop", { source: "ui" });
    const turns = result && typeof result.interrupted_turns === "number" ? result.interrupted_turns : 0;
    const tasks = result && typeof result.interrupted_tasks === "number" ? result.interrupted_tasks : 0;
    showTeamNotice("ok", "Agent " + name + " arrêté : " + String(turns) + " tour(s) et " + String(tasks) + " tâche(s) interrompu(s).");
    await loadTeam();
  } catch (error) {
    showTeamNotice("error", "Arrêt de l'agent impossible : " + formatApiError(error));
  }
}

async function stopTeam() {
  if (!state.paired) {
    handleUnauthorized(new ApiError(0, "missing_session", "Session non appairée."));
    return;
  }
  if (!window.confirm("Arrêter toute l'équipe ? Tous les tours et toutes les tâches actifs seront interrompus (groupes de processus compris). L'arrêt d'urgence persistant n'est pas activé.")) {
    return;
  }
  els.teamStop.disabled = true;
  showTeamNotice("", "Arrêt de toute l'équipe…");
  try {
    const result = await apiPost("/v1/team/stop", { source: "ui" });
    const turns = result && typeof result.interrupted_turns === "number" ? result.interrupted_turns : 0;
    const tasks = result && typeof result.interrupted_tasks === "number" ? result.interrupted_tasks : 0;
    showTeamNotice("ok", "Équipe arrêtée : " + String(turns) + " tour(s) et " + String(tasks) + " tâche(s) interrompu(s).");
    await loadTeam();
    loadTasks();
    loadAudit();
  } catch (error) {
    showTeamNotice("error", "Arrêt de l'équipe impossible : " + formatApiError(error));
  } finally {
    els.teamStop.disabled = false;
  }
}

function scheduleTeamRefresh() {
  if (teamRefreshTimer !== null) {
    return;
  }
  teamRefreshTimer = window.setTimeout(function () {
    teamRefreshTimer = null;
    if (state.view === "team") {
      loadTeam();
    }
  }, TASK_REFRESH_DEBOUNCE_MS);
}

/* Read-only planning and settings views */

function formatOptionalTime(value) {
  return typeof value === "number" && Number.isFinite(value) ? formatTime(value) : "—";
}

function formatLimit(value) {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return "—";
  }
  return value === 0 ? "illimité" : String(value);
}

function formatBoolean(value) {
  return value ? "oui" : "non";
}

async function loadPlanning() {
  try {
    const data = await apiGet("/v1/planning");
    state.planning = data;
    state.planningError = null;
  } catch (error) {
    state.planningError = formatApiError(error);
  }
  renderPlanning();
}

function renderPlanning() {
  clear(els.planningContent);
  if (state.planningError) {
    els.planningSummary.textContent = "Planning indisponible";
    els.planningContent.appendChild(el("p", "error-box", "Erreur de chargement : " + state.planningError));
    return;
  }
  const data = state.planning;
  if (!data || typeof data !== "object") {
    els.planningSummary.textContent = "Chargement du planning…";
    return;
  }
  const schedules = data.schedules && typeof data.schedules === "object" ? data.schedules : {};
  const jobs = Array.isArray(schedules.jobs) ? schedules.jobs : [];
  const total = typeof schedules.total === "number" ? schedules.total : jobs.length;
  const enabled = typeof schedules.enabled === "number" ? schedules.enabled : 0;
  els.planningSummary.textContent = "Jour UTC " + String(data.day || "—") + " · " + String(total) + " job(s) planifié(s) · " + String(enabled) + " activé(s)";

  const jobsSection = el("section", "step-item");
  jobsSection.appendChild(el("h3", "", "Jobs planifiés"));
  if (!jobs.length) {
    jobsSection.appendChild(el("p", "muted", "Aucun job planifié."));
  } else {
    const list = el("div", "stack");
    list.setAttribute("role", "list");
    list.setAttribute("aria-label", "Jobs planifiés");
    for (const job of jobs) {
      const item = el("article", "step-item");
      item.setAttribute("role", "listitem");
      const head = el("div", "step-head");
      head.appendChild(el("span", "", String(job.id || "job")));
      head.appendChild(el("span", "badge " + (job.enabled ? "status-ok" : "status-warn"), job.enabled ? "activé" : "désactivé"));
      item.appendChild(head);
      const grid = el("dl", "kv-grid");
      appendKv(grid, "Cron (UTC)", job.schedule);
      appendKv(grid, "Session", job.session_id);
      appendKv(grid, "Prochaine exécution", formatOptionalTime(job.next_run_at));
      appendKv(grid, "Dernière exécution", formatOptionalTime(job.last_run_at));
      appendKv(grid, "Dernier résultat", job.last_outcome);
      appendKv(grid, "Tokens du dernier run", job.last_tokens);
      item.appendChild(grid);
      list.appendChild(item);
    }
    jobsSection.appendChild(list);
  }
  els.planningContent.appendChild(jobsSection);

  const limitsSection = el("section", "step-item");
  limitsSection.appendChild(el("h3", "", "Limites et consommation du jour"));
  const limitsGrid = el("dl", "kv-grid");
  const sessionLimits = data.session_limits && typeof data.session_limits === "object" ? data.session_limits : {};
  const taskLimits = data.task_limits && typeof data.task_limits === "object" ? data.task_limits : {};
  const taskBudget = data.task_budget && typeof data.task_budget === "object" ? data.task_budget : {};
  appendKv(limitsGrid, "Tours par session / jour (limite)", formatLimit(sessionLimits.max_turns_per_day));
  appendKv(limitsGrid, "Tokens par session / jour (limite)", formatLimit(sessionLimits.max_tokens_per_day));
  appendKv(limitsGrid, "Lancements de tâches / jour (limite)", formatLimit(taskLimits.max_runs_per_day));
  appendKv(limitsGrid, "Tokens de tâches / jour (limite)", formatLimit(taskLimits.max_tokens_per_day));
  appendKv(limitsGrid, "Tâches lancées aujourd'hui", String(taskBudget.runs_used === undefined ? 0 : taskBudget.runs_used) + " / " + formatLimit(taskBudget.runs_limit));
  appendKv(limitsGrid, "Tokens de tâches aujourd'hui", String(taskBudget.tokens_used === undefined ? 0 : taskBudget.tokens_used) + " / " + formatLimit(taskBudget.tokens_limit));
  limitsSection.appendChild(limitsGrid);
  const usage = Array.isArray(data.session_usage) ? data.session_usage : [];
  limitsSection.appendChild(el("h4", "", "Consommation des sessions"));
  if (!usage.length) {
    limitsSection.appendChild(el("p", "muted", "Aucune consommation de session enregistrée aujourd'hui."));
  } else {
    const usageList = el("ul", "work-list");
    for (const row of usage) {
      usageList.appendChild(el("li", "", "Session " + String(row.session_id || "—") + " · " + String(row.turns_used === undefined ? 0 : row.turns_used) + " tour(s) · " + String(row.tokens_used === undefined ? 0 : row.tokens_used) + " token(s)"));
    }
    limitsSection.appendChild(usageList);
  }
  els.planningContent.appendChild(limitsSection);
}

async function loadSettings() {
  try {
    const data = await apiGet("/v1/settings");
    state.settings = data;
    state.settingsError = null;
  } catch (error) {
    state.settingsError = formatApiError(error);
  }
  renderSettings();
}

function appendSettingsSection(container, title, rows) {
  const section = el("section", "step-item");
  section.appendChild(el("h3", "", title));
  const grid = el("dl", "kv-grid");
  for (const row of rows) {
    appendKv(grid, row[0], row[1]);
  }
  section.appendChild(grid);
  container.appendChild(section);
}

function renderSettings() {
  clear(els.settingsContent);
  if (state.settingsError) {
    els.settingsSummary.textContent = "Réglages indisponibles";
    els.settingsContent.appendChild(el("p", "error-box", "Erreur de chargement : " + state.settingsError));
    return;
  }
  const data = state.settings;
  if (!data || typeof data !== "object") {
    els.settingsSummary.textContent = "Chargement des réglages…";
    return;
  }
  const driver = data.driver && typeof data.driver === "object" ? data.driver : {};
  const engine = data.engine && typeof data.engine === "object" ? data.engine : {};
  const sessionLimits = data.session_limits && typeof data.session_limits === "object" ? data.session_limits : {};
  const taskLimits = data.task_limits && typeof data.task_limits === "object" ? data.task_limits : {};
  const api = data.api && typeof data.api === "object" ? data.api : {};
  const notifications = data.notifications && typeof data.notifications === "object" ? data.notifications : {};
  const timeouts = data.timeouts && typeof data.timeouts === "object" ? data.timeouts : {};
  const retention = data.retention && typeof data.retention === "object" ? data.retention : {};
  els.settingsSummary.textContent = "Configuration effective · driver " + String(driver.active || "—") + " · modèle " + String(driver.model || "—");

  appendSettingsSection(els.settingsContent, "Driver et modèle", [
    ["Driver actif", driver.active || "—"],
    ["Modèle actif", driver.model || "—"],
  ]);
  appendSettingsSection(els.settingsContent, "Moteur et contexte", [
    ["Budget de contexte (tokens)", engine.context_token_budget],
    ["Étapes max par tour", engine.max_steps],
    ["Appels d'outils max par tour", engine.max_tool_calls === null || engine.max_tool_calls === undefined ? "illimité" : engine.max_tool_calls],
    ["Historique max (caractères)", engine.history_max_chars],
    ["Tours récents conservés", engine.history_keep_recent_turns],
    ["Entrées vault max", engine.max_vault_entries],
    ["Octets vault max", engine.max_vault_bytes],
    ["Tours archivés max", engine.max_archived_turns],
    ["Octets archivés max", engine.max_archived_bytes],
  ]);
  appendSettingsSection(els.settingsContent, "Plafonds quotidiens", [
    ["Tours par session / jour", formatLimit(sessionLimits.max_turns_per_day)],
    ["Tokens par session / jour", formatLimit(sessionLimits.max_tokens_per_day)],
    ["Lancements de tâches / jour", formatLimit(taskLimits.max_runs_per_day)],
    ["Tokens de tâches / jour", formatLimit(taskLimits.max_tokens_per_day)],
  ]);
  appendSettingsSection(els.settingsContent, "API locale", [
    ["Adresse d'écoute", api.bind || "—"],
    ["URL publique configurée", formatBoolean(api.public_url_configured)],
    ["Tours actifs max", api.max_active_turns],
    ["Processus de tâche max", api.max_task_processes],
    ["Capacité de file d'événements", api.event_queue_capacity],
  ]);
  appendSettingsSection(els.settingsContent, "Notifications", [
    ["Activées", formatBoolean(notifications.enabled)],
    ["Telegram configuré", formatBoolean(notifications.telegram_configured)],
    ["Discord configuré", formatBoolean(notifications.discord_configured)],
    ["Timeout (s)", notifications.timeout_secs],
  ]);
  appendSettingsSection(els.settingsContent, "Timeouts (secondes)", [
    ["Arrêt gracieux", timeouts.shutdown_grace_secs],
    ["Tâche API", timeouts.api_task_timeout_secs],
    ["Keepalive SSE", timeouts.sse_keepalive_secs],
    ["Notification", timeouts.notification_timeout_secs],
    ["Approbation outils", timeouts.tool_approval_timeout_secs === 0 ? "désactivée (0)" : timeouts.tool_approval_timeout_secs],
  ]);
  appendSettingsSection(els.settingsContent, "Rétention", [
    ["Sessions max", retention.max_sessions],
    ["Tours archivés max par session", retention.max_archived_turns_per_session],
    ["Octets archivés max par session", retention.max_archived_bytes_per_session],
    ["Métriques max par session", retention.max_turn_metrics_per_session],
    ["Octets métriques max par session", retention.max_turn_metrics_bytes_per_session],
    ["Événements d'audit max", retention.max_audit_events],
    ["Octets d'audit max", retention.max_audit_bytes],
  ]);
}

/* Health and live activity views */

async function loadHealth() {
  try {
    const health = await apiGet("/v1/health");
    state.health = health;
    state.healthError = null;
    renderHealth();
  } catch (error) {
    state.healthError = formatApiError(error);
    renderHealth();
  }
}

function renderEmergencyControls() {
  const stopped = Boolean(state.emergencyStopped);
  els.emergencyBadge.className = "badge " + (stopped ? "status-error" : "status-ok");
  els.emergencyBadge.textContent = stopped ? "Arrêt d'urgence actif" : "Arrêt d'urgence inactif";
  if (stopped) {
    els.emergencyStatus.textContent = "Travail bloqué depuis " + formatTime(state.emergencyStoppedAt) + ". Les nouveaux tours et tâches sont refusés jusqu'à réinitialisation.";
  } else {
    els.emergencyStatus.textContent = "Aucun arrêt d'urgence actif : les tours et tâches sont autorisés selon les limites configurées.";
  }
  els.emergencyStop.disabled = stopped;
  els.emergencyReset.disabled = !stopped;
  if (state.emergencyNotice) {
    els.emergencyNotice.textContent = state.emergencyNotice.text;
    els.emergencyNotice.className = "notice" + (state.emergencyNotice.kind === "error" ? " notice-error" : " notice-ok");
    els.emergencyNotice.hidden = false;
  } else {
    els.emergencyNotice.hidden = true;
    els.emergencyNotice.textContent = "";
  }
  renderTurnControls();
}

async function submitEmergencyStop() {
  if (!state.emergencyStopped) {
    const confirmed = window.confirm(
      "Confirmer l'arrêt d'urgence ? Tous les tours et toutes les tâches actifs seront arrêtés (groupes de processus compris) et aucun nouveau travail ne sera accepté jusqu'à réinitialisation explicite."
    );
    if (!confirmed) {
      return;
    }
  }
  els.emergencyStop.disabled = true;
  try {
    const data = await apiPost("/v1/emergency-stop", { source: "ui" });
    state.emergencyStopped = Boolean(data && data.stopped);
    state.emergencyStoppedAt = data && typeof data.stopped_at === "number" ? data.stopped_at : null;
    state.emergencyNotice = {
      kind: "ok",
      text: "Arrêt d'urgence actif : " + String(data && data.interrupted_turns !== undefined ? data.interrupted_turns : 0) + " tour(s) et " + String(data && data.interrupted_tasks !== undefined ? data.interrupted_tasks : 0) + " tâche(s) interrompu(s).",
    };
    setGlobalStatus("Arrêt d'urgence actif : nouveaux tours et tâches bloqués jusqu'à réinitialisation.", "error");
    renderEmergencyControls();
    loadHealth();
    loadAudit();
    loadTasks();
  } catch (error) {
    state.emergencyNotice = { kind: "error", text: "Arrêt d'urgence impossible : " + formatApiError(error) };
    renderEmergencyControls();
  }
}

async function resetEmergencyStop() {
  if (!state.emergencyStopped) {
    return;
  }
  const confirmed = window.confirm("Réinitialiser l'arrêt d'urgence ? Les nouveaux tours et tâches seront de nouveau autorisés.");
  if (!confirmed) {
    return;
  }
  els.emergencyReset.disabled = true;
  try {
    await apiPost("/v1/emergency-stop/reset", { source: "ui" });
    state.emergencyStopped = false;
    state.emergencyStoppedAt = null;
    state.emergencyNotice = { kind: "ok", text: "Arrêt d'urgence réinitialisé : les tours et tâches sont de nouveau autorisés." };
    setGlobalStatus("Arrêt d'urgence réinitialisé.", "ok");
    renderEmergencyControls();
    loadHealth();
    loadAudit();
  } catch (error) {
    state.emergencyNotice = { kind: "error", text: "Réinitialisation impossible : " + formatApiError(error) };
    renderEmergencyControls();
  }
}

async function loadAudit() {
  state.auditLoading = true;
  try {
    const data = await apiGet("/v1/audit?limit=50");
    state.auditEvents = Array.isArray(data.events) ? data.events : [];
    state.auditError = null;
  } catch (error) {
    state.auditError = formatApiError(error);
    state.auditEvents = [];
  } finally {
    state.auditLoading = false;
    renderAudit();
  }
}

function showAuditNotice(kind, text) {
  if (!text) {
    els.auditNotice.hidden = true;
    els.auditNotice.textContent = "";
    return;
  }
  els.auditNotice.hidden = false;
  els.auditNotice.className = "notice" + (kind === "ok" ? " notice-ok" : kind === "error" ? " notice-error" : "");
  els.auditNotice.textContent = text;
}

async function exportAudit() {
  showAuditNotice("", "");
  els.auditExport.disabled = true;
  try {
    const text = await apiGetText("/v1/audit/export");
    const blob = new Blob([text], { type: "application/json" });
    const url = window.URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = "tacet-audit-export.json";
    link.rel = "noopener";
    document.body.appendChild(link);
    link.click();
    document.body.removeChild(link);
    window.URL.revokeObjectURL(url);
    showAuditNotice("ok", "Export du journal d'audit téléchargé.");
  } catch (error) {
    showAuditNotice("error", "Export impossible : " + formatApiError(error));
  } finally {
    els.auditExport.disabled = false;
  }
}

function renderAuditIntegrity() {
  clear(els.auditIntegrity);
  if (state.auditIntegrityError) {
    els.auditIntegrity.appendChild(el("span", "badge status-error", "erreur"));
    els.auditIntegrity.appendChild(document.createTextNode(" " + state.auditIntegrityError));
    return;
  }
  if (state.auditIntegrityLoading) {
    els.auditIntegrity.appendChild(el("span", "badge status-warn", "vérification"));
    els.auditIntegrity.appendChild(document.createTextNode(" Vérification de l'intégrité…"));
    return;
  }
  const result = state.auditIntegrity;
  if (!result || typeof result !== "object") {
    els.auditIntegrity.textContent = "Intégrité non vérifiée.";
    return;
  }
  const valid = result.valid === true;
  els.auditIntegrity.appendChild(
    el("span", "badge " + (valid ? "status-ok" : "status-error"), valid ? "valide" : "invalide")
  );
  let text = " · " + String(result.checked === undefined || result.checked === null ? "?" : result.checked) + " événement(s) vérifié(s)";
  if (!valid) {
    if (result.first_bad_id !== null && result.first_bad_id !== undefined) {
      text += " · premier identifiant invalide : " + String(result.first_bad_id);
    }
    if (typeof result.reason === "string" && result.reason) {
      text += " · raison : " + result.reason;
    }
  }
  els.auditIntegrity.appendChild(document.createTextNode(text));
}

async function verifyAuditIntegrity() {
  state.auditIntegrityLoading = true;
  state.auditIntegrityError = null;
  renderAuditIntegrity();
  try {
    const data = await apiGet("/v1/audit/integrity");
    state.auditIntegrity = data && typeof data === "object" ? data : null;
    state.auditIntegrityError = null;
  } catch (error) {
    state.auditIntegrity = null;
    state.auditIntegrityError = formatApiError(error);
  } finally {
    state.auditIntegrityLoading = false;
    renderAuditIntegrity();
  }
}

function renderAudit() {
  clear(els.auditList);
  if (state.auditError) {
    appendNotice(els.auditList, state.auditError, "error-box");
    return;
  }
  if (state.auditLoading && !state.auditEvents.length) {
    els.auditList.appendChild(el("li", "muted", "Chargement du journal d'audit…"));
    return;
  }
  if (!state.auditEvents.length) {
    els.auditList.appendChild(el("li", "muted", "Aucun événement d'audit enregistré."));
    return;
  }
  for (const event of state.auditEvents) {
    const line = formatTime(event.timestamp) + " · " + String(event.actor || "?") + " · " + String(event.action || "?") +
      " → " + String(event.outcome || "?") +
      (event.session_id ? " · session " + String(event.session_id) : "") +
      (event.task_id ? " · tâche " + String(event.task_id) : "") +
      (event.summary ? " · " + String(event.summary) : "");
    els.auditList.appendChild(el("li", "", line));
  }
}

function renderHealth() {
  clear(els.healthContent);
  if (state.healthError) {
    appendNotice(els.healthContent, state.healthError, "error-box");
    return;
  }
  const health = state.health;
  if (!health || typeof health !== "object") {
    appendNotice(els.healthContent, "Chargement…", "muted");
    return;
  }
  if (health.emergency_stop && typeof health.emergency_stop === "object") {
    state.emergencyStopped = Boolean(health.emergency_stop.active);
    state.emergencyStoppedAt = typeof health.emergency_stop.stopped_at === "number" ? health.emergency_stop.stopped_at : null;
    renderEmergencyControls();
  }
  const head = el("div", "form-actions");
  head.appendChild(statusBadge(health.state));
  els.healthContent.appendChild(head);
  const grid = el("dl", "kv-grid");
  for (const key of ["pid", "started_at", "state", "turns_completed", "turns_failed", "last_turn_at"]) {
    if (health[key] !== undefined) {
      let value = health[key];
      if (key === "started_at" || key === "last_turn_at") {
        value = value === null ? "—" : formatTime(value);
      }
      appendKv(grid, key, value);
    }
  }
  for (const section of ["scheduler", "task_budget", "emergency_stop"]) {
    if (health[section] && typeof health[section] === "object") {
      const block = health[section];
      for (const key of Object.keys(block)) {
        let value = block[key];
        if ((key.endsWith("_at")) && typeof value === "number") {
          value = formatTime(value);
        }
        appendKv(grid, section + "." + key, value === null ? "—" : stringifyValue(value));
      }
    }
  }
  els.healthContent.appendChild(grid);
  if (state.auditLoading && !state.auditEvents.length) {
    // Audit loads independently in this view.
  }
}

function renderActivity() {
  clear(els.activityList);
  if (!state.activity.length) {
    els.activityList.appendChild(el("li", "muted", "Aucun événement reçu pour le moment."));
    return;
  }
  for (let index = state.activity.length - 1; index >= 0; index -= 1) {
    const event = state.activity[index];
    let line = formatTime(event.timestamp) + " · " + String(event.type || "événement") + " · session " + String(event.session_id || "—");
    if (event.type === "tool_started") {
      line += " · outil " + String(event.tool_name || "?") + " · " + truncate(event.arguments_json, 200);
    } else if (event.type === "tool_completed") {
      line += " · outil " + String(event.tool_name || "?") + " · " + formatDuration(event.duration_ms);
    } else if (event.type === "task_status_changed") {
      line += " · tâche " + String(event.task_id || "?") + " → " + String(event.status || "?");
      if (event.error_code) {
        line += " (" + String(event.error_code) + ")";
      }
    } else if (event.type === "turn_completed") {
      line += " · réponse reçue";
    } else if (event.type === "scheduler_run_finished") {
      line += " · job " + String(event.job_id || "?") + " → " + String(event.outcome || "?");
    } else if (event.type === "session_created") {
      line += " · session créée" + (event.title ? " : " + truncate(event.title, 120) : "");
    } else if (event.type === "emergency_stop_changed") {
      line += " · " + (event.stopped ? "arrêt d'urgence ACTIVÉ" : "arrêt d'urgence réinitialisé") + " par " + String(event.actor || "?");
    } else if (event.type === "tool_approval_requested") {
      line += " · approbation demandée pour " + String(event.tool_name || "?") + " · " + truncate(event.arguments_json, 160);
    } else if (event.type === "tool_approval_resolved") {
      line += " · approbation " + String(event.tool_name || "?") + " → " + approvalDecisionLabel(event.decision) + " par " + String(event.actor || "?");
    }
    els.activityList.appendChild(el("li", "", line));
  }
}

/* Server-sent events */

function setSseStatus(mode, text) {
  state.sseState = mode;
  els.sseStatus.className = "badge " + (mode === "open" ? "status-ok" : mode === "error" ? "status-error" : "status-warn");
  els.sseStatus.textContent = text;
}

function handleStreamEvent(event) {
  if (!event || typeof event !== "object" || typeof event.type !== "string") {
    return;
  }
  state.activity.push(event);
  if (state.activity.length > MAX_ACTIVITY_EVENTS) {
    state.activity.splice(0, state.activity.length - MAX_ACTIVITY_EVENTS);
  }
  renderActivity();
  const turn = state.activeTurns.get(event.session_id);
  if (turn) {
    applyTurnEvent(turn, event);
  }
  if (event.type === "tool_approval_requested" || event.type === "tool_approval_resolved") {
    handleApprovalStreamEvent(event);
  }
  if (event.type === "session_created") {
    loadSessions(false, true);
  } else if (event.type === "task_status_changed") {
    scheduleTaskRefresh();
  } else if (event.type === "emergency_stop_changed") {
    state.emergencyStopped = Boolean(event.stopped);
    state.emergencyStoppedAt = typeof event.stopped_at === "number" ? event.stopped_at : null;
    renderEmergencyControls();
    loadHealth();
    loadAudit();
    scheduleTaskRefresh();
  }
  if (state.view === "team" && ["turn_started", "turn_interrupted", "turn_completed", "task_status_changed", "session_created", "emergency_stop_changed"].indexOf(event.type) !== -1) {
    scheduleTeamRefresh();
  }
}

function handleSseErrorFrame(data) {
  let message = "Flux d'événements interrompu.";
  try {
    const parsed = JSON.parse(data);
    if (parsed && parsed.error && typeof parsed.error.message === "string") {
      message = "Flux d'événements interrompu : " + parsed.error.message;
    }
  } catch (_err) {
    // Keep the generic message when the error frame is not JSON.
  }
  setSseStatus("error", "Flux en direct : interrompu");
  setGlobalStatus(message + " Reconnexion automatique…", "error");
}

function connectEvents() {
  if (typeof window.EventSource !== "function") {
    setSseStatus("error", "Flux en direct indisponible");
    return;
  }
  if (state.eventSource) {
    try {
      state.eventSource.close();
    } catch (_err) {
      // Ignore close errors while reconnecting.
    }
  }
  const source = new window.EventSource("/v1/events");
  state.eventSource = source;
  source.onopen = function () {
    setSseStatus("open", "Flux en direct : connecté");
  };
  source.onmessage = function (messageEvent) {
    let event;
    try {
      event = JSON.parse(messageEvent.data);
    } catch (_err) {
      return;
    }
    handleStreamEvent(event);
  };
  source.addEventListener("error", function (errorEvent) {
    if (errorEvent && typeof errorEvent.data === "string" && errorEvent.data) {
      handleSseErrorFrame(errorEvent.data);
      return;
    }
    if (source.readyState === window.EventSource.CLOSED) {
      setSseStatus("error", "Flux en direct : déconnecté");
      window.setTimeout(connectEvents, 2000);
    } else {
      setSseStatus("connecting", "Flux en direct : reconnexion…");
    }
  });
}

/* Event wiring */

function wireEvents() {
  for (const tab of els.viewTabs) {
    tab.addEventListener("click", function () {
      setView(tab.dataset.view);
    });
  }
  for (const button of els.sessionTabs) {
    button.addEventListener("click", function () {
      setSessionTab(button.dataset.sessionTab);
    });
  }
  els.sessionsRefresh.addEventListener("click", function () {
    loadSessions(true, false);
  });
  els.sessionsMore.addEventListener("click", function () {
    if (state.sessionsNextBefore) {
      loadSessions(false, false);
    }
  });
  els.newSessionForm.addEventListener("submit", submitNewSession);
  els.promptForm.addEventListener("submit", submitPrompt);
  els.promptStop.addEventListener("click", stopActiveTurn);
  els.promptInput.addEventListener("keydown", function (event) {
    if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      if (!els.promptSubmit.disabled) {
        els.promptForm.requestSubmit();
      }
    }
  });
  els.taskForm.addEventListener("submit", launchTask);
  els.validatePrForm.addEventListener("submit", validatePr);
  els.taskInput.addEventListener("keydown", function (event) {
    if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
      event.preventDefault();
      if (!els.taskSubmit.disabled) {
        els.taskForm.requestSubmit();
      }
    }
  });
  els.tasksRefresh.addEventListener("click", function () {
    loadTasks();
    if (state.selectedTaskId) {
      loadTaskDetail(state.selectedTaskId);
    }
  });
  els.healthRefresh.addEventListener("click", loadHealth);
  els.approvalsRefresh.addEventListener("click", function () {
    loadApprovals(false);
  });
  els.permissionsRefresh.addEventListener("click", loadPermissions);
  els.permissionsForm.addEventListener("submit", savePermissions);
  els.quotaRefresh.addEventListener("click", loadDrivers);
  els.memoryForm.addEventListener("submit", submitMemoryForm);
  els.memoryFilterForm.addEventListener("submit", function (event) {
    event.preventDefault();
    loadMemory();
  });
  els.memoryRefresh.addEventListener("click", loadMemory);
  els.memoryPurge.addEventListener("click", purgeMemory);
  els.memoryCancelEdit.addEventListener("click", function () {
    resetMemoryForm();
    showMemoryNotice("", "");
  });
  els.archiveSearchForm.addEventListener("submit", loadArchiveSearch);
  els.sessionSummaryForm.addEventListener("submit", loadSessionSummary);
  els.emergencyStop.addEventListener("click", submitEmergencyStop);
  els.emergencyReset.addEventListener("click", resetEmergencyStop);
  els.teamRefresh.addEventListener("click", loadTeam);
  els.teamStop.addEventListener("click", stopTeam);
  els.planningRefresh.addEventListener("click", loadPlanning);
  els.settingsRefresh.addEventListener("click", loadSettings);
  els.auditRefresh.addEventListener("click", loadAudit);
  els.auditExport.addEventListener("click", exportAudit);
  els.auditVerify.addEventListener("click", verifyAuditIntegrity);
  els.activityClear.addEventListener("click", function () {
    state.activity = [];
    renderActivity();
  });
  els.archiveMore.addEventListener("click", function () {
    const archive = state.archive;
    if (archive.sessionId && archive.nextBefore !== null && archive.nextBefore !== undefined) {
      loadArchive(archive.sessionId, archive.nextBefore, false);
    }
  });

  els.authOpen.addEventListener("click", function () {
    openAuthDialog("");
    loadAuthSessions();
  });
  if (els.quickTask) {
    els.quickTask.addEventListener("click", openTaskLaunch);
  }
  els.authClose.addEventListener("click", function () {
    closeAuthDialog();
  });
  els.pairForm.addEventListener("submit", pairSession);
  els.authLogout.addEventListener("click", logoutSession);
  els.authSessionsRefresh.addEventListener("click", function () {
    loadAuthSessions();
  });
  els.authSessionsRevokeAll.addEventListener("click", revokeAllAuthSessions);

  window.addEventListener("beforeunload", function () {
    if (state.eventSource) {
      state.eventSource.close();
    }
  });
}

function init() {
  state.paired = false;
  renderAuthBadge();
  renderAuthSessions();
  renderActivity();
  renderTurnControls();
  renderEmergencyControls();
  wireEvents();
  if ("serviceWorker" in navigator) {
    navigator.serviceWorker.register("/sw.js").catch(function () {});
  }
  const launchTaskShortcut = typeof window.location.search === "string" && window.location.search.indexOf("action=new-task") !== -1;
  if (launchTaskShortcut) {
    openTaskLaunch();
  } else {
    setView("chat");
  }
  setSessionTab("messages");
  loadAuthSessions();
  loadApprovals(true);
  loadSessions(true, false);
  loadTasks();
  loadHealth();
  loadAudit();
  connectEvents();
  setGlobalStatus("Panneau prêt. Les vues de lecture fonctionnent sans session ; les écritures demandent un appairage par code à usage unique.", "ok");
  window.setInterval(function () {
    if (state.view === "health" && document.visibilityState !== "hidden") {
      loadHealth();
    }
  }, HEALTH_REFRESH_MS);
  window.setInterval(function () {
    if (document.visibilityState !== "hidden") {
      updateApprovalCountdowns();
    }
  }, 1000);
}

init();

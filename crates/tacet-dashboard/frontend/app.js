"use strict";

// All daemon-provided strings are rendered as plain text nodes via textContent.
// This file never builds markup from data and never calls the network directly:
// every request goes through the Rust Tauri commands.

const MAX_SESSIONS_RENDERED = 500;
const MAX_ARCHIVE_TURNS = 200;
const MAX_LIVE_EVENTS = 500;
const SESSION_PAGE_SIZE = 50;
const ARCHIVE_PAGE_SIZE = 20;
const METRICS_PAGE_SIZE = 50;
const HEALTH_REFRESH_MS = 15000;

const state = {
  backendReady: false,
  sessions: [],
  sessionsNextBefore: null,
  sessionsTruncatedNote: null,
  selectedSession: null,
  detail: null,
  archiveNotice: "",
  archiveTurns: [],
  archiveNextBefore: null,
  archiveSession: null,
  archiveError: null,
  archiveLoading: false,
  metrics: null,
  livePaused: false,
  pendingHealth: false,
};

function tauriApi() {
  if (
    window.__TAURI__ &&
    window.__TAURI__.core &&
    window.__TAURI__.event &&
    typeof window.__TAURI__.core.invoke === "function"
  ) {
    return window.__TAURI__;
  }
  return null;
}

async function invokeCommand(command, args) {
  const api = tauriApi();
  if (!api) {
    throw new Error(
      "Interface Tauri indisponible : lancez l'application desktop avec cargo run -p tacet-dashboard."
    );
  }
  return api.core.invoke(command, args || {});
}

function errorMessage(error) {
  if (error === null || error === undefined) {
    return "Erreur inconnue.";
  }
  if (typeof error === "string") {
    return error;
  }
  if (typeof error.message === "string") {
    return error.message;
  }
  return String(error);
}

function byId(id) {
  return document.getElementById(id);
}

function make(tag, className, text) {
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

function showMessage(container, text, className) {
  clear(container);
  container.appendChild(make("p", className || "muted", text));
}

function showError(container, message) {
  clear(container);
  container.appendChild(make("div", "error-box", message));
}

function showLoading(container, label) {
  showMessage(container, label || "Chargement…", "muted");
}

function statBox(label, value) {
  const box = make("div", "stat");
  box.appendChild(make("div", "stat-label", label));
  box.appendChild(make("div", "stat-value", value));
  return box;
}

function badge(text, className) {
  return make("span", "badge " + (className || ""), text);
}

function appendExpandable(container, content) {
  if (!content) {
    return;
  }
  const pre = make("pre", "text-block");
  pre.textContent = content.preview || "";
  container.appendChild(pre);
  if (content.truncated) {
    const controls = make("div", "message-controls");
    controls.appendChild(
      make("span", "muted small", String(content.total_chars) + " caractères au total")
    );
    const toggle = make("button", "secondary", "Afficher tout");
    toggle.type = "button";
    let expanded = false;
    toggle.addEventListener("click", function () {
      expanded = !expanded;
      pre.textContent = expanded ? content.full || "" : content.preview || "";
      toggle.textContent = expanded ? "Réduire" : "Afficher tout";
    });
    controls.appendChild(toggle);
    container.appendChild(controls);
  }
}

/* Configuration banner */

async function initConfig() {
  const banner = byId("config-banner");
  try {
    const view = await invokeCommand("dashboard_config");
    clear(banner);
    if (view.error) {
      banner.className = "banner error";
      banner.textContent = view.error;
      state.backendReady = false;
    } else {
      banner.className = "banner ok";
      banner.textContent = "API locale : " + view.api_url + " (lecture seule)";
      state.backendReady = true;
    }
  } catch (error) {
    banner.className = "banner error";
    banner.textContent = errorMessage(error);
    state.backendReady = false;
  }
}

/* Health panel */

async function refreshHealth() {
  if (state.pendingHealth) {
    return;
  }
  state.pendingHealth = true;
  const container = byId("health-content");
  if (!container.firstChild) {
    showLoading(container, "Chargement de la santé…");
  }
  try {
    const view = await invokeCommand("fetch_health");
    renderHealth(view);
  } catch (error) {
    showError(container, errorMessage(error));
  } finally {
    state.pendingHealth = false;
  }
}

function renderHealth(view) {
  const container = byId("health-content");
  clear(container);
  const grid = make("div", "grid");
  grid.appendChild(statBox("État", view.state_label));
  grid.appendChild(statBox("PID", view.pid));
  grid.appendChild(statBox("Démarré", view.started_at_label));
  grid.appendChild(statBox("Tours terminés", view.turns_completed_label));
  grid.appendChild(statBox("Tours en échec", view.turns_failed_label));
  grid.appendChild(statBox("Dernier tour", view.last_turn_at_label));
  container.appendChild(grid);

  container.appendChild(make("div", "section-label", "Planificateur"));
  const scheduler = view.scheduler;
  const schedulerGrid = make("div", "grid");
  schedulerGrid.appendChild(statBox("Jobs actifs", scheduler.enabled_jobs_label));
  schedulerGrid.appendChild(statBox("Prochaine échéance", scheduler.next_due_at_label));
  schedulerGrid.appendChild(statBox("Dernier run", scheduler.last_run_at_label));
  schedulerGrid.appendChild(statBox("Job du dernier run", scheduler.last_run_job_id));
  schedulerGrid.appendChild(statBox("Résultat", scheduler.last_run_outcome));
  schedulerGrid.appendChild(statBox("Tokens du dernier run", scheduler.last_run_tokens_label));
  schedulerGrid.appendChild(statBox("Plafond tours / jour", scheduler.max_turns_per_day_label));
  schedulerGrid.appendChild(statBox("Plafond tokens / jour", scheduler.max_tokens_per_day_label));
  container.appendChild(schedulerGrid);
  container.appendChild(
    make(
      "p",
      "footnote",
      "Rafraîchissement automatique toutes les " + view.refresh_hint_seconds + " secondes."
    )
  );
}

/* Sessions list */

async function refreshSessions() {
  state.sessions = [];
  state.sessionsNextBefore = null;
  state.sessionsTruncatedNote = null;
  const container = byId("sessions-content");
  showLoading(container, "Chargement des sessions…");
  try {
    const page = await invokeCommand("fetch_sessions", { limit: SESSION_PAGE_SIZE });
    state.sessions = page.sessions.slice(0, MAX_SESSIONS_RENDERED);
    state.sessionsNextBefore = page.next_before;
    state.sessionsTruncatedNote = page.truncated
      ? "Page tronquée par sécurité à " + MAX_SESSIONS_RENDERED + " sessions."
      : null;
    renderSessionList();
  } catch (error) {
    showError(container, errorMessage(error));
  }
}

async function loadMoreSessions() {
  if (!state.sessionsNextBefore || state.sessions.length >= MAX_SESSIONS_RENDERED) {
    return;
  }
  const before = state.sessionsNextBefore;
  const button = byId("sessions-load-more");
  if (button) {
    button.disabled = true;
    button.textContent = "Chargement…";
  }
  try {
    const page = await invokeCommand("fetch_sessions", {
      limit: SESSION_PAGE_SIZE,
      before: before,
    });
    const room = MAX_SESSIONS_RENDERED - state.sessions.length;
    const incoming = page.sessions.slice(0, Math.max(room, 0));
    state.sessions = state.sessions.concat(incoming);
    state.sessionsNextBefore = page.next_before;
    state.sessionsTruncatedNote = page.truncated
      ? "Page tronquée par sécurité à " + MAX_SESSIONS_RENDERED + " sessions."
      : null;
    renderSessionList();
  } catch (error) {
    if (button) {
      button.disabled = false;
      button.textContent = "Charger plus";
    }
    const container = byId("sessions-content");
    container.appendChild(make("div", "error-box", errorMessage(error)));
  }
}

function renderSessionList() {
  const container = byId("sessions-content");
  clear(container);
  if (state.sessions.length === 0) {
    container.appendChild(make("p", "muted", "Aucune session pour le moment."));
    return;
  }
  for (const session of state.sessions) {
    const item = make("button", "session-item");
    item.type = "button";
    if (state.selectedSession === session.id) {
      item.classList.add("selected");
    }
    item.appendChild(make("div", "session-id", session.id_label));
    item.appendChild(make("div", "session-meta", session.summary_label));
    item.appendChild(
      make("div", "session-meta", "Créée : " + session.created_at_label)
    );
    item.appendChild(
      make("div", "session-meta", "Mise à jour : " + session.updated_at_label)
    );
    item.addEventListener("click", function () {
      selectSession(session.id);
    });
    container.appendChild(item);
  }
  if (state.sessionsTruncatedNote) {
    container.appendChild(make("p", "footnote", state.sessionsTruncatedNote));
  }
  if (
    state.sessionsNextBefore &&
    state.sessions.length < MAX_SESSIONS_RENDERED
  ) {
    const more = make("button", "secondary load-more", "Charger plus");
    more.type = "button";
    more.id = "sessions-load-more";
    more.addEventListener("click", loadMoreSessions);
    container.appendChild(more);
  } else if (
    state.sessionsNextBefore &&
    state.sessions.length >= MAX_SESSIONS_RENDERED
  ) {
    container.appendChild(
      make(
        "p",
        "footnote",
        "Limite d'affichage de " + MAX_SESSIONS_RENDERED + " sessions atteinte."
      )
    );
  }
}

/* Session detail, archive and metrics */

function setActiveTab(tab) {
  const tabs = ["messages", "archive", "metrics"];
  for (const name of tabs) {
    const button = byId("tab-" + name);
    const panel = byId("detail-" + name);
    const active = name === tab;
    button.classList.toggle("active", active);
    button.setAttribute("aria-selected", active ? "true" : "false");
    panel.classList.toggle("hidden", !active);
  }
}

async function selectSession(id) {
  state.selectedSession = id;
  state.detail = null;
  state.archiveTurns = [];
  state.archiveNextBefore = null;
  state.archiveSession = id;
  state.archiveError = null;
  state.archiveNotice = "";
  state.metrics = null;
  byId("selected-session").textContent = "Session : " + id;
  renderSessionList();
  setActiveTab("messages");

  const messagesPanel = byId("detail-messages");
  const archivePanel = byId("detail-archive");
  const metricsPanel = byId("detail-metrics");
  showLoading(messagesPanel, "Chargement des messages…");
  showLoading(archivePanel, "Chargement de l'archive…");
  showLoading(metricsPanel, "Chargement des métriques…");

  const detailPromise = invokeCommand("fetch_session", { session: id })
    .then(function (view) {
      if (state.selectedSession !== id) {
        return;
      }
      state.detail = view;
      renderMessages();
    })
    .catch(function (error) {
      if (state.selectedSession === id) {
        showError(messagesPanel, errorMessage(error));
      }
    });

  const archivePromise = invokeCommand("fetch_archive", {
    session: id,
    limit: ARCHIVE_PAGE_SIZE,
  })
    .then(function (view) {
      if (state.selectedSession !== id) {
        return;
      }
      state.archiveNotice = view.notice || "";
      state.archiveTurns = view.turns.slice(0, MAX_ARCHIVE_TURNS);
      state.archiveNextBefore = view.next_before;
      renderArchive();
    })
    .catch(function (error) {
      if (state.selectedSession === id) {
        showError(archivePanel, errorMessage(error));
      }
    });

  const metricsPromise = invokeCommand("fetch_metrics", {
    session: id,
    limit: METRICS_PAGE_SIZE,
  })
    .then(function (view) {
      if (state.selectedSession !== id) {
        return;
      }
      state.metrics = view;
      renderMetrics();
    })
    .catch(function (error) {
      if (state.selectedSession === id) {
        showError(metricsPanel, errorMessage(error));
      }
    });

  await Promise.allSettled([detailPromise, archivePromise, metricsPromise]);
}

function renderMessages() {
  const container = byId("detail-messages");
  const view = state.detail;
  if (!view) {
    return;
  }
  clear(container);
  if (view.empty_message) {
    container.appendChild(make("p", "muted", view.empty_message));
    return;
  }
  if (view.truncated) {
    container.appendChild(
      make(
        "p",
        "footnote",
        "Affichage limité à " +
          view.count +
          " messages sur " +
          view.total_messages +
          " renvoyés par le daemon."
      )
    );
  }
  for (const message of view.messages) {
    const card = make("article", "card");
    const head = make("div", "card-head");
    head.appendChild(badge(message.role_label, "role-" + message.role));
    head.appendChild(make("span", "muted small", "position " + message.position));
    head.appendChild(make("span", "muted small", message.created_at_label));
    card.appendChild(head);
    appendExpandable(card, message.content);
    container.appendChild(card);
  }
}

async function loadMoreArchive() {
  if (
    state.archiveLoading ||
    !state.selectedSession ||
    state.archiveNextBefore === null ||
    state.archiveTurns.length >= MAX_ARCHIVE_TURNS
  ) {
    return;
  }
  state.archiveLoading = true;
  const session = state.selectedSession;
  const before = state.archiveNextBefore;
  renderArchive();
  try {
    const view = await invokeCommand("fetch_archive", {
      session: session,
      limit: ARCHIVE_PAGE_SIZE,
      before: before,
    });
    if (state.selectedSession !== session) {
      return;
    }
    const room = MAX_ARCHIVE_TURNS - state.archiveTurns.length;
    state.archiveTurns = state.archiveTurns.concat(view.turns.slice(0, Math.max(room, 0)));
    state.archiveNextBefore = view.next_before;
    state.archiveError = null;
  } catch (error) {
    if (state.selectedSession === session) {
      state.archiveError = errorMessage(error);
    }
  } finally {
    state.archiveLoading = false;
    if (state.selectedSession === session) {
      renderArchive();
    }
  }
}

function renderArchive() {
  const container = byId("detail-archive");
  if (!state.archiveNotice && state.archiveTurns.length === 0) {
    return;
  }
  clear(container);
  if (state.archiveNotice) {
    container.appendChild(make("div", "notice", state.archiveNotice));
  }
  if (state.archiveError) {
    container.appendChild(make("div", "error-box", state.archiveError));
  }
  if (state.archiveTurns.length === 0) {
    container.appendChild(make("p", "muted", "Aucun tour archivé pour cette session."));
  }
  for (const turn of state.archiveTurns) {
    const card = make("article", "card");
    const head = make("div", "card-head");
    head.appendChild(make("h3", "", "Tour archivé #" + turn.turn_index));
    head.appendChild(make("span", "muted small", turn.created_at_label));
    head.appendChild(make("span", "spacer"));
    head.appendChild(
      make(
        "span",
        "muted small",
        turn.total_entries + (turn.total_entries <= 1 ? " entrée" : " entrées")
      )
    );
    card.appendChild(head);

    if (turn.malformed) {
      card.appendChild(
        make(
          "p",
          "muted small",
          "Payload d'archive illisible ou inattendu ; contenu affiché en texte brut borné."
        )
      );
    }
    if (turn.fallback) {
      appendExpandable(card, turn.fallback);
    }
    if (turn.entries_truncated) {
      card.appendChild(
        make(
          "p",
          "footnote",
          "Affichage limité aux premières entrées de ce tour."
        )
      );
    }
    for (const entry of turn.entries) {
      const block = make("div", "archive-entry");
      const entryHead = make("div", "archive-entry-head");
      entryHead.appendChild(badge(entry.kind_label, "kind-" + entry.kind));
      if (entry.tool_name) {
        entryHead.appendChild(make("strong", "", entry.tool_name));
      }
      if (entry.call_id) {
        entryHead.appendChild(make("span", "muted small", "appel " + entry.call_id));
      }
      if (entry.vault_ref) {
        entryHead.appendChild(badge(entry.vault_ref, "vault"));
      }
      block.appendChild(entryHead);
      if (entry.note) {
        block.appendChild(make("p", "footnote", entry.note));
      }
      appendExpandable(block, entry.body);
      card.appendChild(block);
    }
    container.appendChild(card);
  }
  if (
    state.archiveNextBefore !== null &&
    state.archiveTurns.length < MAX_ARCHIVE_TURNS
  ) {
    const more = make(
      "button",
      "secondary load-more",
      state.archiveLoading ? "Chargement…" : "Charger plus de tours archivés"
    );
    more.type = "button";
    more.disabled = state.archiveLoading;
    more.addEventListener("click", loadMoreArchive);
    container.appendChild(more);
  } else if (state.archiveNextBefore !== null) {
    container.appendChild(
      make(
        "p",
        "footnote",
        "Limite d'affichage de " + MAX_ARCHIVE_TURNS + " tours archivés atteinte."
      )
    );
  }
}

function metricCell(label, value) {
  const cell = make("div", "metric-cell");
  cell.appendChild(make("div", "label", label));
  cell.appendChild(make("div", "value", value));
  return cell;
}

function renderMetrics() {
  const container = byId("detail-metrics");
  const view = state.metrics;
  if (!view) {
    return;
  }
  clear(container);
  if (view.empty_message) {
    container.appendChild(make("p", "muted", view.empty_message));
    return;
  }
  for (const row of view.rows) {
    const card = make("article", "card metric-card");
    const head = make("div", "card-head");
    head.appendChild(make("h3", "", "Tour #" + row.turn_index));
    head.appendChild(make("span", "muted small", row.created_at_label));
    card.appendChild(head);
    const grid = make("div", "metric-grid");
    grid.appendChild(metricCell("Tokens prompt", row.prompt_tokens_label));
    grid.appendChild(metricCell("Tokens complétion", row.completion_tokens_label));
    grid.appendChild(metricCell("Tokens en cache", row.cached_tokens_label));
    grid.appendChild(metricCell("Tokens totaux", row.total_tokens_label));
    grid.appendChild(metricCell("Appels d'outils", row.tool_calls_label));
    grid.appendChild(metricCell("Chars bruts outils", row.raw_tool_chars_label));
    grid.appendChild(metricCell("Chars envoyés LLM", row.sent_tool_chars_label));
    grid.appendChild(metricCell("Chars économisés", row.saved_tool_chars_label));
    grid.appendChild(metricCell("Durée Rust", row.tool_rust_ms_label));
    grid.appendChild(metricCell("Durée LLM", row.llm_ms_label));
    grid.appendChild(metricCell("Compactions historique", row.history_compactions_label));
    grid.appendChild(metricCell("Chars compactés", row.history_compacted_chars_label));
    card.appendChild(grid);
    container.appendChild(card);
  }
}

/* Live telemetry feed */

function applyLiveStatus(update) {
  const statusBadge = byId("live-status");
  const status = update.status || "stopped";
  const label = update.label || "Arrêté";
  statusBadge.textContent = label;
  statusBadge.className = "badge status-" + status;
  const running = status !== "stopped";
  state.livePaused = Boolean(update.paused);
  const startButton = byId("live-start");
  const pauseButton = byId("live-pause");
  const stopButton = byId("live-stop");
  startButton.disabled = running;
  stopButton.disabled = !running;
  pauseButton.disabled = !running;
  pauseButton.textContent = update.paused ? "Reprendre" : "Pause";

  let detail = update.detail || "";
  if (update.paused) {
    detail = detail ? detail + " Flux en pause." : "Flux en pause.";
  }
  if (update.buffered > 0) {
    detail =
      (detail ? detail + " " : "") +
      update.buffered +
      " événement(s) en mémoire.";
  }
  if (!detail) {
    detail = running ? "Connexion au flux live…" : "Flux arrêté.";
  }
  byId("live-detail").textContent = detail;
}

function trimLiveList() {
  const list = byId("live-list");
  while (list.children.length > MAX_LIVE_EVENTS) {
    list.removeChild(list.firstChild);
  }
  const empty = byId("live-empty");
  if (list.children.length > 0) {
    empty.classList.add("hidden");
  } else {
    empty.classList.remove("hidden");
  }
}

function appendLiveNotice(level, message) {
  const row = make("div", "live-row" + (level === "error" ? " error" : ""));
  const head = make("div", "live-row-head");
  head.appendChild(badge(level === "error" ? "Erreur" : "Info", level === "error" ? "kind-unknown" : ""));
  head.appendChild(make("span", "live-meta", "flux live"));
  row.appendChild(head);
  row.appendChild(make("div", "", message));
  byId("live-list").appendChild(row);
  trimLiveList();
}

function appendLiveEvent(event) {
  const row = make("div", "live-row");
  const head = make("div", "live-row-head");
  head.appendChild(badge(event.event_label, ""));
  head.appendChild(make("span", "session-id", event.session_id));
  head.appendChild(make("span", "live-meta", event.time_label));
  head.appendChild(make("span", "live-meta", event.cursor_label));
  row.appendChild(head);
  if (event.summary) {
    row.appendChild(make("div", "", event.summary));
  }
  if (event.metrics) {
    const metricsLine = make("div", "live-meta");
    metricsLine.textContent =
      event.metrics.prompt_completion_label +
      " · " +
      event.metrics.cached_label +
      " · " +
      event.metrics.chars_label +
      " · " +
      event.metrics.history_label;
    row.appendChild(metricsLine);
  } else if (event.detail && event.detail !== event.summary) {
    row.appendChild(make("div", "live-meta", event.detail));
  }
  byId("live-list").appendChild(row);
  trimLiveList();
}

function handleLiveUpdate(update) {
  if (!update) {
    return;
  }
  if (update.kind === "status") {
    applyLiveStatus(update);
  } else if (update.kind === "event") {
    appendLiveEvent(update.event);
  } else if (update.kind === "notice") {
    appendLiveNotice(update.level, update.message);
  }
}

function statusViewToUpdate(view) {
  return {
    kind: "status",
    status: view.status,
    label: view.label,
    paused: view.paused,
    buffered: view.buffered,
    detail: view.running ? "" : view.last_error || "Flux arrêté.",
  };
}

async function startLive() {
  const button = byId("live-start");
  button.disabled = true;
  try {
    const view = await invokeCommand("start_live");
    applyLiveStatus(statusViewToUpdate(view));
  } catch (error) {
    appendLiveNotice("error", errorMessage(error));
    button.disabled = false;
    byId("live-detail").textContent = errorMessage(error);
  }
}

async function togglePauseLive() {
  const button = byId("live-pause");
  button.disabled = true;
  try {
    const command = state.livePaused ? "resume_live" : "pause_live";
    const view = await invokeCommand(command);
    applyLiveStatus(statusViewToUpdate(view));
  } catch (error) {
    appendLiveNotice("error", errorMessage(error));
    button.disabled = false;
  }
}

async function stopLive() {
  const button = byId("live-stop");
  button.disabled = true;
  try {
    const view = await invokeCommand("stop_live");
    applyLiveStatus(statusViewToUpdate(view));
  } catch (error) {
    appendLiveNotice("error", errorMessage(error));
    button.disabled = false;
  }
}

async function listenLiveUpdates() {
  const api = tauriApi();
  if (!api) {
    return;
  }
  try {
    await api.event.listen("live-update", function (event) {
      handleLiveUpdate(event.payload);
    });
  } catch (error) {
    appendLiveNotice("error", "Écoute du flux live impossible : " + errorMessage(error));
  }
}

function bindEvents() {
  byId("health-refresh").addEventListener("click", refreshHealth);
  byId("sessions-refresh").addEventListener("click", refreshSessions);
  byId("tab-messages").addEventListener("click", function () {
    setActiveTab("messages");
  });
  byId("tab-archive").addEventListener("click", function () {
    setActiveTab("archive");
  });
  byId("tab-metrics").addEventListener("click", function () {
    setActiveTab("metrics");
  });
  byId("live-start").addEventListener("click", startLive);
  byId("live-pause").addEventListener("click", togglePauseLive);
  byId("live-stop").addEventListener("click", stopLive);
}

async function init() {
  bindEvents();
  await initConfig();
  await listenLiveUpdates();
  await Promise.allSettled([refreshHealth(), refreshSessions()]);
  if (state.backendReady) {
    await startLive();
  } else {
    byId("live-detail").textContent =
      "Flux live en attente d'une configuration valide.";
  }
  window.setInterval(function () {
    if (!document.hidden) {
      refreshHealth();
    }
  }, HEALTH_REFRESH_MS);
}

init();

import { useState } from "react";
import {
  CheckCircle2,
  Code2,
  KeyRound,
  LogOut,
  RefreshCw,
  Server,
  ShieldCheck,
  Trash2,
} from "lucide-react";
import type {
  AuthStatus,
  DashboardConfigView,
  HealthView,
  PairedSessionInfo,
} from "../types";
import { formatTimestamp } from "../lib/httpTransport";

interface SettingsViewProps {
  config: DashboardConfigView | null;
  authStatus: AuthStatus;
  health: HealthView | null;
  devMode: boolean;
  pairedSessions: PairedSessionInfo[];
  currentAuthSessionId: string | null;
  onToggleDevMode: (enabled: boolean) => void;
  onConnectDaemon: (url: string) => Promise<void>;
  onPairWithCode: (code: string) => Promise<void>;
  onSetBearerToken: (token: string) => Promise<void>;
  onLogout: () => Promise<void>;
  onRefreshPairedSessions: () => Promise<void>;
  onRevokePairedSession: (id: string, isCurrent: boolean) => void;
}

export function SettingsView({
  config,
  authStatus,
  health,
  devMode,
  pairedSessions,
  currentAuthSessionId,
  onToggleDevMode,
  onConnectDaemon,
  onPairWithCode,
  onSetBearerToken,
  onLogout,
  onRefreshPairedSessions,
  onRevokePairedSession,
}: SettingsViewProps) {
  const [serverUrl, setServerUrl] = useState(
    config?.api_url || "http://127.0.0.1:7878",
  );
  const [pairingCode, setPairingCode] = useState("");
  const [bearerToken, setBearerToken] = useState("");
  const [busy, setBusy] = useState(false);

  const handleConnect = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!serverUrl.trim() || busy) return;
    setBusy(true);
    try {
      await onConnectDaemon(serverUrl.trim());
    } finally {
      setBusy(false);
    }
  };

  const handlePair = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!pairingCode.trim() || busy) return;
    setBusy(true);
    try {
      await onPairWithCode(pairingCode.trim());
      setPairingCode("");
    } finally {
      setBusy(false);
    }
  };

  const handleToken = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!bearerToken.trim() || busy) return;
    setBusy(true);
    try {
      await onSetBearerToken(bearerToken.trim());
      setBearerToken("");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="h-full overflow-y-auto px-6 py-6 sm:px-10">
      <div className="mx-auto max-w-3xl space-y-6">
        <div>
          <h1 className="text-xl font-semibold text-white">Réglages</h1>
          <p className="mt-1 text-sm text-zinc-400">
            Connectez votre serveur Tacet (local ou VPS Tailscale), sécurisez
            votre session et choisissez votre mode d'affichage.
          </p>
        </div>

        {/* Mode Développeur toggle */}
        <section className="rounded-2xl border border-zinc-800 bg-zinc-900/70 p-5">
          <div className="flex items-center justify-between gap-4">
            <div className="flex items-start gap-3">
              <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-amber-500/15 text-amber-400">
                <Code2 className="h-5 w-5" />
              </div>
              <div>
                <h2 className="text-sm font-semibold text-white">
                  Mode Développeur
                </h2>
                <p className="mt-0.5 text-xs text-zinc-400">
                  Active les outils avancés pour le code : équipe multi-agents,
                  validation de Pull Requests, permissions détaillées, audit et
                  arrêt d'urgence.
                </p>
              </div>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={devMode}
              onClick={() => onToggleDevMode(!devMode)}
              className={
                devMode
                  ? "relative inline-flex h-6 w-11 shrink-0 cursor-pointer rounded-full bg-amber-500 transition-colors"
                  : "relative inline-flex h-6 w-11 shrink-0 cursor-pointer rounded-full bg-zinc-700 transition-colors"
              }
            >
              <span
                className={
                  devMode
                    ? "pointer-events-none mt-0.5 inline-block h-5 w-5 translate-x-5 rounded-full bg-zinc-950 shadow transition"
                    : "pointer-events-none mt-0.5 inline-block h-5 w-5 translate-x-0.5 rounded-full bg-white shadow transition"
                }
              />
            </button>
          </div>
        </section>

        {/* Server connection */}
        <section className="rounded-2xl border border-zinc-800 bg-zinc-900/70 p-5 space-y-4">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2 text-sm font-semibold text-white">
              <Server className="h-4 w-4 text-amber-400" />
              <span>Serveur Tacet (local ou VPS)</span>
            </div>
            {health && (
              <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2.5 py-0.5 text-xs font-medium text-emerald-300">
                <CheckCircle2 className="h-3 w-3" />
                {health.state_label}
              </span>
            )}
          </div>

          <form onSubmit={(e) => void handleConnect(e)} className="flex gap-2">
            <input
              type="text"
              value={serverUrl}
              onChange={(e) => setServerUrl(e.target.value)}
              placeholder="http://127.0.0.1:7878 ou https://mon-vps.example.com"
              className="flex-1 rounded-xl border border-zinc-800 bg-zinc-950 px-3.5 py-2 text-sm text-zinc-100 placeholder-zinc-500 outline-none focus:border-amber-500/50"
            />
            <button
              type="submit"
              disabled={busy}
              className="rounded-xl bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-amber-400 disabled:opacity-40"
            >
              Connecter
            </button>
          </form>
          <p className="text-xs text-zinc-500">
            En local, laissez{" "}
            <code className="rounded bg-zinc-800 px-1 py-0.5 text-zinc-300">
              http://127.0.0.1:7878
            </code>
            . Pour un VPS distant, utilisez son adresse{" "}
            <code className="rounded bg-zinc-800 px-1 py-0.5 text-zinc-300">
              https://
            </code>{" "}
            (Tailscale Serve).
          </p>
        </section>

        {/* Authentication / Pairing */}
        <section className="rounded-2xl border border-zinc-800 bg-zinc-900/70 p-5 space-y-4">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2 text-sm font-semibold text-white">
              <KeyRound className="h-4 w-4 text-amber-400" />
              <span>Session &amp; Appairage</span>
            </div>
            <span
              className={
                authStatus.authenticated
                  ? "inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2.5 py-0.5 text-xs font-medium text-emerald-300"
                  : "rounded-full bg-zinc-800 px-2.5 py-0.5 text-xs text-zinc-400"
              }
            >
              {authStatus.authenticated ? (
                <>
                  <ShieldCheck className="h-3.5 w-3.5" />
                  {authStatus.mode === "paired"
                    ? "Session appairée"
                    : "Jeton actif"}
                </>
              ) : (
                "Non connecté"
              )}
            </span>
          </div>

          <form onSubmit={(e) => void handlePair(e)} className="space-y-2">
            <label className="block text-xs font-medium text-zinc-300">
              Code d'appairage à usage unique (recommandé — débloque aussi les
              approbations d'outils)
            </label>
            <div className="flex gap-2">
              <input
                type="password"
                value={pairingCode}
                onChange={(e) => setPairingCode(e.target.value)}
                placeholder="Collez le code d'appairage…"
                className="flex-1 rounded-xl border border-zinc-800 bg-zinc-950 px-3.5 py-2 text-sm text-zinc-100 placeholder-zinc-500 outline-none focus:border-amber-500/50"
              />
              <button
                type="submit"
                disabled={!pairingCode.trim() || busy}
                className="rounded-xl bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-amber-400 disabled:opacity-40"
              >
                Appairer
              </button>
            </div>
          </form>

          <form onSubmit={(e) => void handleToken(e)} className="space-y-2">
            <label className="block text-xs font-medium text-zinc-400">
              Ou jeton API local (optionnel)
            </label>
            <div className="flex gap-2">
              <input
                type="password"
                value={bearerToken}
                onChange={(e) => setBearerToken(e.target.value)}
                placeholder="Jeton Bearer local…"
                className="flex-1 rounded-xl border border-zinc-800 bg-zinc-950 px-3.5 py-2 text-sm text-zinc-100 placeholder-zinc-500 outline-none focus:border-amber-500/50"
              />
              <button
                type="submit"
                disabled={!bearerToken.trim() || busy}
                className="rounded-xl border border-zinc-700 bg-zinc-800 px-4 py-2 text-xs font-medium text-zinc-200 transition hover:bg-zinc-700 disabled:opacity-40"
              >
                Utiliser
              </button>
            </div>
          </form>

          {authStatus.authenticated && (
            <div className="pt-1">
              <button
                type="button"
                onClick={() => void onLogout()}
                className="inline-flex items-center gap-1.5 rounded-xl border border-zinc-800 bg-zinc-950 px-3.5 py-2 text-xs font-medium text-zinc-300 transition hover:border-red-500/40 hover:text-red-300"
              >
                <LogOut className="h-3.5 w-3.5" />
                Se déconnecter
              </button>
            </div>
          )}

          {/* Paired sessions list */}
          <div className="border-t border-zinc-800/80 pt-4 space-y-3">
            <div className="flex items-center justify-between gap-2">
              <h3 className="text-xs font-semibold text-zinc-200">
                Appareils &amp; sessions appairées ({pairedSessions.length})
              </h3>
              <button
                type="button"
                onClick={() => void onRefreshPairedSessions()}
                className="inline-flex items-center gap-1 rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-[11px] font-medium text-zinc-300 transition hover:bg-zinc-800"
              >
                <RefreshCw className="h-3 w-3" />
                Actualiser
              </button>
            </div>

            {pairedSessions.length === 0 ? (
              <p className="text-xs text-zinc-500">
                Aucune session appairée active sur ce serveur.
              </p>
            ) : (
              <div className="space-y-2">
                {pairedSessions.map((sess) => {
                  const isCurrent =
                    currentAuthSessionId !== null &&
                    sess.id === currentAuthSessionId;
                  return (
                    <div
                      key={sess.id}
                      className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-zinc-800 bg-zinc-950/70 px-3.5 py-2.5"
                    >
                      <div className="min-w-0 space-y-0.5">
                        <div className="flex items-center gap-2 text-xs font-medium text-zinc-100">
                          <span className="truncate font-mono">{sess.id}</span>
                          {isCurrent && (
                            <span className="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                              Session actuelle
                            </span>
                          )}
                        </div>
                        <div className="text-[11px] text-zinc-500">
                          Créée : {formatTimestamp(sess.created_at)} · Dernière
                          activité : {formatTimestamp(sess.last_seen_at)} ·
                          Expire : {formatTimestamp(sess.expires_at)}
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => onRevokePairedSession(sess.id, isCurrent)}
                        className="inline-flex items-center gap-1 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1 text-xs font-medium text-zinc-300 transition hover:border-red-500/50 hover:text-red-300"
                      >
                        <Trash2 className="h-3 w-3" />
                        Révoquer
                      </button>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </section>

        {/* Health summary */}
        {health && (
          <section className="rounded-2xl border border-zinc-800 bg-zinc-900/50 p-5">
            <h2 className="text-sm font-semibold text-white">
              État du service
            </h2>
            <dl className="mt-3 grid grid-cols-2 gap-3 text-xs sm:grid-cols-3">
              <div className="rounded-xl bg-zinc-950/70 p-3">
                <dt className="text-zinc-500">Tours réussis</dt>
                <dd className="mt-1 text-base font-semibold text-zinc-100">
                  {health.turns_completed}
                </dd>
              </div>
              <div className="rounded-xl bg-zinc-950/70 p-3">
                <dt className="text-zinc-500">Routines actives</dt>
                <dd className="mt-1 text-base font-semibold text-zinc-100">
                  {health.scheduler_enabled_jobs}
                </dd>
              </div>
              <div className="rounded-xl bg-zinc-950/70 p-3">
                <dt className="text-zinc-500">Dernière activité</dt>
                <dd className="mt-1 truncate text-sm font-medium text-zinc-200">
                  {health.last_turn_at}
                </dd>
              </div>
            </dl>
          </section>
        )}
      </div>
    </div>
  );
}

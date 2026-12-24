import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  getAuthBadgeText,
  getDrawerAuthStatusText,
  getHeaderAuthStatusText,
  isLocalAuthMode,
  isLocalSession,
  isLoopbackDaemonUrl,
  isRemoteAuthRequired,
} from "../src/lib/auth.ts";
import { createHttpTransport } from "../src/lib/httpTransport.ts";

describe("local vs remote auth helpers", () => {
  it("recognizes local IPC auth modes case-insensitively", () => {
    assert.equal(isLocalAuthMode("local_ipc"), true);
    assert.equal(isLocalAuthMode("local"), true);
    assert.equal(isLocalAuthMode("LOCAL_IPC"), true);
    assert.equal(isLocalAuthMode("  local  "), true);
    assert.equal(isLocalAuthMode("paired"), false);
    assert.equal(isLocalAuthMode("token"), false);
    assert.equal(isLocalAuthMode("none"), false);
    assert.equal(isLocalAuthMode(""), false);
    assert.equal(isLocalAuthMode(null), false);
    assert.equal(isLocalAuthMode(undefined), false);
  });

  it("classifies loopback HTTP and OS IPC daemon URLs as local", () => {
    assert.equal(isLoopbackDaemonUrl("http://127.0.0.1:7878"), true);
    assert.equal(isLoopbackDaemonUrl("http://localhost:7878/"), true);
    assert.equal(isLoopbackDaemonUrl("https://127.0.0.1:7878"), true);
    assert.equal(isLoopbackDaemonUrl("http://[::1]:7878"), true);
    assert.equal(isLoopbackDaemonUrl("unix:///var/run/tacet.sock"), true);
    assert.equal(isLoopbackDaemonUrl("ipc:///tacet"), true);
    assert.equal(isLoopbackDaemonUrl("\\\\.\\pipe\\tacet-daemon"), true);

    assert.equal(isLoopbackDaemonUrl("https://vps.example.com"), false);
    assert.equal(isLoopbackDaemonUrl("http://remote.example.com:7878"), false);
    assert.equal(isLoopbackDaemonUrl("not-a-url"), false);
    assert.equal(isLoopbackDaemonUrl(""), false);
    assert.equal(isLoopbackDaemonUrl(null), false);
  });

  it("resolves isLocalSession from backend mode or desktop loopback default", () => {
    // Explicit local_ipc / local backend mode always wins.
    assert.equal(
      isLocalSession({
        authStatus: { authenticated: true, mode: "local_ipc" },
        apiUrl: "https://vps.example.com",
        isDesktop: false,
      }),
      true,
    );
    assert.equal(
      isLocalSession({
        authStatus: { authenticated: true, mode: "local" },
        apiUrl: null,
        isDesktop: false,
      }),
      true,
    );

    // Desktop runtime keeps loopback/unset sessions local before backend IPC merges.
    assert.equal(
      isLocalSession({
        authStatus: { authenticated: false, mode: "none" },
        apiUrl: "http://127.0.0.1:7878",
        isDesktop: true,
      }),
      true,
    );
    assert.equal(
      isLocalSession({
        authStatus: { authenticated: true, mode: "paired" },
        apiUrl: "http://localhost:7878",
        isDesktop: true,
      }),
      true,
    );
    assert.equal(
      isLocalSession({
        authStatus: { authenticated: false, mode: "none" },
        apiUrl: "",
        isDesktop: true,
      }),
      true,
    );

    // Desktop pointed at a remote VPS uses remote pairing/auth UI.
    assert.equal(
      isLocalSession({
        authStatus: { authenticated: false, mode: "none" },
        apiUrl: "https://mon-vps.example.com",
        isDesktop: true,
      }),
      false,
    );
    assert.equal(
      isLocalSession({
        authStatus: { authenticated: true, mode: "paired" },
        apiUrl: "https://mon-vps.example.com",
        isDesktop: true,
      }),
      false,
    );

    // Browser/PWA without explicit local_ipc mode stays on cookie/token auth.
    assert.equal(
      isLocalSession({
        authStatus: { authenticated: false, mode: "none" },
        apiUrl: "http://127.0.0.1:7878",
        isDesktop: false,
      }),
      false,
    );
  });

  it("suppresses remote auth prompts and formats labels cleanly", () => {
    assert.equal(
      isRemoteAuthRequired({ authenticated: false, mode: "none" }, true),
      false,
    );
    assert.equal(
      isRemoteAuthRequired({ authenticated: false, mode: "none" }, false),
      true,
    );
    assert.equal(
      isRemoteAuthRequired({ authenticated: true, mode: "paired" }, false),
      false,
    );

    assert.equal(
      getAuthBadgeText({ authenticated: false, mode: "none" }, true),
      "Connexion locale sécurisée",
    );
    assert.equal(
      getAuthBadgeText({ authenticated: true, mode: "local_ipc" }, true),
      "Connexion locale sécurisée",
    );
    assert.equal(
      getAuthBadgeText({ authenticated: true, mode: "paired" }, false),
      "Session appairée",
    );
    assert.equal(
      getAuthBadgeText({ authenticated: true, mode: "token" }, false),
      "Jeton actif",
    );
    assert.equal(
      getAuthBadgeText({ authenticated: false, mode: "none" }, false),
      "Non connecté",
    );

    assert.equal(
      getHeaderAuthStatusText({ authenticated: false, mode: "none" }, true, true),
      "Connexion locale",
    );
    assert.equal(
      getHeaderAuthStatusText({ authenticated: false, mode: "none" }, false, true),
      "Hors ligne",
    );
    assert.equal(
      getHeaderAuthStatusText({ authenticated: true, mode: "paired" }, true, false),
      "Session active",
    );
    assert.equal(
      getHeaderAuthStatusText({ authenticated: false, mode: "none" }, true, false),
      "Connexion",
    );

    assert.equal(
      getDrawerAuthStatusText({ authenticated: false, mode: "none" }, true),
      "Connexion locale (sans jeton)",
    );
    assert.equal(
      getDrawerAuthStatusText({ authenticated: true, mode: "paired" }, false),
      "Session active",
    );
    assert.equal(
      getDrawerAuthStatusText({ authenticated: false, mode: "none" }, false),
      "Non connecté",
    );
  });

  it("maps local_ipc/local mode returned by GET /v1/auth/sessions", async () => {
    const localIpcTransport = createHttpTransport({
      fetchImpl: async () =>
        new Response(JSON.stringify({ mode: "local_ipc", sessions: [] }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
    });
    assert.deepEqual(await localIpcTransport.api.authStatus(), {
      authenticated: true,
      mode: "local_ipc",
    });

    const localTransport = createHttpTransport({
      fetchImpl: async () =>
        new Response(JSON.stringify({ auth_mode: "local", sessions: [] }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
    });
    assert.deepEqual(await localTransport.api.authStatus(), {
      authenticated: true,
      mode: "local",
    });

    const pairedTransport = createHttpTransport({
      fetchImpl: async () =>
        new Response(
          JSON.stringify({ current_session_id: "sess-1", sessions: [] }),
          {
            status: 200,
            headers: { "Content-Type": "application/json" },
          },
        ),
    });
    assert.deepEqual(await pairedTransport.api.authStatus(), {
      authenticated: true,
      mode: "paired",
    });
  });
});

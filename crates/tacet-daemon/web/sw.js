"use strict";

// Static shell cache only: never intercepts /v1/* API or SSE responses.
const CACHE_NAME = "tacet-shell-v1";
const SHELL_ASSETS = ["/", "/app/styles.css", "/app/app.js", "/manifest.webmanifest", "/icon.svg"];
self.addEventListener("install", (event) => {
  event.waitUntil(caches.open(CACHE_NAME).then((c) => c.addAll(SHELL_ASSETS)).then(() => self.skipWaiting()));
});
self.addEventListener("activate", (event) => {
  event.waitUntil(caches.keys().then((keys) => Promise.all(keys.filter((k) => k !== CACHE_NAME).map((k) => caches.delete(k)))).then(() => self.clients.claim()));
});
self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (req.method !== "GET") return;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  if (url.pathname === "/v1" || url.pathname.indexOf("/v1/") === 0) return;
  if ((req.headers.get("accept") || "").includes("text/event-stream")) return;
  const path = req.mode === "navigate" ? "/" : url.pathname;
  if (!SHELL_ASSETS.includes(path)) return;
  event.respondWith(caches.match(path).then((cached) => cached || fetch(req).then((res) => {
    if (res && res.ok && res.type === "basic") {
      const copy = res.clone();
      caches.open(CACHE_NAME).then((c) => c.put(path, copy));
    }
    return res;
  })));
});

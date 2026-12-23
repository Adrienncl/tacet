"use strict";

// Static app-shell cache only. API (`/v1/*`) and SSE responses are never
// intercepted, cached, or served offline: the panel always needs the live
// daemon for data and writes. Offline launch serves the shell only.
const CACHE_NAME = "tacet-shell-v4";
const SHELL_ASSETS = [
  "/",
  "/assets/index.css",
  "/assets/app.js",
  "/manifest.webmanifest",
  "/icon.svg",
  "/icon-192.png",
  "/icon-512.png",
  "/icon-maskable-512.png",
  "/apple-touch-icon.png"
];
self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) => cache.addAll(SHELL_ASSETS))
      .then(() => self.skipWaiting())
  );
});
self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(keys.filter((key) => key !== CACHE_NAME).map((key) => caches.delete(key)))
      )
      .then(() => self.clients.claim())
  );
});
self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (req.method !== "GET") return;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  // Never touch API or SSE traffic, even if a path is later added to the shell.
  if (url.pathname === "/v1" || url.pathname.indexOf("/v1/") === 0) return;
  if ((req.headers.get("accept") || "").includes("text/event-stream")) return;
  const path = req.mode === "navigate" ? "/" : url.pathname;
  if (!SHELL_ASSETS.includes(path)) return;
  event.respondWith(
    caches.match(path).then(
      (cached) =>
        cached ||
        fetch(req).then((res) => {
          if (res && res.ok && res.type === "basic") {
            const copy = res.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put(path, copy));
          }
          return res;
        })
    )
  );
});

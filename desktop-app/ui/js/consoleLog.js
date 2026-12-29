(function () {
  "use strict";

  const MAX_ENTRIES = 1000;
  const t0Perf = typeof performance !== "undefined" ? performance.now() : Date.now();
  const entries = [];
  const listeners = new Set();
  const seenBackendIds = new Set();

  const origConsole = {
    log: console.log ? console.log.bind(console) : () => {},
    info: console.info ? console.info.bind(console) : () => {},
    warn: console.warn ? console.warn.bind(console) : () => {},
    error: console.error ? console.error.bind(console) : () => {},
  };

  function elapsedMs() {
    const now = typeof performance !== "undefined" ? performance.now() : Date.now();
    return Math.max(0, Math.round(now - t0Perf));
  }

  function formatTimestamp(date = new Date()) {
    const hh = String(date.getHours()).padStart(2, "0");
    const mm = String(date.getMinutes()).padStart(2, "0");
    const ss = String(date.getSeconds()).padStart(2, "0");
    const ms = String(date.getMilliseconds()).padStart(3, "0");
    return `${hh}:${mm}:${ss}.${ms}`;
  }

  function stringifyArg(arg) {
    if (arg instanceof Error) {
      return arg.stack || `${arg.name}: ${arg.message}`;
    }
    if (typeof arg === "string") return arg;
    if (arg === undefined) return "undefined";
    if (arg === null) return "null";
    if (typeof arg === "object") {
      try {
        const json = JSON.stringify(arg);
        return json.length > 400 ? `${json.slice(0, 400)}…` : json;
      } catch (_) {
        return String(arg);
      }
    }
    return String(arg);
  }

  function normalizeLevel(level) {
    const l = String(level || "info").toLowerCase();
    if (l === "error" || l === "err") return "error";
    if (l === "warn" || l === "warning") return "warn";
    return "info";
  }

  function notify() {
    listeners.forEach((fn) => {
      try {
        fn();
      } catch (_) {
        // Ignore subscriber errors to keep logger resilient
      }
    });
  }

  function pushEntry(entry) {
    entries.push(entry);
    if (entries.length > MAX_ENTRIES) {
      entries.splice(0, entries.length - MAX_ENTRIES);
    }
    notify();
  }

  function record(level, source, message, extra = {}) {
    pushEntry({
      origin: extra.origin || "ui",
      backendId: extra.backendId ?? null,
      level: normalizeLevel(level),
      source: String(source || "app"),
      message: String(message ?? ""),
      timestamp: extra.timestamp || formatTimestamp(),
      relMs: extra.relMs ?? elapsedMs(),
    });
  }

  function summarizeEvent(eventName, payload) {
    if (eventName === "battery-live" && payload) {
      const agg = payload.aggregate || {};
      const path = payload.power_path || {};
      const pct = typeof agg.charge_percent === "number" ? `${agg.charge_percent.toFixed(1)}%` : "—";
      const watts = typeof path.smoothed_rate_w === "number" ? `${path.smoothed_rate_w.toFixed(2)}W` : "—";
      return `soc=${pct} state=${path.state || "?"} rate=${watts}`;
    }
    if (eventName === "battery-history" && payload) {
      return `rev=${payload.revision ?? payload.report?.revision ?? "?"}`;
    }
    if (eventName === "app-visibility") {
      return `visible=${Boolean(payload)}`;
    }
    return stringifyArg(payload);
  }

  // Wrap console methods at t=0
  ["log", "info", "warn", "error"].forEach((method) => {
    const mappedLevel = method === "log" ? "info" : method;
    console[method] = function (...args) {
      try {
        record(mappedLevel, "console", args.map(stringifyArg).join(" "));
      } catch (_) {
        // Never break console output
      }
      return origConsole[method](...args);
    };
  });

  // Global uncaught errors & unhandled promise rejections
  window.addEventListener("error", (event) => {
    const loc = event.filename ? ` (${event.filename}:${event.lineno}:${event.colno})` : "";
    const msg = event.error ? stringifyArg(event.error) : event.message || "Uncaught error";
    record("error", "window.onerror", `${msg}${loc}`);
  });

  window.addEventListener("unhandledrejection", (event) => {
    record("error", "unhandledrejection", stringifyArg(event.reason));
  });

  // Wrap Tauri invoke & event.listen BEFORE app.js captures references
  const tauri = window.__TAURI__;
  if (tauri && tauri.core && typeof tauri.core.invoke === "function") {
    const origInvoke = tauri.core.invoke.bind(tauri.core);
    tauri.core.invoke = function (cmd, args, options) {
      const start = typeof performance !== "undefined" ? performance.now() : Date.now();
      const argSummary = args ? ` ${stringifyArg(args)}` : "";
      record("info", "tauri.invoke", `→ ${cmd}${argSummary}`);
      try {
        const result = origInvoke(cmd, args, options);
        if (result && typeof result.then === "function") {
          return result.then(
            (val) => {
              const dt = Math.round((typeof performance !== "undefined" ? performance.now() : Date.now()) - start);
              record("info", "tauri.invoke", `← ${cmd} ok (${dt} ms)`);
              return val;
            },
            (err) => {
              const dt = Math.round((typeof performance !== "undefined" ? performance.now() : Date.now()) - start);
              record("error", "tauri.invoke", `✖ ${cmd} failed (${dt} ms): ${stringifyArg(err)}`);
              throw err;
            }
          );
        }
        return result;
      } catch (err) {
        record("error", "tauri.invoke", `✖ ${cmd} threw: ${stringifyArg(err)}`);
        throw err;
      }
    };
  }

  if (tauri && tauri.event && typeof tauri.event.listen === "function") {
    const origListen = tauri.event.listen.bind(tauri.event);
    tauri.event.listen = function (eventName, handler, options) {
      record("info", "tauri.event", `subscribed: ${eventName}`);
      const wrappedHandler = function (event) {
        if (eventName !== "bty-log") {
          try {
            record("info", `event:${eventName}`, summarizeEvent(eventName, event?.payload));
          } catch (_) {
            // ignore
          }
        }
        return handler.call(this, event);
      };
      return origListen(eventName, wrappedHandler, options);
    };
  }

  window.BtyConsoleLog = {
    log(level, source, message) {
      record(level, source, message);
    },
    info(source, message) {
      record("info", source, message);
    },
    warn(source, message) {
      record("warn", source, message);
    },
    error(source, message) {
      record("error", source, message);
    },
    ingestBackendEntry(entry) {
      if (!entry || typeof entry !== "object") return;
      if (entry.id != null) {
        if (seenBackendIds.has(entry.id)) return;
        seenBackendIds.add(entry.id);
      }
      const ts = entry.timestamp ? entry.timestamp.replace("T", " ").slice(11, 23) : formatTimestamp();
      record(entry.level || "info", `rust:${entry.source || "core"}`, entry.message || "", {
        origin: "rust",
        backendId: entry.id ?? null,
        timestamp: ts || formatTimestamp(),
        relMs: null,
      });
    },
    ingestBackendBatch(list) {
      if (!Array.isArray(list)) return;
      list.forEach((entry) => this.ingestBackendEntry(entry));
    },
    getEntries() {
      return entries.slice();
    },
    getCounts() {
      let warn = 0;
      let error = 0;
      for (let i = 0; i < entries.length; i++) {
        if (entries[i].level === "error") error++;
        else if (entries[i].level === "warn") warn++;
      }
      return { total: entries.length, warn, error };
    },
    clear() {
      entries.length = 0;
      seenBackendIds.clear();
      record("info", "console", "Console cleared");
    },
    subscribe(fn) {
      if (typeof fn === "function") listeners.add(fn);
      return () => listeners.delete(fn);
    },
    formatAll(list = entries) {
      return list
        .map((e) => {
          const t = e.relMs != null ? `${e.timestamp} (+${e.relMs}ms)` : e.timestamp;
          return `[${t}] [${e.level.toUpperCase()}] [${e.source}] ${e.message}`;
        })
        .join("\n");
    },
  };

  record("info", "boot", "Boot-time console logger initialized (t=0 ms)");
})();

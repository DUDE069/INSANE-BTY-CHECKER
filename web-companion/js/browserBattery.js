import { formatDuration } from "./metrics.js";

/**
 * Optional live Chromium navigator.getBattery() preview pill.
 * Hides cleanly on unsupported browsers (Firefox/Safari) without console errors.
 */
export async function initBrowserBatteryPreview() {
  const pill = document.getElementById("browser-battery-pill");
  if (!pill || typeof navigator === "undefined" || typeof navigator.getBattery !== "function") {
    return;
  }

  try {
    const battery = await navigator.getBattery();
    const render = () => {
      const pct = Math.round(battery.level * 100);
      const state = battery.charging ? "Charging" : "On Battery";
      const etaSec = battery.charging ? battery.chargingTime : battery.dischargingTime;
      const etaText = Number.isFinite(etaSec) && etaSec > 0 ? ` · ${formatDuration(etaSec)}` : "";

      const summaryEl = document.getElementById("browser-battery-readout");
      if (summaryEl) {
        summaryEl.textContent = `${pct}% (${state}${etaText})`;
      }
      pill.classList.remove("hidden");
    };

    render();
    battery.addEventListener("levelchange", render);
    battery.addEventListener("chargingchange", render);
    battery.addEventListener("chargingtimechange", render);
    battery.addEventListener("dischargingtimechange", render);
  } catch {
    // Stay hidden cleanly if blocked by permissions policy
  }
}

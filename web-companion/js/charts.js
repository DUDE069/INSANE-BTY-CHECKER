/**
 * Interactive HiDPI Canvas chart for Capacity Degradation Over Time.
 */
export function createDegradationChart(canvas, tooltipEl) {
  let currentEntries = [];
  let hoverIdx = -1;

  function themeColors() {
    const cs = getComputedStyle(document.documentElement);
    return {
      text: cs.getPropertyValue("--text").trim() || "#0f172a",
      muted: cs.getPropertyValue("--text-muted").trim() || "#64748b",
      border: cs.getPropertyValue("--border").trim() || "#e2e8f0",
      healthy: cs.getPropertyValue("--healthy").trim() || "#10b981",
      accent: cs.getPropertyValue("--accent").trim() || "#0ea5e9",
    };
  }

  function draw() {
    if (!canvas || !canvas.parentElement) return;
    const rect = canvas.parentElement.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(300, Math.floor(rect.width));
    const h = Math.max(220, Math.floor(rect.height));
    if (canvas.width !== w * dpr || canvas.height !== h * dpr) {
      canvas.width = w * dpr;
      canvas.height = h * dpr;
    }

    const ctx = canvas.getContext("2d");
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);

    const colors = themeColors();
    const pad = { top: 24, right: 24, bottom: 34, left: 66 };
    const cw = w - pad.left - pad.right;
    const ch = h - pad.top - pad.bottom;

    ctx.strokeStyle = colors.border;
    ctx.lineWidth = 1;
    ctx.font = "12px system-ui, -apple-system, sans-serif";
    ctx.fillStyle = colors.muted;

    for (let i = 0; i <= 4; i++) {
      const y = pad.top + (ch / 4) * i;
      ctx.beginPath();
      ctx.moveTo(pad.left, y);
      ctx.lineTo(w - pad.right, y);
      ctx.stroke();
    }

    if (!currentEntries.length) {
      ctx.fillText("Load a batteryreport XML/HTML file to visualize capacity degradation.", pad.left + 12, pad.top + ch / 2);
      return;
    }

    const maxCap = Math.max(
      ...currentEntries.map((e) => Math.max(e.designCapacity || 0, e.fullChargeCapacity || 0)),
      1000
    );
    const minCap = Math.min(
      ...currentEntries.map((e) => Math.min(e.designCapacity || maxCap, e.fullChargeCapacity || maxCap))
    ) * 0.88;
    const span = maxCap - minCap || 1;

    ctx.fillText(`${Math.round(maxCap).toLocaleString()}`, 8, pad.top + 8);
    ctx.fillText(`${Math.round(minCap).toLocaleString()}`, 8, pad.top + ch);

    const stepX = currentEntries.length > 1 ? cw / (currentEntries.length - 1) : cw;

    // Design capacity baseline
    ctx.strokeStyle = colors.muted;
    ctx.lineWidth = 1.6;
    ctx.setLineDash([5, 4]);
    ctx.beginPath();
    currentEntries.forEach((e, i) => {
      const x = pad.left + i * stepX;
      const y = pad.top + ch - ((e.designCapacity - minCap) / span) * ch;
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    });
    ctx.stroke();
    ctx.setLineDash([]);

    // Full charge capacity line
    ctx.strokeStyle = colors.healthy;
    ctx.lineWidth = 2.6;
    ctx.beginPath();
    currentEntries.forEach((e, i) => {
      const x = pad.left + i * stepX;
      const y = pad.top + ch - ((e.fullChargeCapacity - minCap) / span) * ch;
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    });
    ctx.stroke();

    // Points & hover marker
    currentEntries.forEach((e, i) => {
      const x = pad.left + i * stepX;
      const y = pad.top + ch - ((e.fullChargeCapacity - minCap) / span) * ch;
      ctx.fillStyle = i === hoverIdx ? colors.accent : colors.healthy;
      ctx.beginPath();
      ctx.arc(x, y, i === hoverIdx ? 5.5 : 3, 0, Math.PI * 2);
      ctx.fill();
    });

    ctx.fillStyle = colors.muted;
    ctx.fillText(currentEntries[0].startDate || "", pad.left, h - 8);
    const last = currentEntries[currentEntries.length - 1];
    ctx.fillText(last.endDate || last.startDate || "", w - pad.right - 76, h - 8);
  }

  if (canvas) {
    canvas.addEventListener("mousemove", (ev) => {
      if (!currentEntries.length) return;
      const rect = canvas.getBoundingClientRect();
      const padLeft = 66;
      const padRight = 24;
      const cw = rect.width - padLeft - padRight;
      const relX = ev.clientX - rect.left - padLeft;
      const ratio = Math.max(0, Math.min(1, relX / Math.max(1, cw)));
      hoverIdx = Math.round(ratio * (currentEntries.length - 1));
      draw();

      if (tooltipEl && currentEntries[hoverIdx]) {
        const e = currentEntries[hoverIdx];
        tooltipEl.classList.remove("hidden");
        tooltipEl.innerHTML = `<strong>${e.startDate} → ${e.endDate}</strong><br>Full Charge: ${e.fullChargeCapacity.toLocaleString()} mWh | Design: ${e.designCapacity.toLocaleString()} mWh | Health: <strong>${e.healthPct ?? "—"}%</strong>`;
      }
    });

    canvas.addEventListener("mouseleave", () => {
      hoverIdx = -1;
      if (tooltipEl) tooltipEl.classList.add("hidden");
      draw();
    });
  }

  return {
    setData(entries) {
      currentEntries = entries || [];
      hoverIdx = -1;
      draw();
    },
    redraw: draw,
  };
}

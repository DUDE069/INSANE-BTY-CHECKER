(function () {
  function getThemeColors() {
    const cs = getComputedStyle(document.documentElement);
    return {
      text: cs.getPropertyValue("--text").trim() || "#0f172a",
      muted: cs.getPropertyValue("--text-muted").trim() || "#64748b",
      border: cs.getPropertyValue("--border").trim() || "#e2e8f0",
      accent: cs.getPropertyValue("--accent").trim() || "#0ea5e9",
      healthy: cs.getPropertyValue("--healthy").trim() || "#10b981",
      fair: cs.getPropertyValue("--fair").trim() || "#f59e0b",
    };
  }

  function resizeCanvas(canvas) {
    const rect = canvas.parentElement.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(300, Math.floor(rect.width));
    const h = Math.max(180, Math.floor(rect.height));
    if (canvas.width !== w * dpr || canvas.height !== h * dpr) {
      canvas.width = w * dpr;
      canvas.height = h * dpr;
    }
    const ctx = canvas.getContext("2d");
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    return { ctx, w, h };
  }

  window.DesktopCharts = {
    drawLiveTelemetry(canvas, samples) {
      if (!canvas || !canvas.parentElement) return;
      const { ctx, w, h } = resizeCanvas(canvas);
      const colors = getThemeColors();
      ctx.clearRect(0, 0, w, h);

      const pad = { top: 20, right: 56, bottom: 28, left: 52 };
      const cw = w - pad.left - pad.right;
      const ch = h - pad.top - pad.bottom;

      ctx.strokeStyle = colors.border;
      ctx.lineWidth = 1;
      ctx.font = "11px Segoe UI, sans-serif";
      ctx.fillStyle = colors.muted;

      for (let i = 0; i <= 4; i++) {
        const y = pad.top + (ch / 4) * i;
        ctx.beginPath();
        ctx.moveTo(pad.left, y);
        ctx.lineTo(w - pad.right, y);
        ctx.stroke();
      }

      if (!samples || samples.length === 0) {
        ctx.fillText("Collecting live power & voltage samples...", pad.left + 12, pad.top + ch / 2);
        return;
      }

      const powers = samples.map((s) => (typeof s.powerW === "number" ? s.powerW : 0));
      const volts = samples.map((s) => (typeof s.voltageV === "number" ? s.voltageV : 0));
      const pMin = Math.min(-5, ...powers);
      const pMax = Math.max(5, ...powers);
      const pSpan = pMax - pMin || 1;

      const validVolts = volts.filter((v) => v > 0);
      const vMin = validVolts.length ? Math.min(...validVolts) - 0.5 : 10;
      const vMax = validVolts.length ? Math.max(...validVolts) + 0.5 : 14;
      const vSpan = vMax - vMin || 1;

      // Axis labels
      ctx.fillStyle = colors.accent;
      ctx.fillText(`${pMax.toFixed(0)}W`, 6, pad.top + 8);
      ctx.fillText(`${pMin.toFixed(0)}W`, 6, pad.top + ch);

      ctx.fillStyle = colors.fair;
      ctx.fillText(`${vMax.toFixed(1)}V`, w - pad.right + 6, pad.top + 8);
      ctx.fillText(`${vMin.toFixed(1)}V`, w - pad.right + 6, pad.top + ch);

      const stepX = samples.length > 1 ? cw / (samples.length - 1) : cw;

      // Power line
      ctx.strokeStyle = colors.accent;
      ctx.lineWidth = 2.2;
      ctx.beginPath();
      samples.forEach((s, idx) => {
        const x = pad.left + idx * stepX;
        const val = typeof s.powerW === "number" ? s.powerW : 0;
        const y = pad.top + ch - ((val - pMin) / pSpan) * ch;
        if (idx === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      });
      ctx.stroke();

      // Voltage line (skip samples without a reading instead of pinning them
      // to the bottom of the axis)
      if (validVolts.length > 0) {
        ctx.strokeStyle = colors.fair;
        ctx.lineWidth = 1.8;
        ctx.setLineDash([4, 3]);
        ctx.beginPath();
        let open = false;
        samples.forEach((s, idx) => {
          const val = s.voltageV;
          if (typeof val !== "number" || !Number.isFinite(val) || val <= 0) {
            open = false;
            return;
          }
          const x = pad.left + idx * stepX;
          const y = pad.top + ch - ((val - vMin) / vSpan) * ch;
          if (!open) {
            ctx.moveTo(x, y);
            open = true;
          } else {
            ctx.lineTo(x, y);
          }
        });
        ctx.stroke();
        ctx.setLineDash([]);
      }

      // Legend
      ctx.fillStyle = colors.accent;
      ctx.fillText("— Power (W)", pad.left, h - 8);
      ctx.fillStyle = colors.fair;
      ctx.fillText("-- Voltage (V)", pad.left + 95, h - 8);
    },

    drawHistoryChart(canvas, entries) {
      if (!canvas || !canvas.parentElement) return;
      const { ctx, w, h } = resizeCanvas(canvas);
      const colors = getThemeColors();
      ctx.clearRect(0, 0, w, h);

      const pad = { top: 20, right: 20, bottom: 32, left: 60 };
      const cw = w - pad.left - pad.right;
      const ch = h - pad.top - pad.bottom;

      ctx.font = "11px Segoe UI, sans-serif";
      ctx.fillStyle = colors.muted;
      ctx.strokeStyle = colors.border;
      ctx.lineWidth = 1;

      for (let i = 0; i <= 4; i++) {
        const y = pad.top + (ch / 4) * i;
        ctx.beginPath();
        ctx.moveTo(pad.left, y);
        ctx.lineTo(w - pad.right, y);
        ctx.stroke();
      }

      if (!entries || entries.length === 0) {
        ctx.fillText("No historical powercfg capacity records available.", pad.left + 12, pad.top + ch / 2);
        return;
      }

      const maxCap = Math.max(
        ...entries.map((e) => Math.max(e.design_capacity || 0, e.full_charge_capacity || 0)),
        1000
      );
      const minCap = Math.min(
        ...entries.map((e) => Math.min(e.design_capacity || maxCap, e.full_charge_capacity || maxCap))
      ) * 0.9;
      const span = maxCap - minCap || 1;

      ctx.fillText(`${Math.round(maxCap)}`, 6, pad.top + 8);
      ctx.fillText(`${Math.round(minCap)}`, 6, pad.top + ch);

      const stepX = entries.length > 1 ? cw / (entries.length - 1) : cw;

      // Design capacity baseline (missing entries break the line, never 0)
      ctx.strokeStyle = colors.muted;
      ctx.lineWidth = 1.5;
      ctx.setLineDash([5, 4]);
      ctx.beginPath();
      let designOpen = false;
      entries.forEach((e, i) => {
        const v = e.design_capacity;
        if (typeof v !== "number" || !Number.isFinite(v)) {
          designOpen = false;
          return;
        }
        const x = pad.left + i * stepX;
        const y = pad.top + ch - ((v - minCap) / span) * ch;
        if (!designOpen) {
          ctx.moveTo(x, y);
          designOpen = true;
        } else {
          ctx.lineTo(x, y);
        }
      });
      ctx.stroke();
      ctx.setLineDash([]);

      // Full charge capacity curve (same null handling)
      ctx.strokeStyle = colors.healthy;
      ctx.lineWidth = 2.5;
      ctx.beginPath();
      let fullOpen = false;
      entries.forEach((e, i) => {
        const v = e.full_charge_capacity;
        if (typeof v !== "number" || !Number.isFinite(v)) {
          fullOpen = false;
          return;
        }
        const x = pad.left + i * stepX;
        const y = pad.top + ch - ((v - minCap) / span) * ch;
        if (!fullOpen) {
          ctx.moveTo(x, y);
          fullOpen = true;
        } else {
          ctx.lineTo(x, y);
        }
      });
      ctx.stroke();

      // Date labels (first and last)
      ctx.fillStyle = colors.muted;
      const firstLbl = (entries[0].start_date || "").slice(0, 10);
      const lastLbl = (entries[entries.length - 1].end_date || "").slice(0, 10);
      ctx.fillText(firstLbl, pad.left, h - 8);
      ctx.fillText(lastLbl, w - pad.right - 72, h - 8);
    },
  };
})();

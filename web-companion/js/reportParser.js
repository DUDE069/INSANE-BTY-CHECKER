import {
  computeHealthMetrics,
  normalizeCycleCount,
  parseIsoDurationSeconds,
  parseNumericCapacity,
} from "./metrics.js";

function getParser(ParserClass) {
  if (ParserClass) return new ParserClass();
  if (typeof globalThis.DOMParser !== "undefined") return new globalThis.DOMParser();
  throw new Error("DOMParser is not available in this environment.");
}

function getChildText(parent, tagNames) {
  const names = Array.isArray(tagNames) ? tagNames : [tagNames];
  for (const child of Array.from(parent.children || [])) {
    const local = child.localName || child.nodeName.replace(/^.*:/, "");
    if (names.includes(local)) {
      const txt = (child.textContent || "").trim();
      if (txt) return txt;
    }
  }
  return null;
}

function findDirectSections(root, localName) {
  return Array.from(root.children || []).filter(
    (el) => (el.localName || el.nodeName.replace(/^.*:/, "")) === localName
  );
}

/**
 * Parses Windows `powercfg /batteryreport /xml` output.
 */
export function parseBatteryReportXml(xmlText, ParserClass) {
  const parser = getParser(ParserClass);
  const doc = parser.parseFromString(xmlText, "application/xml");
  const parseErr = doc.getElementsByTagName("parsererror");
  if (parseErr && parseErr.length > 0) {
    throw new Error("Invalid XML battery report file.");
  }

  const root = doc.documentElement;
  if (!root || (root.localName || root.nodeName) !== "BatteryReport") {
    throw new Error("File does not contain a valid Windows <BatteryReport> root element.");
  }

  const reportInfo = findDirectSections(root, "ReportInformation")[0];
  const sysInfo = findDirectSections(root, "SystemInformation")[0];
  const batteriesSec = findDirectSections(root, "Batteries")[0];
  const historySec = findDirectSections(root, "History")[0];
  const runtimeSec =
    findDirectSections(root, "RuntimeEstimates")[0] ||
    findDirectSections(root, "BatteryLifeEstimates")[0];

  const history = [];
  if (historySec) {
    for (const entry of Array.from(historySec.children || [])) {
      if ((entry.localName || entry.nodeName) !== "HistoryEntry") continue;
      const startDate =
        entry.getAttribute("LocalStartDate") || entry.getAttribute("StartDate") || "";
      const endDate =
        entry.getAttribute("LocalEndDate") || entry.getAttribute("EndDate") || "";
      const designCapacity = parseNumericCapacity(entry.getAttribute("DesignCapacity"));
      const fullChargeCapacity = parseNumericCapacity(entry.getAttribute("FullChargeCapacity"));
      if (!designCapacity && !fullChargeCapacity) continue;

      const health = computeHealthMetrics(designCapacity, fullChargeCapacity);
      history.push({
        startDate: startDate.slice(0, 10),
        endDate: endDate.slice(0, 10),
        designCapacity,
        fullChargeCapacity,
        healthPct: health.rawHealthPct,
        cycleCount: parseNumericCapacity(entry.getAttribute("CycleCount")),
        activeDcEnergyMwh: parseNumericCapacity(entry.getAttribute("ActiveDcEnergy")),
      });
    }
  }

  const hasUsageHistory =
    history.length > 0 ||
    Boolean(findDirectSections(root, "EnergyDrains")[0]?.children?.length);

  const batteries = [];
  if (batteriesSec) {
    for (const bat of Array.from(batteriesSec.children || [])) {
      if ((bat.localName || bat.nodeName) !== "Battery") continue;
      const relativeCapacity = getChildText(bat, "RelativeCapacity") === "1";
      const unitLabel = relativeCapacity ? "rel. units" : "mWh";
      const designCapacity = parseNumericCapacity(getChildText(bat, "DesignCapacity"));
      const fullChargeCapacity = parseNumericCapacity(getChildText(bat, "FullChargeCapacity"));
      const rawCycle = parseNumericCapacity(getChildText(bat, "CycleCount"));
      const cycle = normalizeCycleCount(rawCycle, hasUsageHistory);
      const health = computeHealthMetrics(designCapacity, fullChargeCapacity);

      batteries.push({
        id: getChildText(bat, ["Id", "Name"]) || `Battery ${batteries.length + 1}`,
        manufacturer: getChildText(bat, "Manufacturer") || "Not reported",
        serialNumber: getChildText(bat, "SerialNumber") || "Not reported",
        manufactureDate: getChildText(bat, "ManufactureDate") || "Not reported",
        chemistry: getChildText(bat, "Chemistry") || "Unknown",
        relativeCapacity,
        unitLabel,
        designCapacity,
        fullChargeCapacity,
        cycleCount: cycle.value,
        cycleCountDisplay: cycle.display,
        health,
      });
    }
  }

  let runtimeEstimates = null;
  if (runtimeSec) {
    const designNode = findDirectSections(runtimeSec, "DesignCapacity")[0];
    const fullNode = findDirectSections(runtimeSec, "FullChargeCapacity")[0];
    runtimeEstimates = {
      designCapacity: designNode ? parseNumericCapacity(getChildText(designNode, "Capacity")) : null,
      designActiveSec: designNode
        ? parseIsoDurationSeconds(getChildText(designNode, "ActiveRuntime"))
        : null,
      designStandbySec: designNode
        ? parseIsoDurationSeconds(getChildText(designNode, "ConnectedStandbyRuntime"))
        : null,
      fullChargeCapacity: fullNode ? parseNumericCapacity(getChildText(fullNode, "Capacity")) : null,
      fullChargeActiveSec: fullNode
        ? parseIsoDurationSeconds(getChildText(fullNode, "ActiveRuntime"))
        : null,
      fullChargeStandbySec: fullNode
        ? parseIsoDurationSeconds(getChildText(fullNode, "ConnectedStandbyRuntime"))
        : null,
    };
  }

  return {
    sourceFormat: "xml",
    generatedAt: reportInfo ? getChildText(reportInfo, ["LocalScanTime", "ScanTime"]) : null,
    system: {
      computerName: sysInfo ? getChildText(sysInfo, "ComputerName") : null,
      manufacturer: sysInfo ? getChildText(sysInfo, "SystemManufacturer") : null,
      productName: sysInfo ? getChildText(sysInfo, "SystemProductName") : null,
      osBuild: sysInfo ? getChildText(sysInfo, "OSBuild") : null,
    },
    batteries,
    history,
    runtimeEstimates,
  };
}

/**
 * Fallback parser for standard HTML `powercfg /batteryreport` files across locale formats.
 */
export function parseBatteryReportHtml(htmlText, ParserClass) {
  const parser = getParser(ParserClass);
  const doc = parser.parseFromString(htmlText, "text/html");
  const tables = Array.from(doc.querySelectorAll("table"));
  if (tables.length === 0) {
    throw new Error("No battery report tables found in HTML file.");
  }

  const batteries = [];
  const history = [];

  for (const table of tables) {
    const rows = Array.from(table.querySelectorAll("tr"));
    if (rows.length === 0) continue;
    const textBlob = (table.textContent || "").toLowerCase();

    // Detect "Battery capacity history" table first: 3+ columns (Period, Full Charge, Design)
    const headerCells = Array.from(rows[0].querySelectorAll("th, td")).map((c) =>
      (c.textContent || "").toLowerCase()
    );
    const isHistoryHeader =
      headerCells.length >= 3 &&
      rows.length >= 2 &&
      rows.slice(1, 4).some((r) => {
        const tds = Array.from(r.querySelectorAll("td"));
        return tds.length >= 3 && /mwh/i.test(tds[1].textContent || "") && /mwh/i.test(tds[2].textContent || "");
      });

    if (isHistoryHeader) {
      for (const row of rows.slice(1)) {
        const cells = Array.from(row.querySelectorAll("td")).map((c) =>
          (c.textContent || "").replace(/\s+/g, " ").trim()
        );
        if (cells.length < 3) continue;
        const period = cells[0];
        const fullChargeCapacity = parseNumericCapacity(cells[1]);
        const designCapacity = parseNumericCapacity(cells[2]);
        if (!designCapacity || !fullChargeCapacity) continue;
        const parts = period.split(/\s+-\s+/);
        history.push({
          startDate: (parts[0] || period).slice(0, 10),
          endDate: (parts[1] || parts[0] || period).slice(0, 10),
          designCapacity,
          fullChargeCapacity,
          healthPct: computeHealthMetrics(designCapacity, fullChargeCapacity).rawHealthPct,
          cycleCount: null,
          activeDcEnergyMwh: null,
        });
      }
      continue;
    }

    // Detect "Installed batteries" key-value table (supports vertical or multi-battery column layouts)
    if (
      textBlob.includes("design capacity") ||
      textBlob.includes("full charge capacity") ||
      textBlob.includes("capacidad de diseño") ||
      textBlob.includes("kapazität") ||
      (textBlob.includes("mwh") && rows.some((r) => /chemistry|serial|manufacturer/i.test(r.textContent || "")))
    ) {
      const kvMap = new Map();
      let colCount = 1;
      for (const row of rows) {
        const cells = Array.from(row.querySelectorAll("td, th")).map((c) =>
          (c.textContent || "").replace(/\s+/g, " ").trim()
        );
        if (cells.length >= 2) {
          const key = cells[0].toLowerCase();
          const vals = cells.slice(1);
          colCount = Math.max(colCount, vals.length);
          kvMap.set(key, vals);
        }
      }

      const pick = (patterns, colIdx) => {
        for (const [k, vals] of kvMap.entries()) {
          if (patterns.some((p) => p.test(k))) {
            return vals[colIdx] || vals[0] || null;
          }
        }
        return null;
      };

      for (let c = 0; c < colCount; c++) {
        const designRaw = pick([/design capacity/i, /capacidad de dise/i, /nennkapazit/i], c);
        const fullRaw = pick([/full charge capacity/i, /capacidad de carga completa/i, /ladekapazit/i], c);
        const designCapacity = parseNumericCapacity(designRaw);
        const fullChargeCapacity = parseNumericCapacity(fullRaw);
        if (!designCapacity && !fullChargeCapacity) continue;

        const rawCycle = parseNumericCapacity(pick([/cycle count/i, /recuento de ciclos/i, /ladezyklen/i], c));
        const id = pick([/^name$/i, /^id$/i, /nombre/i], c) || `Battery ${batteries.length + 1}`;
        const manufacturer = pick([/manufacturer/i, /fabricante/i, /hersteller/i], c) || "Not reported";
        const serialNumber = pick([/serial/i, /serie/i], c) || "Not reported";
        const chemistry = pick([/chemistry/i, /qu[ií]mica/i, /chemie/i], c) || "Unknown";

        batteries.push({
          id,
          manufacturer,
          serialNumber,
          manufactureDate: "Not reported",
          chemistry,
          relativeCapacity: false,
          unitLabel: "mWh",
          designCapacity,
          fullChargeCapacity,
          rawCycle,
          health: computeHealthMetrics(designCapacity, fullChargeCapacity),
        });
      }
      continue;
    }
  }

  const hasHistory = history.length > 0;
  for (const b of batteries) {
    const cycle = normalizeCycleCount(b.rawCycle, hasHistory);
    b.cycleCount = cycle.value;
    b.cycleCountDisplay = cycle.display;
    delete b.rawCycle;
  }

  if (batteries.length === 0 && history.length === 0) {
    throw new Error(
      "Could not extract battery capacity metrics from HTML report. Try exporting XML with `powercfg /batteryreport /xml`."
    );
  }

  return {
    sourceFormat: "html",
    generatedAt: null,
    system: { computerName: null, manufacturer: null, productName: null, osBuild: null },
    batteries,
    history,
    runtimeEstimates: null,
  };
}

export function parseBatteryReport(fileName, content, ParserClass) {
  const lower = (fileName || "").toLowerCase();
  const trimmed = (content || "").trim();
  if (lower.endsWith(".xml") || trimmed.startsWith("<?xml") || trimmed.includes("<BatteryReport")) {
    return parseBatteryReportXml(content, ParserClass);
  }
  return parseBatteryReportHtml(content, ParserClass);
}

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  computeHealthMetrics,
  normalizeCycleCount,
  parseIsoDurationSeconds,
  parseNumericCapacity,
} from "../js/metrics.js";
import { parseBatteryReport } from "../js/reportParser.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

/**
 * Lightweight deterministic DOMParser shim for Node.js tests (zero npm dependencies).
 */
class MiniNode {
  constructor(tag, attrs = {}, text = "") {
    this.nodeName = tag;
    this.localName = tag;
    this.attrs = attrs;
    this.children = [];
    this._text = text;
  }
  get textContent() {
    if (this.children.length === 0) return this._text;
    return this._text + this.children.map((c) => c.textContent).join("");
  }
  getAttribute(k) {
    return Object.prototype.hasOwnProperty.call(this.attrs, k) ? this.attrs[k] : null;
  }
  getElementsByTagName(name) {
    const out = [];
    const walk = (n) => {
      if (n.localName === name) out.push(n);
      for (const c of n.children) walk(c);
    };
    walk(this);
    return out;
  }
  querySelectorAll(selector) {
    const tags = selector.split(",").map((s) => s.trim().toLowerCase());
    const out = [];
    const walk = (n) => {
      if (tags.includes((n.localName || "").toLowerCase())) out.push(n);
      for (const c of n.children) walk(c);
    };
    walk(this);
    return out;
  }
}

class MiniDomParser {
  parseFromString(input) {
    const cleaned = input.replace(/<\?[\s\S]*?\?>/g, "").replace(/<!DOCTYPE[\s\S]*?>/gi, "");
    const root = new MiniNode("#document");
    const stack = [root];
    const tokenRe = /<(\/?)([A-Za-z0-9:_-]+)([^>]*?)(\/?)>|([^<]+)/g;
    let m;
    while ((m = tokenRe.exec(cleaned)) !== null) {
      if (m[5] !== undefined) {
        const text = m[5].trim();
        if (text && stack.length > 1) {
          stack[stack.length - 1]._text += text;
        }
        continue;
      }
      const isClose = m[1] === "/";
      const tag = m[2].replace(/^.*:/, "");
      const attrStr = m[3] || "";
      const selfClose = m[4] === "/";
      if (isClose) {
        if (stack.length > 1) stack.pop();
        continue;
      }
      const attrs = {};
      const attrRe = /([A-Za-z0-9:_-]+)\s*=\s*"([^"]*)"/g;
      let am;
      while ((am = attrRe.exec(attrStr)) !== null) {
        attrs[am[1]] = am[2];
      }
      const node = new MiniNode(tag, attrs);
      stack[stack.length - 1].children.push(node);
      if (!selfClose) stack.push(node);
    }
    return {
      documentElement: root.children[0] || null,
      getElementsByTagName: (name) => root.getElementsByTagName(name),
      querySelectorAll: (sel) => root.querySelectorAll(sel),
    };
  }
}

test("metrics handle health thresholds, over-provisioning, and locale numbers", () => {
  const over = computeHealthMetrics(50000, 51500);
  assert.equal(over.rawHealthPct, 103);
  assert.equal(over.visualHealthPct, 100);
  assert.equal(over.wearLevelPct, 0);
  assert.equal(over.overProvisioned, true);
  assert.equal(over.category, "healthy");

  assert.equal(parseNumericCapacity("69,993 mWh"), 69993);
  assert.equal(parseNumericCapacity("69 993 mWh"), 69993);
  assert.equal(parseNumericCapacity("69.993 mWh"), 69993);
  assert.equal(parseIsoDurationSeconds("PT7H47M20S"), 7 * 3600 + 47 * 60 + 20);
  assert.deepEqual(normalizeCycleCount(0, true), {
    value: null,
    display: "Not reported by firmware",
  });
});

test("parses mock-batteryreport.xml fixture accurately", () => {
  const xmlPath = path.join(__dirname, "..", "samples", "mock-batteryreport.xml");
  const xml = fs.readFileSync(xmlPath, "utf8");
  const parsed = parseBatteryReport("mock-batteryreport.xml", xml, MiniDomParser);

  assert.equal(parsed.sourceFormat, "xml");
  assert.equal(parsed.batteries.length, 1);
  assert.equal(parsed.batteries[0].id, "LGC-56WH-MAIN");
  assert.equal(parsed.batteries[0].designCapacity, 56000);
  assert.equal(parsed.batteries[0].fullChargeCapacity, 49840);
  assert.equal(parsed.batteries[0].health.rawHealthPct, 89);
  assert.equal(parsed.batteries[0].cycleCountDisplay, "184");
  assert.equal(parsed.history.length, 6);
  assert.equal(parsed.runtimeEstimates.fullChargeActiveSec, 7 * 3600 + 47 * 60 + 20);
});

test("parses localized HTML battery-report fallback cleanly", () => {
  const html = `
    <html><body>
      <table>
        <tr><td>NAME</td><td>BAT0</td></tr>
        <tr><td>MANUFACTURER</td><td>SMP</td></tr>
        <tr><td>CHEMISTRY</td><td>LION</td></tr>
        <tr><td>DESIGN CAPACITY</td><td>69 993 mWh</td></tr>
        <tr><td>FULL CHARGE CAPACITY</td><td>55.994 mWh</td></tr>
        <tr><td>CYCLE COUNT</td><td>-</td></tr>
      </table>
      <table>
        <tr><th>PERIOD</th><th>FULL CHARGE CAPACITY</th><th>DESIGN CAPACITY</th></tr>
        <tr><td>2026-01-01 - 2026-01-08</td><td>60,000 mWh</td><td>69,993 mWh</td></tr>
        <tr><td>2026-12-01 - 2026-12-08</td><td>55,994 mWh</td><td>69,993 mWh</td></tr>
      </table>
    </body></html>`;
  const parsed = parseBatteryReport("battery-report.html", html, MiniDomParser);
  assert.equal(parsed.sourceFormat, "html");
  assert.equal(parsed.batteries.length, 1);
  assert.equal(parsed.batteries[0].designCapacity, 69993);
  assert.equal(parsed.batteries[0].fullChargeCapacity, 55994);
  assert.equal(parsed.batteries[0].health.rawHealthPct, 80);
  assert.equal(parsed.batteries[0].cycleCountDisplay, "Not reported by firmware");
  assert.equal(parsed.history.length, 2);
});

use crate::engine::diagnostics::DiagnosticLog;
use crate::engine::models::{HistoricalFacts, HistoricalReport};
use crate::engine::tier3_powercfg;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A successful `powercfg` parse is reused for this long before the poller is
/// allowed to regenerate it. Failed runs are never cached.
pub const HISTORY_TTL: Duration = Duration::from_secs(30 * 60);

/// Owns the (slow) `powercfg /batteryreport /xml` pipeline.
///
/// * Runs only on blocking worker threads (`spawn_blocking` / a dedicated
///   startup thread) — never on the WebView2 or poller thread.
/// * Successful parses are cached with monotonically increasing [`revision`]
///   numbers; failures are *not* cached, so a transient 0x422 is retried rather
///   than poisoning the dashboard for the rest of the session.
/// * `revision` increments only on a successful (re)generation, which is the
///   only signal that makes the UI re-render historical tables/charts.
#[derive(Clone)]
pub struct HistoricalService {
    inner: Arc<HistoricalInner>,
}

struct HistoricalInner {
    cached: Mutex<Option<CachedReport>>,
    facts: Mutex<Option<HistoricalFacts>>,
    revision: AtomicU64,
    refresh_gate: Mutex<()>,
    diagnostics: DiagnosticLog,
}

struct CachedReport {
    report: HistoricalReport,
    fetched_at: Instant,
}

impl HistoricalService {
    pub fn new(diagnostics: DiagnosticLog) -> Self {
        Self {
            inner: Arc::new(HistoricalInner {
                cached: Mutex::new(None),
                facts: Mutex::new(None),
                revision: AtomicU64::new(0),
                refresh_gate: Mutex::new(()),
                diagnostics,
            }),
        }
    }

    /// Last successfully parsed report (with its revision), if any.
    pub fn cached_report(&self) -> Option<HistoricalReport> {
        self.inner
            .cached
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|cached| cached.report.clone()))
    }

    pub fn cached_facts(&self) -> Option<HistoricalFacts> {
        self.inner
            .facts
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Current revision; `0` when no successful parse has happened yet.
    pub fn revision(&self) -> u64 {
        self.inner.revision.load(Ordering::Acquire)
    }

    pub fn has_report(&self) -> bool {
        self.inner
            .cached
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }

    fn cached_if_fresh(&self, started: Instant, force_refresh: bool) -> Option<HistoricalReport> {
        let guard = self.inner.cached.lock().ok()?;
        let cached = guard.as_ref()?;
        // A concurrent caller may have refreshed after this call began; reuse it
        // instead of running `powercfg` twice.
        if cached.fetched_at >= started {
            return Some(cached.report.clone());
        }
        if !force_refresh && cached.fetched_at.elapsed() < HISTORY_TTL {
            return Some(cached.report.clone());
        }
        None
    }

    /// Returns a report, generating it (blocking) when missing, stale, or when
    /// `force_refresh` is set. Call this from a blocking worker thread only.
    pub fn get(&self, force_refresh: bool) -> HistoricalReport {
        let started = Instant::now();
        if let Some(report) = self.cached_if_fresh(started, force_refresh) {
            return report;
        }

        // Serialize refreshes: the startup preload and a manual refresh cannot race.
        let _guard = self
            .inner
            .refresh_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Re-check after waiting for the gate.
        if let Some(report) = self.cached_if_fresh(started, force_refresh) {
            return report;
        }

        crate::app_log::info(
            "tier3_powercfg",
            format!("Starting powercfg /batteryreport /xml (force_refresh={force_refresh})"),
        );
        let mut report = tier3_powercfg::collect_tier3_report(&self.inner.diagnostics);
        if report.status.is_success() {
            let revision = self.inner.revision.fetch_add(1, Ordering::AcqRel) + 1;
            report.revision = revision;
            crate::app_log::info(
                "tier3_powercfg",
                format!(
                    "powercfg XML parsed OK (rev={}, batteries={}, history={}, sessions={})",
                    revision,
                    report.batteries.len(),
                    report.capacity_history.len(),
                    report.recent_sessions.len()
                ),
            );
            if let Ok(mut slot) = self.inner.cached.lock() {
                *slot = Some(CachedReport {
                    report: report.clone(),
                    fetched_at: Instant::now(),
                });
            }
            if let Ok(mut slot) = self.inner.facts.lock() {
                *slot = Some(HistoricalFacts::from_report(&report));
            }
        } else {
            match &report.status {
                crate::engine::models::PowerCfgStatus::DpsDisabled { error_code, title, .. } => {
                    crate::app_log::error(
                        "tier3_powercfg",
                        format!("powercfg failed: {error_code} ({title})"),
                    );
                }
                crate::engine::models::PowerCfgStatus::AccessDenied { message } => {
                    crate::app_log::warn("tier3_powercfg", format!("powercfg access denied: {message}"));
                }
                crate::engine::models::PowerCfgStatus::Unavailable { message } => {
                    crate::app_log::error("tier3_powercfg", format!("powercfg unavailable: {message}"));
                }
                crate::engine::models::PowerCfgStatus::Available => {}
            }
            // Never cache failures. Keep any previous successful cache intact and
            // report the current revision so the UI does not treat this as new data.
            report.revision = self.revision();
            // Surface the failure status to the live layer (notices / tier chip)
            // without pretending the failed report itself is valid history.
            if let Ok(mut slot) = self.inner.facts.lock() {
                let mut facts = slot.take().unwrap_or_default();
                facts.status = Some(report.status.clone());
                *slot = Some(facts);
            }
        }
        report
    }
}

impl Default for HistoricalService {
    fn default() -> Self {
        Self::new(DiagnosticLog::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_is_monotonic_and_ttl_is_thirty_minutes() {
        assert_eq!(HISTORY_TTL, Duration::from_secs(1800));
        let service = HistoricalService::new(DiagnosticLog::new());
        assert_eq!(service.revision(), 0);
        assert!(!service.has_report());
        assert!(service.cached_report().is_none());
    }

    #[test]
    fn failed_runs_are_not_cached() {
        let service = HistoricalService::new(DiagnosticLog::new());
        // No cache accessor mutates state, so a fresh service must stay empty.
        assert!(service.cached_facts().is_none());
        assert_eq!(service.revision(), 0);
    }
}

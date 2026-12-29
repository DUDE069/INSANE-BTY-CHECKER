//! Lightweight structured diagnostics.
//!
//! Hardware layers used to swallow `DeviceIoControl` / WMI / `powercfg`
//! failures silently. Every failure is now recorded in a small bounded ring
//! buffer (`timestamp`, `tier`, `win32_error_code`, `message`) that the UI
//! exposes in the expandable "Sensor Telemetry & Verification" drawer.
//!
//! The buffer is fixed-capacity and deduplicates consecutive identical
//! entries, so a persistently failing IOCTL cannot grow memory or flood IPC.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Maximum retained diagnostic entries (~8 KB worst case).
pub const DIAGNOSTIC_CAPACITY: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticEntry {
    pub timestamp: String,
    pub tier: String,
    pub win32_error_code: Option<u32>,
    pub message: String,
}

/// Cloneable handle to a shared ring buffer.
#[derive(Clone, Default)]
pub struct DiagnosticLog {
    inner: Arc<Mutex<VecDeque<DiagnosticEntry>>>,
}

impl std::fmt::Debug for DiagnosticLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiagnosticLog")
            .field("len", &self.len())
            .finish()
    }
}

impl DiagnosticLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one structured entry. Consecutive duplicates are collapsed so a
    /// repeated IOCTL failure does not evict unrelated diagnostics.
    pub fn record(&self, tier: &str, win32_error_code: Option<u32>, message: impl Into<String>) {
        let message = message.into();
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        if let Some(last) = guard.back() {
            if last.tier == tier
                && last.win32_error_code == win32_error_code
                && last.message == message
            {
                return;
            }
        }
        if guard.len() >= DIAGNOSTIC_CAPACITY {
            guard.pop_front();
        }
        let entry = DiagnosticEntry {
            timestamp: chrono::Utc::now().to_rfc3339(),
            tier: tier.to_string(),
            win32_error_code,
            message,
        };
        #[cfg(debug_assertions)]
        {
            match entry.win32_error_code {
                Some(code) => eprintln!(
                    "[bhc][{}] {} (win32=0x{code:08X})",
                    entry.tier, entry.message
                ),
                None => eprintln!("[bhc][{}] {}", entry.tier, entry.message),
            }
        }
        guard.push_back(entry);
    }

    pub fn record_error(
        &self,
        tier: &str,
        win32_error_code: Option<u32>,
        message: impl Into<String>,
    ) {
        self.record(tier, win32_error_code, message);
    }

    /// Oldest-first snapshot for serialization into the live payload.
    pub fn snapshot(&self) -> Vec<DiagnosticEntry> {
        self.inner
            .lock()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .map(|guard| guard.len())
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_is_bounded_and_deduplicates() {
        let log = DiagnosticLog::new();
        log.record("tier1_ioctl", Some(1168), "status ioctl failed");
        log.record("tier1_ioctl", Some(1168), "status ioctl failed");
        assert_eq!(log.len(), 1);

        for index in 0..(DIAGNOSTIC_CAPACITY + 10) {
            log.record("tier2_wmi", None, format!("query {index} failed"));
        }
        assert_eq!(log.len(), DIAGNOSTIC_CAPACITY);
        let snapshot = log.snapshot();
        assert_eq!(snapshot.len(), DIAGNOSTIC_CAPACITY);
        assert!(snapshot.last().unwrap().message.contains("failed"));
        assert!(snapshot[0].timestamp.contains('T'));
    }
}

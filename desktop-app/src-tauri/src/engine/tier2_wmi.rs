use crate::engine::diagnostics::DiagnosticLog;

/// One battery instance reported by WMI. Static fields are populated by the
/// one-shot inventory pass; live fields are populated by the lazy fallback pass.
#[derive(Debug, Clone, Default)]
pub struct Tier2BatteryRaw {
    pub device_name: Option<String>,
    pub manufacturer: Option<String>,
    pub serial_number: Option<String>,
    pub unique_id: Option<String>,
    pub instance_name: Option<String>,
    pub chemistry: Option<String>,
    pub designed_capacity: Option<u32>,
    pub full_charged_capacity: Option<u32>,
    pub cycle_count: Option<u32>,
    pub cycle_count_supported: bool,
    pub remaining_capacity: Option<u32>,
    pub voltage_mv: Option<u32>,
    pub rate_mw: Option<i32>,
    pub estimated_runtime_sec: Option<u32>,
    pub ac_online: Option<bool>,
    pub charging: Option<bool>,
    pub discharging: Option<bool>,
    pub critical: Option<bool>,
}

/// `u32::MAX` (`BATTERY_UNKNOWN_CAPACITY`) and `0` are both "no data" for WMI
/// capacity properties; a literal `0 mWh` battery does not exist.
pub fn sanitize_wmi_capacity(raw: Option<u32>) -> Option<u32> {
    raw.filter(|value| *value != 0 && *value != u32::MAX)
}

/// `0xFFFFFFFF` and `0x80000000` are sentinels on WMI charge/discharge rates.
/// `0` is also rejected because ROOT\WMI uses *separate* signed-rate fields
/// (a real rate is never zero in either direction there).
pub fn sanitize_wmi_rate(raw: Option<u32>) -> Option<u32> {
    raw.filter(|value| *value != 0 && *value != u32::MAX && *value != 0x8000_0000)
}

#[derive(Debug, Clone, Default)]
pub struct Tier2StaticResult {
    pub batteries: Vec<Tier2BatteryRaw>,
    pub status_message: String,
    pub access_restricted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Tier2LiveResult {
    pub batteries: Vec<Tier2BatteryRaw>,
    pub status_message: String,
    /// False when ROOT\WMI was unavailable and no live query was attempted.
    pub queried: bool,
}

#[cfg(windows)]
mod wmi_impl {
    use super::*;
    use crate::engine::tier1_ioctl::{time_from_raw, voltage_from_raw};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::time::Duration;
    use windows::core::{BSTR, HRESULT, VARIANT};
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY,
        WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
    };

    const RPC_C_AUTHN_WINNT: u32 = 10;
    const RPC_C_AUTHZ_NONE: u32 = 0;
    const WBEM_E_ACCESS_DENIED: u32 = 0x8004_1003;
    const E_ACCESSDENIED: u32 = 0x8007_0005;
    const REPLY_TIMEOUT: Duration = Duration::from_secs(8);

    enum WmiRequest {
        LoadStatic {
            force_refresh: bool,
            reply: Sender<Tier2StaticResult>,
        },
        PollLive(Sender<Tier2LiveResult>),
    }

    pub struct Tier2Service {
        worker: Option<WmiWorker>,
        diagnostics: DiagnosticLog,
    }

    impl Tier2Service {
        pub fn new(diagnostics: DiagnosticLog) -> Self {
            Self {
                worker: None,
                diagnostics,
            }
        }

        pub fn load_static(&mut self) -> Tier2StaticResult {
            match self.ensure_worker() {
                Some(worker) => worker.load_static(false),
                None => unavailable_static("WMI worker thread unavailable"),
            }
        }

        /// Rebuilds the static inventory after Tier 1 re-enumerates (battery swap)
        /// or on explicit manual refresh.
        pub fn refresh_static(&mut self) -> Tier2StaticResult {
            match self.ensure_worker() {
                Some(worker) => worker.load_static(true),
                None => unavailable_static("WMI worker thread unavailable"),
            }
        }

        /// Last-resort live fallback. Only called when both Tier 1 IOCTL and
        /// `CallNtPowerInformation` failed, so the 2 s tick normally never
        /// touches COM/WMI at all.
        pub fn poll_live(&mut self) -> Tier2LiveResult {
            match self.ensure_worker() {
                Some(worker) => worker.poll_live(),
                None => unavailable_live("WMI worker thread unavailable"),
            }
        }

        fn ensure_worker(&mut self) -> Option<&WmiWorker> {
            if self.worker.is_none() {
                self.worker = WmiWorker::spawn(self.diagnostics.clone());
            }
            self.worker.as_ref()
        }
    }

    impl Default for Tier2Service {
        fn default() -> Self {
            Self::new(DiagnosticLog::new())
        }
    }

    struct WmiWorker {
        tx: Sender<WmiRequest>,
    }

    impl WmiWorker {
        fn spawn(diagnostics: DiagnosticLog) -> Option<Self> {
            let (tx, rx) = channel::<WmiRequest>();
            std::thread::Builder::new()
                .name("bhc-wmi-worker".to_string())
                .spawn(move || worker_loop(rx, diagnostics))
                .ok()?;
            Some(Self { tx })
        }

        fn load_static(&self, force_refresh: bool) -> Tier2StaticResult {
            let (reply, rx) = channel();
            if self
                .tx
                .send(WmiRequest::LoadStatic {
                    force_refresh,
                    reply,
                })
                .is_err()
            {
                return unavailable_static("WMI worker disconnected");
            }
            rx.recv_timeout(REPLY_TIMEOUT)
                .unwrap_or_else(|_| unavailable_static("WMI static query timed out"))
        }

        fn poll_live(&self) -> Tier2LiveResult {
            let (reply, rx) = channel();
            if self.tx.send(WmiRequest::PollLive(reply)).is_err() {
                return unavailable_live("WMI worker disconnected");
            }
            rx.recv_timeout(REPLY_TIMEOUT)
                .unwrap_or_else(|_| unavailable_live("WMI live query timed out"))
        }
    }

    fn worker_loop(rx: Receiver<WmiRequest>, diagnostics: DiagnosticLog) {
        // A single COM apartment + WMI session is created for the lifetime of
        // this worker thread; it is never re-initialized per tick.
        let mut session = WmiSession::new(diagnostics);
        while let Ok(request) = rx.recv() {
            match request {
                WmiRequest::LoadStatic {
                    force_refresh,
                    reply,
                } => {
                    let _ = reply.send(session.load_static(force_refresh));
                }
                WmiRequest::PollLive(reply) => {
                    let _ = reply.send(session.poll_live());
                }
            }
        }
    }

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn init_com() -> Result<ComGuard, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(ComGuard(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(ComGuard(false))
        } else {
            Err(format!("CoInitializeEx failed: {:?}", hr))
        }
    }

    fn connect_namespace(namespace: &str) -> Result<IWbemServices, HRESULT> {
        let locator: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| e.code())?;
        let ns = BSTR::from(namespace);
        let services = unsafe {
            locator.ConnectServer(
                &ns,
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            )
        }
        .map_err(|e| e.code())?;

        unsafe {
            let _ = CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            );
        }
        Ok(services)
    }

    struct WmiSession {
        _com: Option<ComGuard>,
        com_ok: bool,
        diagnostics: DiagnosticLog,
        root: Option<IWbemServices>,
        cimv2: Option<IWbemServices>,
        root_attempted: bool,
        cimv2_attempted: bool,
        access_restricted: bool,
        static_cache: Option<Tier2StaticResult>,
    }

    impl WmiSession {
        fn new(diagnostics: DiagnosticLog) -> Self {
            let com = init_com();
            let com_ok = com.is_ok();
            if let Err(message) = &com {
                diagnostics.record("tier2_wmi", None, message.clone());
            }
            Self {
                _com: com.ok(),
                com_ok,
                diagnostics,
                root: None,
                cimv2: None,
                root_attempted: false,
                cimv2_attempted: false,
                access_restricted: false,
                static_cache: None,
            }
        }

        /// Attempt ROOT\WMI exactly once. Only a real access-denied result flips the
        /// fallback flag; a non-elevated process is still allowed to try.
        fn ensure_root(&mut self) {
            if self.root_attempted || !self.com_ok {
                return;
            }
            self.root_attempted = true;
            match connect_namespace(r"ROOT\WMI") {
                Ok(services) => self.root = Some(services),
                Err(hr) => {
                    let code = hr.0 as u32;
                    self.access_restricted =
                        code == WBEM_E_ACCESS_DENIED || code == E_ACCESSDENIED;
                    self.diagnostics.record(
                        "tier2_wmi",
                        Some(code),
                        "ConnectServer(ROOT\\WMI) failed; Tier 2 live fallback unavailable",
                    );
                }
            }
        }

        fn ensure_cimv2(&mut self) {
            if self.cimv2_attempted || !self.com_ok {
                return;
            }
            self.cimv2_attempted = true;
            match connect_namespace(r"ROOT\cimv2") {
                Ok(services) => self.cimv2 = Some(services),
                Err(hr) => self.diagnostics.record(
                    "tier2_wmi",
                    Some(hr.0 as u32),
                    "ConnectServer(ROOT\\cimv2) failed",
                ),
            }
        }

        fn load_static(&mut self, force_refresh: bool) -> Tier2StaticResult {
            if !force_refresh {
                if let Some(cached) = &self.static_cache {
                    return cached.clone();
                }
            }

            self.ensure_root();
            self.ensure_cimv2();

            let mut list: Vec<Tier2BatteryRaw> = Vec::new();

            if let Some(wmi) = &self.root {
                if let Ok(objects) = query_objects(wmi, "SELECT * FROM BatteryStaticData") {
                    for object in objects {
                        list.push(static_from_object(&object));
                    }
                }

                if let Ok(objects) = query_objects(wmi, "SELECT * FROM BatteryFullChargedCapacity") {
                    for (idx, object) in objects.iter().enumerate() {
                        ensure_slot(&mut list, idx);
                        list[idx].full_charged_capacity =
                            sanitize_wmi_capacity(get_prop_u32(object, "FullChargedCapacity"));
                    }
                }

                if let Ok(objects) = query_objects(wmi, "SELECT * FROM BatteryCycleCount") {
                    for (idx, object) in objects.iter().enumerate() {
                        ensure_slot(&mut list, idx);
                        if let Some(cycle) = get_prop_u32(object, "CycleCount") {
                            list[idx].cycle_count_supported = true;
                            list[idx].cycle_count = Some(cycle);
                        }
                    }
                }
            }

            if let Some(cimv2) = &self.cimv2 {
                if let Ok(objects) = query_objects(cimv2, "SELECT * FROM Win32_Battery") {
                    for (idx, object) in objects.iter().enumerate() {
                        ensure_slot(&mut list, idx);
                        let battery = &mut list[idx];
                        if battery.device_name.is_none() {
                            battery.device_name = get_prop_string(object, "Name");
                        }
                        if battery.chemistry.is_none() {
                            battery.chemistry =
                                decode_win32_chemistry(get_prop_u32(object, "Chemistry"));
                        }
                        if battery.designed_capacity.is_none() {
                            battery.designed_capacity =
                                sanitize_wmi_capacity(get_prop_u32(object, "DesignCapacity"));
                        }
                        if battery.full_charged_capacity.is_none() {
                            battery.full_charged_capacity =
                                sanitize_wmi_capacity(get_prop_u32(object, "FullChargeCapacity"));
                        }
                        if battery.voltage_mv.is_none() {
                            battery.voltage_mv = get_prop_u32(object, "DesignVoltage")
                                .and_then(voltage_from_raw);
                        }
                    }
                }
            }

            let status_message = if self.access_restricted {
                "ROOT\\WMI restricted (using cimv2 fallback)".to_string()
            } else if list.is_empty() {
                "No WMI battery instances found".to_string()
            } else {
                format!("Static inventory cached ({} instance(s))", list.len())
            };

            let result = Tier2StaticResult {
                batteries: list,
                status_message,
                access_restricted: self.access_restricted,
            };
            self.static_cache = Some(result.clone());
            result
        }

        fn poll_live(&mut self) -> Tier2LiveResult {
            if !self.com_ok {
                return unavailable_live("COM initialization unavailable");
            }
            self.ensure_root();
            let wmi = match &self.root {
                Some(wmi) => wmi,
                None => {
                    return Tier2LiveResult {
                        batteries: Vec::new(),
                        status_message: "ROOT\\WMI unavailable for live fallback".to_string(),
                        queried: false,
                    }
                }
            };

            let mut list: Vec<Tier2BatteryRaw> = Vec::new();

            if let Ok(objects) = query_objects(wmi, "SELECT * FROM BatteryStatus") {
                for object in objects {
                    list.push(live_from_status(&object));
                }
            }

            if let Ok(objects) = query_objects(wmi, "SELECT * FROM BatteryRuntime") {
                for (idx, object) in objects.iter().enumerate() {
                    ensure_slot(&mut list, idx);
                    if list[idx].estimated_runtime_sec.is_none() {
                        list[idx].estimated_runtime_sec = get_prop_u32(object, "EstimatedRuntime")
                            .and_then(time_from_raw);
                    }
                }
            }

            let status_message = if list.is_empty() {
                "Live fallback returned no instances".to_string()
            } else {
                format!("Live fallback ({} instance(s))", list.len())
            };

            Tier2LiveResult {
                batteries: list,
                status_message,
                queried: true,
            }
        }
    }

    fn ensure_slot(list: &mut Vec<Tier2BatteryRaw>, idx: usize) {
        while list.len() <= idx {
            list.push(Tier2BatteryRaw::default());
        }
    }

    fn static_from_object(object: &IWbemClassObject) -> Tier2BatteryRaw {
        Tier2BatteryRaw {
            device_name: get_prop_string(object, "DeviceName"),
            manufacturer: get_prop_string(object, "ManufactureName"),
            serial_number: get_prop_string(object, "SerialNumber"),
            unique_id: get_prop_string(object, "UniqueID"),
            instance_name: get_prop_string(object, "InstanceName"),
            chemistry: get_prop_string(object, "Chemistry"),
            designed_capacity: sanitize_wmi_capacity(get_prop_u32(object, "DesignedCapacity")),
            ..Default::default()
        }
    }

    fn live_from_status(object: &IWbemClassObject) -> Tier2BatteryRaw {
        let charging = get_prop_bool(object, "Charging");
        let discharging = get_prop_bool(object, "Discharging");
        let charge_rate = sanitize_wmi_rate(get_prop_u32(object, "ChargeRate"));
        let discharge_rate = sanitize_wmi_rate(get_prop_u32(object, "DischargeRate"));

        // ROOT\WMI exposes separate unsigned charge/discharge fields. Normalize to a
        // single signed rate: positive while charging, negative while discharging,
        // exactly zero on AC idle, and `None` when the direction is unknown.
        let rate_mw = match (charging, discharging) {
            (Some(true), _) => charge_rate.map(|value| value as i32),
            (_, Some(true)) => discharge_rate.map(|value| -(value as i32)),
            (Some(false), Some(false)) => Some(0),
            _ => None,
        };

        Tier2BatteryRaw {
            instance_name: get_prop_string(object, "InstanceName"),
            remaining_capacity: get_prop_u32(object, "RemainingCapacity")
                .filter(|&value| value != u32::MAX),
            voltage_mv: get_prop_u32(object, "Voltage")
                .and_then(voltage_from_raw),
            rate_mw,
            estimated_runtime_sec: get_prop_u32(object, "EstimatedRuntime")
                .and_then(time_from_raw),
            ac_online: get_prop_bool(object, "PowerOnline"),
            charging,
            discharging,
            critical: get_prop_bool(object, "Critical"),
            ..Default::default()
        }
    }

    fn query_objects(services: &IWbemServices, wql: &str) -> Result<Vec<IWbemClassObject>, HRESULT> {
        let lang = BSTR::from("WQL");
        let query = BSTR::from(wql);
        let enumerator = unsafe {
            services.ExecQuery(
                &lang,
                &query,
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }
        .map_err(|e| e.code())?;

        let mut results = Vec::new();
        loop {
            let mut objects: [Option<IWbemClassObject>; 1] = [None];
            let mut returned: u32 = 0;
            let hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objects, &mut returned) };
            if hr.is_err() || returned == 0 {
                break;
            }
            if let Some(object) = objects[0].take() {
                results.push(object);
            }
        }
        Ok(results)
    }

    fn get_prop_u32(object: &IWbemClassObject, name: &str) -> Option<u32> {
        let mut variant = VARIANT::default();
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let hr = unsafe {
            object.Get(
                windows::core::PCWSTR(wide.as_ptr()),
                0,
                &mut variant,
                None,
                None,
            )
        };
        if hr.is_err() {
            return None;
        }
        u32::try_from(&variant).ok()
    }

    fn get_prop_bool(object: &IWbemClassObject, name: &str) -> Option<bool> {
        let mut variant = VARIANT::default();
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let hr = unsafe {
            object.Get(
                windows::core::PCWSTR(wide.as_ptr()),
                0,
                &mut variant,
                None,
                None,
            )
        };
        if hr.is_err() {
            return None;
        }
        bool::try_from(&variant).ok()
    }

    fn get_prop_string(object: &IWbemClassObject, name: &str) -> Option<String> {
        let mut variant = VARIANT::default();
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let hr = unsafe {
            object.Get(
                windows::core::PCWSTR(wide.as_ptr()),
                0,
                &mut variant,
                None,
                None,
            )
        };
        if hr.is_err() {
            return None;
        }
        let bstr = BSTR::try_from(&variant).ok()?;
        let trimmed = bstr.to_string().trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    fn decode_win32_chemistry(code: Option<u32>) -> Option<String> {
        match code? {
            3 => Some("PbAc".to_string()),
            4 => Some("NiCd".to_string()),
            5 => Some("NiMH".to_string()),
            6 => Some("LION".to_string()),
            7 => Some("Zinc-Air".to_string()),
            8 => Some("LiP".to_string()),
            _ => None,
        }
    }

    fn unavailable_static(message: &str) -> Tier2StaticResult {
        Tier2StaticResult {
            batteries: Vec::new(),
            status_message: message.to_string(),
            access_restricted: false,
        }
    }

    fn unavailable_live(message: &str) -> Tier2LiveResult {
        Tier2LiveResult {
            batteries: Vec::new(),
            status_message: message.to_string(),
            queried: false,
        }
    }
}

#[cfg(not(windows))]
mod wmi_impl {
    use super::*;

    pub struct Tier2Service;

    impl Tier2Service {
        pub fn new(_diagnostics: DiagnosticLog) -> Self {
            Self
        }

        pub fn load_static(&mut self) -> Tier2StaticResult {
            Tier2StaticResult {
                batteries: Vec::new(),
                status_message: "Non-Windows stub".to_string(),
                access_restricted: false,
            }
        }

        pub fn refresh_static(&mut self) -> Tier2StaticResult {
            self.load_static()
        }

        pub fn poll_live(&mut self) -> Tier2LiveResult {
            Tier2LiveResult {
                batteries: Vec::new(),
                status_message: "Non-Windows stub".to_string(),
                queried: false,
            }
        }
    }

    impl Default for Tier2Service {
        fn default() -> Self {
            Self::new()
        }
    }
}

pub use wmi_impl::Tier2Service;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wmi_capacity_sentinels_are_rejected() {
        assert_eq!(sanitize_wmi_capacity(Some(u32::MAX)), None);
        assert_eq!(sanitize_wmi_capacity(Some(0)), None);
        assert_eq!(sanitize_wmi_capacity(None), None);
        assert_eq!(sanitize_wmi_capacity(Some(62_994)), Some(62_994));
    }

    #[test]
    fn wmi_rate_sentinels_are_rejected() {
        assert_eq!(sanitize_wmi_rate(Some(u32::MAX)), None);
        assert_eq!(sanitize_wmi_rate(Some(0x8000_0000)), None);
        assert_eq!(sanitize_wmi_rate(Some(0)), None);
        assert_eq!(sanitize_wmi_rate(Some(5_185)), Some(5_185));
    }
}

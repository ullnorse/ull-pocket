//! Battery drain estimate from datasheet currents (typical values, 25 °C).
//!
//! Every figure below cites its datasheet in `datasheets/`. Two are not from
//! a datasheet and are marked ESTIMATE: the boot time after a deep-sleep wake
//! and the time the app spends reading the sensors. Measure both on the first
//! board; the boot time depends on the bootloader and the flash.

use pocket_logic::Refresh;

/// Battery capacity (README: 1200 mAh 103040 cell).
pub const BATTERY_MAH: f64 = 1200.0;

/// A current that flows while the device sleeps, with its source.
pub struct Drain {
    pub part: &'static str,
    pub ua: f64,
    pub source: &'static str,
}

/// Everything that draws from the cell in deep sleep, USB unplugged.
pub const SLEEP_DRAINS: [Drain; 8] = [
    Drain {
        part: "ESP32-C6 deep sleep",
        ua: 7.0,
        source: "ESP32-C6 Table 5-11: RTC timer and LP memory on",
    },
    Drain {
        part: "BQ24073 sleep (no input)",
        ua: 4.3,
        source: "BQ24073 IBAT(PDWN), 6.5 max",
    },
    Drain {
        part: "MAX17048 hibernate",
        ua: 4.0,
        source: "MAX17048 IDD0, reset comparator enabled",
    },
    Drain {
        part: "RT9080 quiescent",
        ua: 2.0,
        source: "RT9080 IQ, 4 max",
    },
    Drain {
        part: "LIS2DW12 low-power 12.5 Hz",
        ua: 1.0,
        source: "LIS2DW12 IddLP at 1.8 V; wake-up detection needs it running",
    },
    Drain {
        part: "GDEY0154D67 deep sleep",
        ua: 1.0,
        source: "GDEY0154D67 Idslp, 5 max",
    },
    Drain {
        part: "BMP580 deep standby",
        ua: 0.55,
        source: "BMP580 deep standby; 1.0 in standby",
    },
    Drain {
        part: "SHT40 idle",
        ua: 0.1,
        source: "SHT40 idle state",
    },
];

/// Sum of the sleep drains, in µA.
pub fn sleep_ua() -> f64 {
    SLEEP_DRAINS.iter().map(|d| d.ua).sum()
}

/// The sleep drains other than the ESP32-C6: they keep flowing while it is
/// awake.
pub fn others_ua() -> f64 {
    sleep_ua() - SLEEP_DRAINS[0].ua
}

/// ESP32-C6 with the CPU running at 160 MHz, peripheral clocks on
/// (Table 5-10, modem-sleep: Wi-Fi off).
pub const CPU_RUNNING_MA: f64 = 38.0;

/// How the app waits for a button, USB or the idle deadline while awake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitMode {
    /// CPU idle at 160 MHz, peripheral clocks on: 28 mA (Table 5-10).
    CpuIdle,
    /// Light sleep between events, woken by GPIO or timer: 180 µA
    /// (Table 5-11).
    LightSleep,
}

impl WaitMode {
    pub fn esp_ma(self) -> f64 {
        match self {
            Self::CpuIdle => 28.0,
            Self::LightSleep => 0.18,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CpuIdle => "CPU idle (28 mA)",
            Self::LightSleep => "light sleep (0.18 mA)",
        }
    }
}

/// Panel current while updating: GDEY0154D67 Iopr typical 1.5 mA.
pub const PANEL_UPDATE_MA: f64 = 1.5;
/// Full update time: GDEY0154D67, 2 s typical at 25 °C.
pub const FULL_UPDATE_S: f64 = 2.0;
/// Partial update time: GDEY0154D67, 0.26 s typical at 25 °C.
pub const PARTIAL_UPDATE_S: f64 = 0.26;

pub fn update_s(refresh: Refresh) -> f64 {
    match refresh {
        Refresh::Full => FULL_UPDATE_S,
        Refresh::Partial => PARTIAL_UPDATE_S,
    }
}

/// ESTIMATE: deep-sleep wake to app start, CPU running.
pub const BOOT_S: f64 = 0.15;
/// ESTIMATE: one sensor round with the CPU running (SHT40 high
/// repeatability 6.9 ms typical, BMP580 1 ms at OSR 1x, I2C at 100 kHz).
pub const READ_S: f64 = 0.012;

/// Where the charge went, in µAh.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Ledger {
    pub sleep: f64,
    pub awake: f64,
    pub boot: f64,
    pub reads: f64,
    pub refreshes: f64,
    /// Battery time counted (USB unplugged), in ms.
    pub battery_ms: u64,
}

impl Ledger {
    pub fn total_uah(&self) -> f64 {
        self.sleep + self.awake + self.boot + self.reads + self.refreshes
    }

    /// Mean current on battery so far, in µA.
    pub fn average_ua(&self) -> Option<f64> {
        (self.battery_ms > 0).then(|| self.total_uah() / (self.battery_ms as f64 / 3_600_000.0))
    }
}

/// Charge in µAh for `ma` flowing for `s` seconds.
pub fn uah(ma: f64, s: f64) -> f64 {
    ma * 1000.0 * s / 3600.0
}

/// Charge in µAh for one panel update: the panel and the waiting ESP32-C6
/// for the whole update (the app waits for BUSY).
pub fn refresh_uah(wait: WaitMode, refresh: Refresh) -> f64 {
    uah(PANEL_UPDATE_MA + wait.esp_ma(), update_s(refresh))
}

/// Charge in µAh for one typical look on battery: wake, read, draw the main
/// screen, wait out the idle time, blank, sleep.
pub fn per_view_uah(wait: WaitMode, idle_s: f64) -> f64 {
    uah(CPU_RUNNING_MA, BOOT_S + READ_S)
        + 2.0 * refresh_uah(wait, Refresh::Full)
        + uah(wait.esp_ma() + others_ua() / 1000.0, idle_s)
}

/// Battery life in days for `views_per_day` looks, from a full cell.
pub fn life_days(wait: WaitMode, idle_s: f64, views_per_day: f64) -> f64 {
    let per_day_uah = sleep_ua() * 24.0 + views_per_day * per_view_uah(wait, idle_s);
    BATTERY_MAH * 1000.0 / per_day_uah
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleep_floor_is_about_20_ua() {
        assert!((sleep_ua() - 19.95).abs() < 1e-9);
    }

    #[test]
    fn light_sleep_waiting_costs_far_less_per_view() {
        let idle = per_view_uah(WaitMode::CpuIdle, 30.0);
        let light = per_view_uah(WaitMode::LightSleep, 30.0);
        // 30 s at 28 mA alone is 233 µAh.
        assert!(idle > 233.0 && idle < 300.0, "{idle}");
        assert!(light < 10.0, "{light}");
    }

    #[test]
    fn life_with_no_views_is_the_sleep_floor() {
        let days = life_days(WaitMode::CpuIdle, 30.0, 0.0);
        assert!((days - 1200.0 * 1000.0 / (19.95 * 24.0)).abs() < 1e-6);
    }
}

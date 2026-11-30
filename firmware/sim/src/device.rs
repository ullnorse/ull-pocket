//! The simulated board: the real `Pocket` logic and `pocket-ui` screens,
//! driven by a virtual RTC clock, fake sensors and deep sleep.
//!
//! It does what `firmware/README.md` says the app will do on each wake:
//! decode the saved state from RTC memory, run `Pocket::wake`, carry out each
//! `Output` (read sensors, draw, wait or sleep), and store the saved state
//! before deep sleep. The panel keeps its last image while asleep, as e-paper
//! does.

use std::collections::VecDeque;

use pocket_logic::config::LOW_BATTERY_MV;
use pocket_logic::{
    Battery, Button, Climate, Event, Next, Output, Pocket, Readings, Refresh, RefreshPlanner,
    SavedState, View, Wake, WakeCause, WakeSources,
};
use pocket_ui::Frame;

use crate::power::{self, Ledger, WaitMode};

const FIRMWARE: &str = "0.1.0-sim";
const LOG_LINES: usize = 200;

/// Values the fake sensors return, set from the UI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Inputs {
    pub temperature_c: f32,
    pub humidity_percent: f32,
    pub pressure_hpa: f32,
    pub battery_mv: u16,
    pub sht40_ok: bool,
    pub bmp580_ok: bool,
    pub max17048_ok: bool,
}

impl Default for Inputs {
    fn default() -> Self {
        Self {
            temperature_c: 21.5,
            humidity_percent: 45.0,
            pressure_hpa: 1013.0,
            battery_mv: 3_900,
            sht40_ok: true,
            bmp580_ok: true,
            max17048_ok: true,
        }
    }
}

impl Inputs {
    /// One sensor round, as the app would return it in `Event::Readings`.
    pub fn readings(&self) -> Readings {
        Readings {
            climate: self.sht40_ok.then(|| Climate {
                temperature_millicelsius: (self.temperature_c * 1000.0).round() as i32,
                humidity_hundredths: (self.humidity_percent * 100.0).round() as u16,
            }),
            pressure_pa: self
                .bmp580_ok
                .then(|| (self.pressure_hpa * 100.0).round() as u32),
            battery: self.max17048_ok.then(|| Battery {
                millivolts: self.battery_mv,
                percent: percent_from_mv(self.battery_mv),
            }),
        }
    }
}

/// Rough state of charge: linear from 3.3 V (0 %) to 4.2 V (100 %). The real
/// MAX17048 uses its ModelGauge model; this is only so the screen shows a
/// plausible number.
pub fn percent_from_mv(mv: u16) -> u8 {
    let percent = (i32::from(mv) - 3_300) * 100 / (4_200 - 3_300);
    percent.clamp(0, 100) as u8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Awake {
        /// When to send `Event::Timeout`, if nothing else happens first.
        until_ms: Option<u64>,
    },
    Asleep(WakeSources),
}

/// One line of the event log, stamped with the RTC time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub rtc_ms: u64,
    pub text: String,
}

pub struct Device {
    pub inputs: Inputs,
    /// RTC time in ms. Keeps counting in deep sleep; restarts at a power cut.
    rtc_ms: u64,
    usb: bool,
    power: Power,
    /// `Some` while awake.
    pocket: Option<Pocket>,
    /// RTC slow memory: where the app keeps the encoded `SavedState`.
    rtc_memory: [u8; SavedState::ENCODED_LEN],
    frame: Frame,
    /// What the panel shows now.
    shown: Option<View>,
    refreshes: u32,
    /// Kind of the last panel update.
    last_refresh: Refresh,
    planner: RefreshPlanner,
    wakes: u32,
    /// How the app waits while awake; sets the awake current.
    pub wait_mode: WaitMode,
    ledger: Ledger,
    log: VecDeque<LogLine>,
}

impl Device {
    /// Battery inserted: power-on reset at RTC time 0.
    pub fn new(inputs: Inputs) -> Self {
        let mut device = Self {
            inputs,
            rtc_ms: 0,
            usb: false,
            power: Power::Awake { until_ms: None },
            pocket: None,
            rtc_memory: [0; SavedState::ENCODED_LEN],
            frame: Frame::new(),
            shown: None,
            refreshes: 0,
            last_refresh: Refresh::Full,
            planner: RefreshPlanner::new(),
            wakes: 0,
            wait_mode: WaitMode::LightSleep,
            ledger: Ledger::default(),
            log: VecDeque::new(),
        };
        device.wake(WakeCause::Reset);
        device
    }

    pub fn rtc_ms(&self) -> u64 {
        self.rtc_ms
    }

    pub fn usb(&self) -> bool {
        self.usb
    }

    pub fn power(&self) -> Power {
        self.power
    }

    pub fn pocket(&self) -> Option<&Pocket> {
        self.pocket.as_ref()
    }

    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    pub fn shown(&self) -> Option<&View> {
        self.shown.as_ref()
    }

    pub fn refreshes(&self) -> u32 {
        self.refreshes
    }

    pub fn last_refresh(&self) -> Refresh {
        self.last_refresh
    }

    pub fn wakes(&self) -> u32 {
        self.wakes
    }

    /// The saved state as the next wake would decode it.
    pub fn stored_state(&self) -> Option<SavedState> {
        SavedState::decode(&self.rtc_memory)
    }

    pub fn log(&self) -> impl DoubleEndedIterator<Item = &LogLine> {
        self.log.iter()
    }

    pub fn press(&mut self, button: Button) {
        match self.power {
            Power::Awake { .. } => {
                self.note(format!("{button:?} pressed"));
                self.send(Event::Button(button));
            }
            Power::Asleep(sources) => {
                let (armed, cause) = match button {
                    Button::Up => (sources.button_up, WakeCause::ButtonUp),
                    Button::Ok => (sources.button_ok, WakeCause::ButtonOk),
                    Button::Down => {
                        self.note("Down pressed: ignored in deep sleep (IO9 is not an LP GPIO)");
                        return;
                    }
                };
                if armed {
                    self.wake(cause);
                } else {
                    self.note(format!("{button:?} pressed: not a wake source now"));
                }
            }
        }
    }

    /// A firm shake: the LIS2DW12 wake-up interrupt.
    pub fn shake(&mut self) {
        match self.power {
            Power::Awake { .. } => self.note("Shake: ignored while awake (no event for it)"),
            Power::Asleep(sources) if sources.shake => self.wake(WakeCause::Shake),
            Power::Asleep(_) => self.note("Shake: not a wake source now"),
        }
    }

    pub fn set_usb(&mut self, present: bool) {
        if present == self.usb {
            return;
        }
        self.usb = present;
        let what = if present {
            "USB plugged in"
        } else {
            "USB unplugged"
        };
        match self.power {
            Power::Awake { .. } => {
                self.note(what);
                self.send(Event::UsbChanged(present));
            }
            Power::Asleep(sources) if present && sources.usb_plug => {
                self.wake(WakeCause::UsbPlugged)
            }
            Power::Asleep(_) => self.note(format!("{what}: no wake")),
        }
    }

    /// Software or watchdog reset: RTC time and RTC memory survive.
    pub fn reset(&mut self) {
        self.note("Reset");
        self.wake(WakeCause::Reset);
    }

    /// Battery pulled and put back: the RTC clock restarts at 0 and RTC
    /// memory holds garbage, so the saved state is rejected.
    pub fn power_cut(&mut self) {
        self.rtc_ms = 0;
        self.rtc_memory = [0xA7; SavedState::ENCODED_LEN];
        self.note("Power cut");
        self.wake(WakeCause::Reset);
    }

    /// Lets `ms` of RTC time pass, sending timeouts when deadlines are reached.
    pub fn advance(&mut self, ms: u64) {
        let target = self.rtc_ms.saturating_add(ms);
        // Each timeout either blanks the screen or leaves the deadline in
        // the future, so a few rounds always suffice.
        for _ in 0..8 {
            match self.power {
                Power::Awake {
                    until_ms: Some(deadline),
                } if deadline <= target => {
                    self.pass_until(deadline);
                    self.send(Event::Timeout);
                }
                _ => break,
            }
        }
        self.pass_until(target);
        self.check_battery_alert();
    }

    /// Moves the RTC clock to `to_ms`, charging the battery for the time in
    /// the current state.
    fn pass_until(&mut self, to_ms: u64) {
        let ms = to_ms.saturating_sub(self.rtc_ms);
        if ms > 0 && !self.usb {
            let s = ms as f64 / 1000.0;
            match self.power {
                Power::Asleep(_) => self.ledger.sleep += power::uah(power::sleep_ua() / 1000.0, s),
                Power::Awake { .. } => {
                    let ma = self.wait_mode.esp_ma() + power::others_ua() / 1000.0;
                    self.ledger.awake += power::uah(ma, s);
                }
            }
            self.ledger.battery_ms += ms;
        }
        self.rtc_ms = self.rtc_ms.max(to_ms);
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    pub fn clear_ledger(&mut self) {
        self.ledger = Ledger::default();
    }

    /// Call after the battery slider moves: the MAX17048 alert pin is a
    /// level, so a low cell wakes the chip if the alert is armed.
    pub fn check_battery_alert(&mut self) {
        if let Power::Asleep(sources) = self.power
            && sources.battery_alert
            && self.inputs.battery_mv < LOW_BATTERY_MV
        {
            self.wake(WakeCause::BatteryAlert);
        }
    }

    fn wake(&mut self, cause: WakeCause) {
        let decoded = SavedState::decode(&self.rtc_memory);
        let saved = decoded.unwrap_or_default();
        self.wakes += 1;
        if !self.usb {
            self.ledger.boot += power::uah(power::CPU_RUNNING_MA, power::BOOT_S);
        }
        self.note(format!(
            "Wake: {cause:?}{}",
            if decoded.is_none() {
                " (RTC memory invalid, default state)"
            } else {
                ""
            }
        ));
        let (pocket, output) = Pocket::wake(Wake {
            cause,
            now_ms: self.rtc_ms,
            usb_present: self.usb,
            saved,
            firmware: FIRMWARE,
        });
        self.pocket = Some(pocket);
        self.planner = RefreshPlanner::new();
        self.power = Power::Awake { until_ms: None };
        self.apply(output);
    }

    fn send(&mut self, event: Event) {
        let Some(pocket) = self.pocket.as_mut() else {
            return;
        };
        let output = pocket.handle(event, self.rtc_ms);
        self.apply(output);
    }

    /// Carries out one `Output` in field order. A sensor read is fed back as
    /// `Event::Readings` once the rest of the output is done.
    fn apply(&mut self, output: Output) {
        let readings = output.read_sensors.then(|| self.inputs.readings());
        if output.read_sensors {
            self.note("Read sensors");
            if !self.usb {
                self.ledger.reads += power::uah(power::CPU_RUNNING_MA, power::READ_S);
            }
        }
        if let Some(view) = output.show {
            self.draw(view);
        }
        match output.next {
            Next::Wait { until_ms } => self.power = Power::Awake { until_ms },
            Next::Sleep(sources) => {
                if let Some(pocket) = self.pocket.take() {
                    self.rtc_memory = pocket.saved_state().encode();
                }
                self.power = Power::Asleep(sources);
                self.note(format!("Deep sleep, wake on {}", describe(sources)));
                return;
            }
        }
        if let Some(readings) = readings {
            self.send(Event::Readings(readings));
        }
    }

    fn draw(&mut self, view: View) {
        if let Err(error) = pocket_ui::draw(&view, &mut self.frame) {
            self.note(format!("Draw failed: {error}"));
        }
        let refresh = self.planner.plan(&view);
        self.refreshes += 1;
        self.last_refresh = refresh;
        if !self.usb {
            self.ledger.refreshes += power::refresh_uah(self.wait_mode, refresh);
        }
        let kind = match refresh {
            Refresh::Full => "full",
            Refresh::Partial => "partial",
        };
        self.note(format!("Panel {kind} update: {}", view_name(&view)));
        self.shown = Some(view);
    }

    fn note(&mut self, text: impl Into<String>) {
        if self.log.len() == LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(LogLine {
            rtc_ms: self.rtc_ms,
            text: text.into(),
        });
    }
}

pub fn view_name(view: &View) -> &'static str {
    match view {
        View::Main(_) => "main",
        View::Info(_) => "device info",
        View::ChargeMe { .. } => "charge me",
        View::Blank => "blank",
    }
}

pub fn describe(sources: WakeSources) -> String {
    let names = [
        (sources.button_up, "UP"),
        (sources.button_ok, "OK"),
        (sources.shake, "shake"),
        (sources.usb_plug, "USB"),
        (sources.battery_alert, "battery alert"),
    ];
    let on: Vec<&str> = names
        .iter()
        .filter(|(armed, _)| *armed)
        .map(|(_, name)| *name)
        .collect();
    on.join(", ")
}

#[cfg(test)]
mod tests {
    use pocket_logic::TempStatus;
    use pocket_logic::config::{COOL_DOWN_MS, IDLE_TIMEOUT_MS};

    use super::*;

    fn device() -> Device {
        Device::new(Inputs::default())
    }

    fn shown_name(device: &Device) -> &'static str {
        device.shown().map(view_name).unwrap_or("nothing")
    }

    #[test]
    fn power_on_shows_main_then_sleeps_after_idle() {
        let mut d = device();
        assert_eq!(shown_name(&d), "main");
        assert!(matches!(d.power(), Power::Awake { until_ms: Some(_) }));
        d.advance(IDLE_TIMEOUT_MS);
        assert_eq!(shown_name(&d), "blank");
        assert_eq!(d.power(), Power::Asleep(WakeSources::NORMAL));
    }

    #[test]
    fn up_wakes_and_down_does_not() {
        let mut d = device();
        d.advance(IDLE_TIMEOUT_MS);
        d.press(Button::Down);
        assert!(matches!(d.power(), Power::Asleep(_)));
        d.press(Button::Up);
        assert_eq!(shown_name(&d), "main");
        d.press(Button::Down);
        assert_eq!(shown_name(&d), "device info");
    }

    #[test]
    fn low_battery_shows_charge_me_and_only_usb_wakes() {
        let mut d = device();
        d.advance(IDLE_TIMEOUT_MS);
        d.inputs.battery_mv = 3_300;
        d.check_battery_alert();
        assert_eq!(shown_name(&d), "charge me");
        assert_eq!(d.power(), Power::Asleep(WakeSources::USB_ONLY));
        d.press(Button::Ok);
        d.shake();
        assert_eq!(d.power(), Power::Asleep(WakeSources::USB_ONLY));
        d.set_usb(true);
        assert_eq!(shown_name(&d), "main");
        assert_eq!(
            d.power(),
            Power::Awake {
                until_ms: Some(d.rtc_ms() + IDLE_TIMEOUT_MS)
            }
        );
    }

    #[test]
    fn usb_keeps_it_awake_and_unplug_starts_cool_down_across_sleep() {
        let mut d = device();
        d.set_usb(true);
        d.advance(IDLE_TIMEOUT_MS);
        assert_eq!(shown_name(&d), "blank");
        assert_eq!(d.power(), Power::Awake { until_ms: None });
        d.set_usb(false);
        assert_eq!(shown_name(&d), "main");
        d.advance(IDLE_TIMEOUT_MS);
        assert!(matches!(d.power(), Power::Asleep(_)));
        let saved = d.stored_state().expect("saved before sleep");
        assert!(saved.warm_until_ms > d.rtc_ms());
        d.advance(5 * 60_000);
        d.press(Button::Ok);
        let status = d.pocket().unwrap().temp_status(d.rtc_ms());
        assert!(matches!(status, TempStatus::CoolingDown { .. }));
        d.advance(COOL_DOWN_MS);
        d.press(Button::Ok);
        assert_eq!(
            d.pocket().unwrap().temp_status(d.rtc_ms()),
            TempStatus::Reliable
        );
    }

    #[test]
    fn power_cut_rejects_rtc_memory() {
        let mut d = device();
        d.set_usb(true);
        d.set_usb(false);
        d.power_cut();
        assert_eq!(d.rtc_ms(), 0);
        assert_eq!(d.pocket().unwrap().temp_status(0), TempStatus::Reliable);
    }

    #[test]
    fn ledger_counts_battery_time_only() {
        let mut d = device();
        d.advance(IDLE_TIMEOUT_MS + 60_000);
        let ledger = *d.ledger();
        assert_eq!(ledger.battery_ms, IDLE_TIMEOUT_MS + 60_000);
        assert!(ledger.boot > 0.0 && ledger.reads > 0.0 && ledger.awake > 0.0);
        // Main screen and blank: two refreshes.
        assert!(
            (ledger.refreshes - 2.0 * power::refresh_uah(d.wait_mode, Refresh::Full)).abs() < 1e-9
        );
        let expected_sleep = power::uah(power::sleep_ua() / 1000.0, 60.0);
        assert!((ledger.sleep - expected_sleep).abs() < 1e-9);
        d.set_usb(true);
        d.advance(3_600_000);
        assert_eq!(d.ledger().battery_ms, ledger.battery_ms);
    }

    #[test]
    fn page_switch_is_a_partial_update() {
        let mut d = device();
        assert_eq!(d.last_refresh(), Refresh::Full);
        d.press(Button::Down);
        assert_eq!(d.last_refresh(), Refresh::Partial);
        d.advance(IDLE_TIMEOUT_MS);
        assert_eq!(shown_name(&d), "blank");
        assert_eq!(d.last_refresh(), Refresh::Full);
        d.press(Button::Up);
        assert_eq!(d.last_refresh(), Refresh::Full);
    }

    #[test]
    fn percent_is_clamped() {
        assert_eq!(percent_from_mv(3_000), 0);
        assert_eq!(percent_from_mv(3_750), 50);
        assert_eq!(percent_from_mv(4_400), 100);
    }
}

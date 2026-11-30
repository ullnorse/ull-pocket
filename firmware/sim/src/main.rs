//! ull-pocket on the PC: the real wake logic and screens in a window, with
//! buttons, a shake, USB, fake sensors and a fast-forward clock.
//!
//! Run from `firmware/`: `cargo run -p pocket-sim --release`.
//! `-- --screenshot out.png` saves the window after the first second and exits.

mod device;
mod power;

use core::sync::atomic::{AtomicBool, Ordering};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use power::{BATTERY_MAH, SLEEP_DRAINS, WaitMode};

use device::{Device, Inputs, Power, describe, view_name};
use eframe::egui;
use pocket_logic::config::{COOL_DOWN_MS, IDLE_TIMEOUT_MS, LOW_BATTERY_MV};
use pocket_logic::{Button, Refresh, TempStatus};
use pocket_ui::{HEIGHT, WIDTH};

/// Screen pixels per panel pixel.
const SCALE: f32 = 2.0;
const PAPER: egui::Color32 = egui::Color32::from_rgb(226, 224, 214);
const INK: egui::Color32 = egui::Color32::from_rgb(28, 28, 30);
const SPEEDS: [u32; 4] = [1, 10, 60, 600];

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ull-pocket simulator")
            .with_inner_size([1000.0, 760.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ull-pocket simulator",
        options,
        Box::new(|_cc| {
            let mut sim = Sim::new();
            sim.screenshot = screenshot_arg();
            Ok(Box::new(sim))
        }),
    )
}

struct Sim {
    device: Device,
    speed: u32,
    paused: bool,
    last_tick: Instant,
    /// Leftover simulated time below one millisecond.
    carry_ms: f64,
    /// The panel image and its inverse, for the flashes of a full update.
    textures: Option<[egui::TextureHandle; 2]>,
    /// Refresh count the textures were made for.
    texture_refresh: u32,
    /// When the last panel update started, in real time.
    refresh_started: Instant,
    /// For the battery-life estimate.
    views_per_day: f64,
    /// `--screenshot <path>`: save the window there, then close.
    screenshot: Option<PathBuf>,
    started: Instant,
    shot_requested: bool,
    shot_saved: Arc<AtomicBool>,
}

impl Sim {
    fn new() -> Self {
        Self {
            device: Device::new(Inputs::default()),
            speed: 1,
            paused: false,
            last_tick: Instant::now(),
            carry_ms: 0.0,
            textures: None,
            texture_refresh: u32::MAX,
            refresh_started: Instant::now(),
            views_per_day: 10.0,
            screenshot: None,
            started: Instant::now(),
            shot_requested: false,
            shot_saved: Arc::new(AtomicBool::new(false)),
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let real = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        if self.paused {
            return;
        }
        self.carry_ms += real * 1000.0 * f64::from(self.speed);
        let whole = self.carry_ms.floor();
        self.carry_ms -= whole;
        self.device.advance(whole as u64);
    }

    /// The image to show now. A full update flickers for
    /// `power::FULL_UPDATE_S` (shortened by the speed-up): this alternates
    /// the new image and its inverse in six steps and ends on the image.
    fn panel_texture(&mut self, ctx: &egui::Context) -> (egui::TextureHandle, bool) {
        let refreshes = self.device.refreshes();
        if self.textures.is_none() || self.texture_refresh != refreshes {
            let frame = self.device.frame();
            let mut normal = Vec::with_capacity((WIDTH * HEIGHT) as usize);
            let mut inverse = Vec::with_capacity((WIDTH * HEIGHT) as usize);
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let black = frame.is_black(x, y);
                    normal.push(if black { INK } else { PAPER });
                    inverse.push(if black { PAPER } else { INK });
                }
            }
            let size = [WIDTH as usize, HEIGHT as usize];
            let load = |name, pixels| {
                let image = egui::ColorImage::new(size, pixels);
                ctx.load_texture(name, image, egui::TextureOptions::NEAREST)
            };
            self.textures = Some([load("panel", normal), load("panel-inverse", inverse)]);
            if self.texture_refresh != u32::MAX {
                self.refresh_started = Instant::now();
            }
            self.texture_refresh = refreshes;
        }
        let [normal, inverse] = self.textures.clone().expect("made above");
        let refresh = self.device.last_refresh();
        let duration = power::update_s(refresh) / f64::from(self.speed);
        let elapsed = self.refresh_started.elapsed().as_secs_f64();
        if elapsed >= duration {
            return (normal, false);
        }
        if refresh == Refresh::Partial {
            // No flicker: the new image is simply there once BUSY drops.
            return (normal, true);
        }
        let step = (elapsed / duration * 6.0) as u32;
        let image = if step.is_multiple_of(2) && step < 5 {
            inverse
        } else {
            normal
        };
        (image, true)
    }

    fn device_ui(&mut self, ui: &mut egui::Ui) {
        let (texture, busy) = self.panel_texture(ui.ctx());
        let size = egui::vec2(WIDTH as f32 * SCALE, HEIGHT as f32 * SCALE);

        egui::Frame::new()
            .fill(egui::Color32::from_rgb(58, 60, 64))
            .corner_radius(18.0)
            .inner_margin(20.0)
            .show(ui, |ui| {
                ui.image((texture.id(), size));
            });
        ui.label(if busy {
            "Panel updating (BUSY high)"
        } else {
            "Panel idle"
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let big = egui::vec2(72.0, 36.0);
            if ui.add_sized(big, egui::Button::new("UP")).clicked() {
                self.device.press(Button::Up);
            }
            if ui.add_sized(big, egui::Button::new("OK")).clicked() {
                self.device.press(Button::Ok);
            }
            if ui.add_sized(big, egui::Button::new("DN")).clicked() {
                self.device.press(Button::Down);
            }
            if ui.add_sized(big, egui::Button::new("Shake")).clicked() {
                self.device.shake();
            }
        });
        ui.horizontal(|ui| {
            let mut usb = self.device.usb();
            if ui.checkbox(&mut usb, "USB plugged in").changed() {
                self.device.set_usb(usb);
            }
            if ui
                .button("Reset")
                .on_hover_text("RTC time and memory survive")
                .clicked()
            {
                self.device.reset();
            }
            if ui
                .button("Power cut")
                .on_hover_text("Battery out and back: RTC clock and memory are lost")
                .clicked()
            {
                self.device.power_cut();
            }
        });
        ui.label("Keys: ↑ UP, Enter OK, ↓ DN, S shake, U USB");
    }

    fn status_ui(&self, ui: &mut egui::Ui) {
        let d = &self.device;
        egui::Grid::new("status").num_columns(2).show(ui, |ui| {
            ui.label("RTC time");
            ui.label(clock(d.rtc_ms()));
            ui.end_row();

            ui.label("State");
            match d.power() {
                Power::Awake { until_ms: Some(t) } => ui.label(format!(
                    "awake, idle timeout in {}",
                    seconds(t.saturating_sub(d.rtc_ms()))
                )),
                Power::Awake { until_ms: None } => ui.label("awake, screen blank, waiting (USB)"),
                Power::Asleep(sources) => ui.label(format!("deep sleep: {}", describe(sources))),
            };
            ui.end_row();

            ui.label("Panel");
            ui.label(format!(
                "{} ({} refreshes)",
                d.shown().map(view_name).unwrap_or("nothing yet"),
                d.refreshes()
            ));
            ui.end_row();

            ui.label("Wakes");
            ui.label(d.wakes().to_string());
            ui.end_row();

            ui.label("Temp status");
            ui.label(match d.pocket().map(|p| p.temp_status(d.rtc_ms())) {
                Some(TempStatus::Reliable) => "reliable".to_owned(),
                Some(TempStatus::Charging) => "charging (unreliable)".to_owned(),
                Some(TempStatus::CoolingDown { minutes_left }) => {
                    format!("cooling down, {minutes_left} min left")
                }
                None => "asleep".to_owned(),
            });
            ui.end_row();

            ui.label("RTC memory");
            ui.label(match d.stored_state() {
                Some(s) if s.warm_until_ms > d.rtc_ms() => {
                    format!("warm until {}", clock(s.warm_until_ms))
                }
                Some(_) => "valid, no cool-down".to_owned(),
                None => "invalid (default on next wake)".to_owned(),
            });
            ui.end_row();
        });
    }

    fn time_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Speed");
            for speed in SPEEDS {
                ui.selectable_value(&mut self.speed, speed, format!("{speed}x"));
            }
            ui.checkbox(&mut self.paused, "Pause");
        });
        ui.horizontal(|ui| {
            ui.label("Skip");
            for (label, ms) in [
                ("+10 s", 10_000),
                ("+1 min", 60_000),
                ("+10 min", 600_000),
                ("+cool-down", COOL_DOWN_MS),
            ] {
                if ui.button(label).clicked() {
                    self.device.advance(ms);
                }
            }
        });
    }

    fn sensors_ui(&mut self, ui: &mut egui::Ui) {
        let inputs = &mut self.device.inputs;
        egui::Grid::new("sensors").num_columns(2).show(ui, |ui| {
            ui.checkbox(&mut inputs.sht40_ok, "SHT40 temperature");
            ui.add(egui::Slider::new(&mut inputs.temperature_c, -45.0..=125.0).suffix(" °C"));
            ui.end_row();
            ui.label("    humidity");
            ui.add(egui::Slider::new(&mut inputs.humidity_percent, 0.0..=100.0).suffix(" %"));
            ui.end_row();
            ui.checkbox(&mut inputs.bmp580_ok, "BMP580 pressure");
            ui.add(egui::Slider::new(&mut inputs.pressure_hpa, 300.0..=1250.0).suffix(" hPa"));
            ui.end_row();
            ui.checkbox(&mut inputs.max17048_ok, "MAX17048 battery");
            ui.add(egui::Slider::new(&mut inputs.battery_mv, 3_000..=4_400).suffix(" mV"));
            ui.end_row();
        });
        ui.label(format!(
            "Battery % is linear 3.3-4.2 V here; below {LOW_BATTERY_MV} mV the gauge alert fires. \
             New values show at the next read (OK or a wake)."
        ));
    }

    fn power_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Awake, the app waits in");
            for mode in [WaitMode::LightSleep, WaitMode::CpuIdle] {
                ui.selectable_value(&mut self.device.wait_mode, mode, mode.label());
            }
        });

        let ledger = *self.device.ledger();
        ui.horizontal(|ui| {
            ui.label(format!(
                "This run on battery ({}): {:.1} µAh",
                clock(ledger.battery_ms),
                ledger.total_uah()
            ));
            if ui.button("Clear").clicked() {
                self.device.clear_ledger();
            }
        });
        ui.label(format!(
            "    sleep {:.1}, awake {:.1}, boot {:.1}, reads {:.2}, refreshes {:.1} µAh",
            ledger.sleep, ledger.awake, ledger.boot, ledger.reads, ledger.refreshes
        ));
        if ledger.battery_ms < 10 * 60_000 {
            ui.label("    average: run at least 10 min on battery (try 600x)");
        } else if let Some(average) = ledger.average_ua() {
            let days = BATTERY_MAH * 1000.0 / average / 24.0;
            ui.label(format!(
                "    average {average:.1} µA: a full cell lasts {} at this pattern",
                duration_days(days)
            ));
        }

        let idle_s = IDLE_TIMEOUT_MS as f64 / 1000.0;
        let wait = self.device.wait_mode;
        ui.horizontal(|ui| {
            ui.label("Looks per day");
            ui.add(egui::Slider::new(&mut self.views_per_day, 0.0..=200.0).logarithmic(true));
        });
        ui.label(format!(
            "    one look (wake, read, draw, {idle_s:.0} s idle, blank): {:.1} µAh; \
             sleep floor {:.2} µA; {:.0} mAh cell lasts {}",
            power::per_view_uah(wait, idle_s),
            power::sleep_ua(),
            BATTERY_MAH,
            duration_days(power::life_days(wait, idle_s, self.views_per_day))
        ));
        ui.collapsing("Sleep currents and sources", |ui| {
            egui::Grid::new("drains").num_columns(3).show(ui, |ui| {
                for drain in &SLEEP_DRAINS {
                    ui.label(drain.part);
                    ui.label(format!("{} µA", drain.ua));
                    ui.label(drain.source);
                    ui.end_row();
                }
            });
            ui.label(
                "Awake: ESP32-C6 Tables 5-10/5-11 (28 mA CPU idle, 0.18 mA light sleep, \
                 38 mA running). Panel: 1.5 mA for 2 s per full update. Boot 150 ms and \
                 sensor read 12 ms are estimates; measure them. LiPo self-discharge \
                 (a few % a month) is not included and dominates once the floor is this low.",
            );
        });
    }

    fn log_ui(&self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in self.device.log() {
                    ui.monospace(format!("{}  {}", clock(line.rtc_ms), line.text));
                }
            });
    }

    fn keys(&mut self, ctx: &egui::Context) {
        let (up, ok, down, shake, usb) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::S),
                i.key_pressed(egui::Key::U),
            )
        });
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        if up {
            self.device.press(Button::Up);
        }
        if ok {
            self.device.press(Button::Ok);
        }
        if down {
            self.device.press(Button::Down);
        }
        if shake {
            self.device.shake();
        }
        if usb {
            let present = !self.device.usb();
            self.device.set_usb(present);
        }
    }
}

impl Sim {
    fn take_screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.screenshot.clone() else {
            return;
        };
        if self.shot_saved.load(Ordering::Acquire) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.shot_requested || self.started.elapsed().as_secs_f32() < 1.0 {
            return;
        }
        self.shot_requested = true;
        let saved = Arc::clone(&self.shot_saved);
        let ctx_after = ctx.clone();
        let callback = egui::ScreenshotCallback::new(move |image| {
            match save_png(&image, &path) {
                Ok(()) => println!("{}", path.display()),
                Err(error) => eprintln!("screenshot: {error}"),
            }
            saved.store(true, Ordering::Release);
            ctx_after.request_repaint();
        });
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(callback));
    }
}

fn screenshot_arg() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--screenshot" {
            return args.next().map(PathBuf::from);
        }
    }
    None
}

fn save_png(
    image: &egui::ColorImage,
    path: &std::path::Path,
) -> Result<(), Box<dyn core::error::Error>> {
    let [width, height] = image.size;
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(std::fs::File::create(path)?),
        u32::try_from(width)?,
        u32::try_from(height)?,
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
    encoder.write_header()?.write_image_data(&bytes)?;
    Ok(())
}

impl eframe::App for Sim {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        self.tick();
        self.keys(ctx);
        let battery_before = self.device.inputs.battery_mv;

        egui::Panel::left("device")
            .resizable(false)
            .exact_size(WIDTH as f32 * SCALE + 60.0)
            .show(ui, |ui| {
                ui.add_space(8.0);
                self.device_ui(ui);
                ui.separator();
                ui.heading("Log");
                self.log_ui(ui);
            });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Device");
            self.status_ui(ui);
            ui.separator();
            ui.heading("Time");
            self.time_ui(ui);
            ui.separator();
            ui.heading("Sensors");
            self.sensors_ui(ui);
            ui.separator();
            ui.heading("Battery");
            self.power_ui(ui);
        });

        if self.device.inputs.battery_mv != battery_before {
            self.device.check_battery_alert();
        }
        self.take_screenshot(ctx);
        ctx.request_repaint_after(core::time::Duration::from_millis(50));
    }
}

/// RTC time as h:mm:ss.
fn clock(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Days as "N days" or "N.N years".
fn duration_days(days: f64) -> String {
    if days >= 365.0 {
        format!("{:.1} years", days / 365.0)
    } else {
        format!("{days:.0} days")
    }
}

fn seconds(ms: u64) -> String {
    format!("{:.1} s", ms as f64 / 1000.0)
}

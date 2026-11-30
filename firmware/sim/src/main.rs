//! ull-pocket on the PC: the real wake logic and screens in a window, with
//! buttons, a shake, USB, fake sensors and a fast-forward clock.
//!
//! Run from `firmware/`: `cargo run -p pocket-sim --release`.

mod device;

use std::time::Instant;

use device::{Device, Inputs, Power, describe, view_name};
use eframe::egui;
use pocket_logic::config::{COOL_DOWN_MS, LOW_BATTERY_MV};
use pocket_logic::{Button, TempStatus};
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
            .with_inner_size([960.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ull-pocket simulator",
        options,
        Box::new(|_cc| Ok(Box::new(Sim::new()))),
    )
}

struct Sim {
    device: Device,
    speed: u32,
    paused: bool,
    last_tick: Instant,
    /// Leftover simulated time below one millisecond.
    carry_ms: f64,
    texture: Option<egui::TextureHandle>,
    /// Refresh count the texture was made for.
    texture_refresh: u32,
}

impl Sim {
    fn new() -> Self {
        Self {
            device: Device::new(Inputs::default()),
            speed: 1,
            paused: false,
            last_tick: Instant::now(),
            carry_ms: 0.0,
            texture: None,
            texture_refresh: u32::MAX,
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

    fn panel_texture(&mut self, ctx: &egui::Context) -> egui::TextureHandle {
        let refreshes = self.device.refreshes();
        if let Some(texture) = &self.texture
            && self.texture_refresh == refreshes
        {
            return texture.clone();
        }
        let frame = self.device.frame();
        let mut pixels = Vec::with_capacity((WIDTH * HEIGHT) as usize);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                pixels.push(if frame.is_black(x, y) { INK } else { PAPER });
            }
        }
        let image = egui::ColorImage::new([WIDTH as usize, HEIGHT as usize], pixels);
        let texture = ctx.load_texture("panel", image, egui::TextureOptions::NEAREST);
        self.texture = Some(texture.clone());
        self.texture_refresh = refreshes;
        texture
    }

    fn device_ui(&mut self, ui: &mut egui::Ui) {
        let texture = self.panel_texture(ui.ctx());
        let size = egui::vec2(WIDTH as f32 * SCALE, HEIGHT as f32 * SCALE);

        egui::Frame::new()
            .fill(egui::Color32::from_rgb(58, 60, 64))
            .corner_radius(18.0)
            .inner_margin(20.0)
            .show(ui, |ui| {
                ui.image((texture.id(), size));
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
            ui.heading("Log");
            self.log_ui(ui);
        });

        if self.device.inputs.battery_mv != battery_before {
            self.device.check_battery_alert();
        }
        ctx.request_repaint_after(core::time::Duration::from_millis(50));
    }
}

/// RTC time as h:mm:ss.
fn clock(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn seconds(ms: u64) -> String {
    format!("{:.1} s", ms as f64 / 1000.0)
}

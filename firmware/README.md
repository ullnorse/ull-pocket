# ull-pocket firmware

Stage 1: the parts that need no hardware. The ESP32-C6 app crate comes after the SSD1681 panel driver.

| Crate | What it is |
|---|---|
| `logic/` (`pocket-logic`) | `no_std`, no dependencies. Wake cause + saved state + events in, actions out. |
| `ui/` (`pocket-ui`) | `no_std`. Draws each screen into a 200x200 1-bit `Frame` (5000 bytes) with embedded-graphics 0.8 and u8g2-fonts. |
| `render/` (`pocket-render`) | Host tool. Renders every sample screen to `renders/*.png`. |
| `sim/` (`pocket-sim`) | Host tool. Runs the logic and screens in a window with simulated buttons, shake, USB, sensors, deep sleep, a fast-forward clock and a battery-life estimate. |

## v1 behaviour

The device does nothing while asleep. It wakes on UP, OK, a firm shake (LIS2DW12 wake-up), USB plug-in or the MAX17048 low-voltage alert. It reads the sensors and shows the main screen; UP/DN switch between the main and device-info screens; OK takes a fresh reading. After 30 s with no input it blanks the panel and sleeps. With USB present it never sleeps; after 30 s idle it blanks the panel and waits for a button or USB change. Below 3.4 V on battery it shows "Charge me" and sleeps with only USB as a wake source. Temperature and humidity are marked unreliable while USB is present and for 20 min after unplugging.

The constants are in `logic/src/config.rs`: idle timeout, cool-down, low-battery cut-off, shake threshold. The cool-down and shake threshold are guesses until the first board is measured.

## logic

- `Pocket::wake(Wake)` starts a wake: cause, RTC time, USB present, saved state, firmware version.
- `Pocket::handle(Event, now_ms)` takes `Button(Up|Ok|Down)`, `Readings`, `UsbChanged(bool)` or `Timeout`.
- Both return an `Output`, done in field order:
  - `read_sensors`: read SHT40, BMP580, MAX17048 and send back `Event::Readings` (`None` per failed sensor);
  - `show`: draw this `View` (`Main`, `Info`, `ChargeMe`, `Blank`) and refresh the panel;
  - `next`: `Wait { until_ms }` (wait for a button/USB edge, or send `Timeout` at `until_ms`; `None` = no deadline) or `Sleep(WakeSources)`.
- The logic never reads a clock and never loops: the app passes the RTC time (it keeps counting in deep sleep) and waits for interrupts or the deadline.
- `SavedState` is the only thing carried across deep sleep: the time until which temperature/humidity are still warm from charging, the time USB was last unplugged, and the wake count since power-on. Stored as a 24-byte array (`encode`/`decode`, with magic, format version 2 and checksum) so garbage RTC memory after power-on is rejected and no `unsafe` is needed.
- `RefreshPlanner` picks the panel update for each drawn view: full (2 s, flickers) for the first draw of a wake (the panel's deep sleep loses its RAM), for the blank and charge-me screens (they stay up through sleep) and after 5 partial updates in a row (panel datasheet); partial (0.26 s, no flicker) otherwise, so UP/DN and OK update without flicker. Make a new one at every wake.

## How the app will use it

One pass per wake:

1. Read the wake cause: reset reason, then the ext1 status (IO0 battery alert, IO1 USB, IO2 UP, IO3 shake, IO5 OK).
2. Load the saved state: `SavedState::decode` on the RTC-memory bytes, `SavedState::default()` if it fails.
3. `Pocket::wake(...)`, then loop: do the actions in each `Output`, feed back the next event. While waiting, DN (IO9) is not an LP GPIO: use a normal GPIO interrupt while awake.
4. On `Next::Sleep(sources)`: store `pocket.saved_state().encode()` in RTC memory.
5. Prepare pins for sleep (PARTS.md firmware rules): put the panel into deep sleep, hold DC/SCK/MOSI, never leave I2C low, CHG_DIS low or input, clear the MAX17048 alert, enable the BMP580 INT, set LIS2DW12 INT1 active-low with the wake-up threshold from `config::SHAKE_THRESHOLD_MG`.
6. Arm ext1 with the pins in `sources` and enter deep sleep. The battery alert pin is left out when `battery_alert` is false.

Later additions (Wi-Fi upload, Home Assistant, OTA) fit in as new `Event`s and `Output` fields, and new `SavedState` fields under a new format version.

## Run

From `firmware/`:

```sh
cargo test                                   # logic and UI tests on the PC
cargo run -p pocket-render                   # writes renders/*.png
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo build -p pocket-logic -p pocket-ui --target riscv32imac-unknown-none-elf   # no_std check for the C6
```

## Simulator

`cargo run -p pocket-sim --release` opens a window with the 200x200 panel at 2x. It runs the real `Pocket` and `draw` and plays the app's part: decodes `SavedState` from a fake RTC memory on each wake, carries out each `Output`, stores the state before deep sleep and keeps the last image on the panel while asleep.

- Buttons UP, OK, DN, Shake and the USB box (keys: arrows, Enter, S, U). In deep sleep only the armed wake sources wake it; DN never does (IO9).
- Sliders and fail boxes for each sensor; new values appear at the next read. Moving the battery below 3.4 V while asleep fires the gauge alert.
- RTC clock at 1x to 600x, pause, and skips (+10 s to a whole cool-down). Reset keeps RTC time and memory; Power cut clears both.
- The status pane shows the state, idle countdown, wake sources, temperature status and what RTC memory holds; the log lists every wake, read, refresh and sleep.
- A full panel update flickers for 2 s (GDEY0154D67 full update time), shortened by the speed-up.
- Battery: charge used on battery, split into sleep, awake, boot, reads and refreshes, the average current once 10 min have run, and the life of the 1200 mAh cell for a number of looks per day. The awake current depends on how the app waits: CPU idle (28 mA) or light sleep (0.18 mA), ESP32-C6 datasheet Tables 5-10 and 5-11.

`cargo run -p pocket-sim --release -- --screenshot out.png` saves the window after one second and exits.

### Battery model

Typical datasheet currents at 25 °C, all in `sim/src/power.rs` with their sources. Deep sleep totals 19.95 µA: ESP32-C6 7, BQ24073 4.3 (no input), MAX17048 hibernate 4, RT9080 2, LIS2DW12 at 12.5 Hz 1, panel deep sleep 1, BMP580 deep standby 0.55, SHT40 0.1. One look (wake, read, draw, 30 s idle, blank):

| Waiting in | Per look | 10 looks a day |
|---|---|---|
| CPU idle, 28 mA | 268 µAh | about 380 days |
| Light sleep, 0.18 mA | 5.2 µAh | about 6 years: the sleep floor dominates |

So the firmware should wait in light sleep (or with the CPU clock gated) and not spin through the 30 s idle time. Boot time (150 ms) and read time (12 ms) are estimates to measure on the board. Not modelled: LiPo self-discharge (a few % a month, which limits life long before 6 years), MAX17048 active periods, flash access, the LEDs, and the real ModelGauge percentage (the sim's is linear from 3.3 to 4.2 V).

## Renders

`renders/*.png` are drawn at 3x: 600x600 pixels for the panel's true 200x200 (1.54", about 7 px per mm, so the PNG at 100 % is roughly 3x the real size). Screens:

- Main: temperature, then a band that is either a warning in white on black (T/RH unreliable from USB heat or cool-down, or the SHT40 failed) or how the air feels from the dew point (dry below 2 °C, comfortable below 13 °C, sticky below 18 °C, oppressive above: the upper bands follow the US National Weather Service). Rows: humidity, pressure, dew point. Footer: battery glyph and %, "USB" while plugged in, and page dots.
- Device info: battery % and volts; power (USB charging or full, or time on battery since the last unplug); sensors; wakes since power-on; wake cause; firmware version; page dots.
- Charge me and blank.

Samples are in `ui/src/samples.rs`: normal, charging, cooling down, failed sensors, low battery, and extreme values (-20.5 and -45.0 °C, 125.0 °C, 0 and 100 % RH, 300, 1100 and 1250 hPa).

The `Frame` bytes use the SSD1681 black/white RAM layout: rows top to bottom, MSB = leftmost pixel, 1 = white. Screen coordinates are as the user sees the panel; the driver handles the mounting rotation.

Fonts come from U8g2 through the u8g2-fonts crate (logisoso, fub, helvR/helvB). Each font has its own licence; see the U8g2 LICENSE file.

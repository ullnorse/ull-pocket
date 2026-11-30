//! State kept in RTC memory across deep sleep.

use crate::config::COOL_DOWN_MS;

/// What one wake needs from the previous ones.
///
/// The app stores it as `[u8; SavedState::ENCODED_LEN]` (24 bytes) in RTC
/// memory, because after a power-on that memory holds garbage and a byte
/// array is valid for any content; `decode` rejects garbage and the app then
/// uses `SavedState::default()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SavedState {
    /// RTC time until which temperature and humidity are marked unreliable
    /// after USB was unplugged. 0 means no cool-down.
    pub warm_until_ms: u64,
    /// RTC time USB was last unplugged. `None`: not since power-on.
    pub unplugged_at_ms: Option<u64>,
    /// Wakes since power-on, this one included.
    pub wakes: u32,
}

const MAGIC: [u8; 2] = *b"UP";
const FORMAT_VERSION: u8 = 2;
/// `unplugged_at_ms: None` in the encoded form.
const NEVER: u64 = u64::MAX;
const PAYLOAD_LEN: usize = 20;

impl SavedState {
    /// Size of the encoded form: magic (2), format version (1), checksum (1),
    /// then little-endian `warm_until_ms` (8), `unplugged_at_ms` (8, all ones
    /// for `None`) and `wakes` (4).
    pub const ENCODED_LEN: usize = 4 + PAYLOAD_LEN;

    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut payload = [0; PAYLOAD_LEN];
        payload[0..8].copy_from_slice(&self.warm_until_ms.to_le_bytes());
        payload[8..16].copy_from_slice(&self.unplugged_at_ms.unwrap_or(NEVER).to_le_bytes());
        payload[16..20].copy_from_slice(&self.wakes.to_le_bytes());
        let mut bytes = [0; Self::ENCODED_LEN];
        bytes[0..2].copy_from_slice(&MAGIC);
        bytes[2] = FORMAT_VERSION;
        bytes[3] = checksum(&payload);
        bytes[4..].copy_from_slice(&payload);
        bytes
    }

    /// `None` when the bytes are not a saved state of this format (first
    /// power-on, or a firmware with a different layout).
    pub fn decode(bytes: &[u8; Self::ENCODED_LEN]) -> Option<Self> {
        let mut payload = [0; PAYLOAD_LEN];
        payload.copy_from_slice(&bytes[4..]);
        let valid =
            bytes[0..2] == MAGIC && bytes[2] == FORMAT_VERSION && bytes[3] == checksum(&payload);
        if !valid {
            return None;
        }
        let u64_at = |at: usize| {
            let mut word = [0; 8];
            word.copy_from_slice(&payload[at..at + 8]);
            u64::from_le_bytes(word)
        };
        let unplugged = u64_at(8);
        let mut wakes = [0; 4];
        wakes.copy_from_slice(&payload[16..20]);
        Some(Self {
            warm_until_ms: u64_at(0),
            unplugged_at_ms: (unplugged != NEVER).then_some(unplugged),
            wakes: u32::from_le_bytes(wakes),
        })
    }

    /// Fixes times that cannot be right, which means the RTC clock restarted
    /// while RTC memory survived: a cool-down end further ahead than a whole
    /// cool-down restarts the cool-down from now (the safe side), and an
    /// unplug time in the future is forgotten.
    pub(crate) fn checked(self, now_ms: u64) -> Self {
        let latest = now_ms.saturating_add(COOL_DOWN_MS);
        Self {
            warm_until_ms: self.warm_until_ms.min(latest),
            unplugged_at_ms: self.unplugged_at_ms.filter(|&t| t <= now_ms),
            wakes: self.wakes,
        }
    }
}

fn checksum(payload: &[u8; PAYLOAD_LEN]) -> u8 {
    payload
        .iter()
        .fold(0xA5, |sum: u8, byte| sum.rotate_left(1) ^ byte)
}

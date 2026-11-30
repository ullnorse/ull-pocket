//! Which kind of panel update to use for each drawn view.

use crate::View;

/// GDEY0154D67 update kinds (datasheet 7-2, typical at 25 °C).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    /// About 2 s; the panel flickers several times. Clears ghosting.
    Full,
    /// About 0.26 s, no flicker. Needs the previous image in the
    /// controller's RAM, so not possible as the first update of a wake: the
    /// panel's deep sleep does not keep its RAM.
    Partial,
}

/// After this many partial updates in a row the next update is full: the
/// panel datasheet recommends a full refresh after 5 fast or partial ones to
/// clear accumulated ghosting.
pub const MAX_PARTIALS: u8 = 5;

/// Picks the update kind for each view drawn during one wake. Make a new one
/// at every wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RefreshPlanner {
    /// The controller's RAM holds the image now on the panel.
    ram_valid: bool,
    partials: u8,
}

impl RefreshPlanner {
    pub const fn new() -> Self {
        Self {
            ram_valid: false,
            partials: 0,
        }
    }

    /// The kind to use for `view`, and counts it.
    ///
    /// The blank screen and "charge me" stay on the panel through a long
    /// sleep, so they are always full updates and leave no ghosting behind.
    pub fn plan(&mut self, view: &View) -> Refresh {
        let lasting = matches!(view, View::Blank | View::ChargeMe { .. });
        let refresh = if lasting || !self.ram_valid || self.partials >= MAX_PARTIALS {
            Refresh::Full
        } else {
            Refresh::Partial
        };
        self.ram_valid = true;
        self.partials = match refresh {
            Refresh::Full => 0,
            Refresh::Partial => self.partials + 1,
        };
        refresh
    }
}

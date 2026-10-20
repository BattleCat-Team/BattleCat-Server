//! Season 2 simulation time. Runtime connection time includes map loading, while the
//! client's input clock begins with the loaded world. Confirmations must share its epoch.

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Clock {
    origin: Option<(u64, u64)>,
    latest_input: Option<u64>,
}

impl Clock {
    /// Anchors once, then advances with monotonic server elapsed time. A client clock
    /// rebase starts a new epoch; ordinary packet jitter must not reset the origin.
    pub fn observe(&mut self, input: i64, elapsed: u64) -> u64 {
        let input = input as u64;
        if self.origin.is_none() || self.latest_input.is_some_and(|previous| (input.wrapping_sub(previous) as i64) < 0) {
            self.origin = Some((input, elapsed));
        }
        self.latest_input = Some(input);
        self.now(elapsed)
    }

    pub fn origin(&self) -> Option<(u64, u64)> {
        self.origin
    }

    pub fn now(&self, elapsed: u64) -> u64 {
        self.origin.map_or(0, |(input, started)| input.wrapping_add(elapsed.saturating_sub(started)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loading_time_is_not_reported_as_simulation_latency() {
        // Fresh live capture: input 8 / connection time 3073, then input 35 / time 3133.
        let mut clock = Clock::default();
        assert_eq!(clock.now(3000), 0);
        assert_eq!(clock.observe(8, 3073), 8);
        assert_eq!(clock.observe(35, 3133), 68);
        assert_eq!(clock.now(3173), 108);
        // Only genuine processing/transport jitter remains; the loading offset is gone.
        assert_eq!(clock.now(3133).wrapping_sub(35), 33);
    }

    #[test]
    fn a_rebase_preserves_signed_clock_bits() {
        let mut clock = Clock::default();
        clock.observe(1988, 2100);
        assert_eq!(clock.observe(995, 2200), 995);
        assert_eq!(clock.now(2207), 1002);
        assert_eq!(clock.observe(-12, 2300) as i64, -12);
        assert_eq!(clock.now(2320), 8);
    }
}

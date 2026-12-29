//! What a bot of the Practice Zone's "Abilities & Ultras" area does over and over, whoever is around.

use super::*;

/// How long a caster waits before each use, and before the first.
const CAST_EVERY_MS: u64 = 5000;
const FIRST_CAST_MS: u64 = 1500;
/// A sparring bot fires single rounds this far apart at least, so that full damage leaves time to try something out.
pub(super) const SPAR_EVERY_MS: u64 = 500;

#[derive(Debug, Clone, PartialEq)]
pub enum Drill {
    /// Stands and looks at a point.
    Stand { look: [f32; 3] },
    /// Shoots at the bots of the other team from where it stands.
    Spar,
    /// Runs along the points in a circle.
    Run { round: Vec<[f32; 3]> },
    /// Looks at a point and uses its ability or gadget there every few seconds.
    Cast { look: [f32; 3], kind: ForceUse },
}

impl Brain {
    /// Starts a drill; a control mode set later ends it.
    pub fn set_drill(&mut self, drill: Drill) {
        self.set_control_mode(if drill == Drill::Spar { ControlMode::Hold } else { ControlMode::Passive });
        self.drill = Some(drill);
        self.next_cast_at = None;
    }

    /// Whether the bot leaves the players alone.
    pub fn drilling(&self) -> bool { self.drill.is_some() }

    /// Whether the bot shoots at the other team's bots.
    pub fn sparring(&self) -> bool { self.drill == Some(Drill::Spar) }

    /// Follows the drill in place of the bot's own decisions; false for one that has it fight.
    pub(super) fn follow_drill(&mut self, me: &Me, world: &World, roam: &mut Roam) -> bool {
        let Some(drill) = self.drill.clone().filter(|drill| *drill != Drill::Spar) else { return false };
        self.target = None;
        self.reset_tactics();
        roam.decay();
        // A floor point is looked at from eye to eye, as a soldier standing there would be.
        let gaze = |look: [f32; 3]| Some(above(look, EYE_HEIGHT));
        match drill {
            Drill::Stand { look } => self.watch = gaze(look),
            Drill::Run { round } => {
                // The area is one open floor: the straight way is free.
                if self.path.is_empty() { self.path.extend(round.into_iter().map(Leg::Walk)); }
                self.sprinting = false;
            }
            Drill::Cast { look, kind } => {
                self.watch = gaze(look);
                let next = *self.next_cast_at.get_or_insert(me.now + FIRST_CAST_MS);
                if me.now >= next {
                    self.next_cast_at = Some(me.now + CAST_EVERY_MS);
                    self.force_use(kind);
                }
                self.use_utility(me, world, roam);
            }
            Drill::Spar => {}
        }
        true
    }
}

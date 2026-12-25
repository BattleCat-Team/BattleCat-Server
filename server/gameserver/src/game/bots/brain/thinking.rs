//! One tick of a bot's soldier: its spawn and death, and the input records of its life.

use super::*;
use walking::Gait;

/// Keeps since when `ready` has held.
fn hold_since(since: &mut Option<u64>, ready: bool, clock: u64) {
    if ready { since.get_or_insert(clock); } else { *since = None; }
}

/// What the bot does with its hands during one record.
struct Stance {
    clock: u64,
    state: u8,
    speed: f32,
    traversing: bool,
    throwing: bool,
    can_use_weapon: bool,
    holding_sniper: bool,
    holding_shotgun: bool,
    holding_marksman: bool,
}

impl Brain {
    /// The records since the previous call. A dead bot sends its dying action once and then nothing.
    pub fn think(&mut self, me: &Me, world: &World, roam: &mut Roam) -> Vec<Record> {
        roam.side = me.team;
        roam.known.caution = self.habits().caution;
        self.origin = Some(me.origin);
        if self.incarnation != Some(me.incarnation) {
            self.come_alive(me, roam);
        } else if me.teleported {
            // Sync brain position immediately when an ability (such as Ultra008) teleports the bot mid-life.
            if self.slide_left > 0 {
                self.push_locomotion(SLIDE_END);
                self.slide_exit_pending = true;
            }
            self.stand_at(me.spawn, me.now);
        }
        if !me.alive {
            roam.shooters.remove(&me.conn);
            return self.die(me, world, roam);
        }
        let start = self.clock.unwrap_or(me.now.saturating_sub(RECORD_MS));
        if !me.active {
            // Until the match starts the soldier stands at its spawn; its records carry the spawn transitions.
            let clock = me.now.max(start + 1);
            return vec![self.record(clock, me.origin, [0.; 2], STANDING)];
        }
        let restoring_weapon = self.restore_weapon(me);
        let was_throwing = self.throw_state.is_some();
        self.advance_throw(me, world);
        self.crowded = roam.crowded(me.conn);
        self.decide(me, world, roam);
        let last_round = self.last_round;
        let throwing = was_throwing || self.throw_state.is_some();
        // Rounds and reloads of this call change the clip before the server applies them.
        let mut weapon = me.weapon.clone();
        let holding = |is: fn(&Held) -> bool| me.weapon.as_ref().is_some_and(is);
        let holding_sniper = holding(|weapon| is_sniper(weapon.combat));
        let holding_shotgun = holding(|weapon| weapon.combat.bullets_per_round > 1);
        let holding_marksman = holding(|weapon| is_marksman(weapon.item_type));
        let watch = roam.objectives.first().map(|o| o.spot).or(self.hold.map(|(_, _, watch)| watch));
        let mut records = Vec::new();
        // Each record covers RECORD_MS: the time a tick leaves over waits for the next one, so a bot moves as far
        // as its clock advances and observers need not correct it.
        let start = start.max(me.now.saturating_sub(MAX_RECORDS * RECORD_MS));
        for step in 1..=me.now.saturating_sub(start) / RECORD_MS {
            let clock = start + step * RECORD_MS;
            let dt = RECORD_MS as f32 / 1000.;
            self.aim(dt, clock, watch);
            let before = self.position;
            let was_traversing = !self.traverse.is_empty();
            let (stick, state) = self.walk(Gait { dt, clock, speed_scale: me.kit.speed_scale, holding_sniper, holding_shotgun,
                shoot_sprint_delay: weapon.as_ref().map_or(0, |weapon| hip_fire(weapon).shoot_sprint_delay_ms),
                can_sprint: !throwing && !me.kit.blocks_fire && me.kit.speed_scale == 1. }, world);
            if state == SPRINTING { self.sprinted_at = clock; }
            // A soldier mantling or dropping holds its weapon down, as clients do.
            let traversing = was_traversing || !self.traverse.is_empty();
            let can_use_weapon = !throwing && !traversing && !restoring_weapon && clock >= self.weapon_ready_at
                && (!me.kit.blocks_fire || self.reload_until.is_some())
                && (me.kit.flash_shield.is_none() || self.aiming);
            let speed = flat_length(sub(self.position, before)) / dt;
            self.take_aim(me, &Stance { clock, state, speed, traversing, throwing, can_use_weapon, holding_sniper, holding_shotgun, holding_marksman });
            if can_use_weapon && let Some(weapon) = &mut weapon {
                self.handle_weapon(weapon, clock, dt, speed, world);
            }
            records.push(self.record(clock, me.origin, stick, state));
        }
        if self.last_round != last_round && let Some(target) = self.target.filter(|target| !target.device)
            && world.enemies.iter().any(|enemy| enemy.conn == target.conn && enemy.player) {
            roam.shooters.insert(me.conn, (target.conn, roam.known.clock));
        }
        records
    }

    /// Puts the soldier at rest at `spawn`.
    fn stand_at(&mut self, spawn: Spawn, now: u64) {
        self.position = spawn.position;
        self.heading = spawn.angle;
        self.speed = 0.;
        self.move_dir = [0.; 2];
        self.slide_left = 0;
        self.slide_distance = 0.;
        self.slide_limit = 0.;
        self.slide_cancel = false;
        self.jump_step = 0;
        self.jump_offset = 0.;
        self.path.clear();
        self.traverse.clear();
        self.facing = None;
        self.progress = (self.position, now);
    }

    /// Starts the soldier's new life.
    fn come_alive(&mut self, me: &Me, roam: &mut Roam) {
        (self.moved_at, self.hindrance, self.stuck_reported) = (me.now, None, false);
        roam.claims.remove(&me.conn);
        roam.approaches.remove(&me.conn);
        self.incarnation = Some(me.incarnation);
        self.stand_at(me.spawn, me.now);
        self.pitch = 0.;
        self.turn = [0.; 2];
        self.slide_exit_pending = false;
        self.land_pending = false;
        self.next_slide_at = me.now + 1500;
        self.next_jump_at = me.now + 1000;
        self.target = None;
        self.spotted.clear();
        self.cloak_pings.clear();
        self.surprised.clear();
        self.dying_sent = false;
        self.reload_until = None;
        self.burst_remaining = 0;
        self.burst_weapon = None;
        self.sniper_aim_since = None;
        self.shotgun_aim_since = None;
        self.marksman_aim_since = None;
        self.throw_state = None;
        if self.swing.take().is_some() { self.commands.push(BotCommand::MeleeSwing(false)); }
        self.skill_drawn_at = None;
        self.blitz_shield = false;
        self.weapon_ready_at = 0;
        self.purifier_firing = false;
        self.purifier_sent_at = 0;
        self.killstar_windup_ms = 0;
        self.killstar_updated_at = 0;
        self.killstar_cooling = false;
        self.killstar_fire_state = (false, false);
        // A respawn clears the server's aiming flag too.
        self.aiming = false;
        self.flinch = None;
        self.last_damage_at = None;
        self.next_utility_at = me.now + 2000 + self.random.below(2000) as u64;
        self.hold = None;
        self.stand = None;
        self.reset_tactics();
        self.role = match me.team {
            Some(team) => {
                let leaning = self.role_leaning();
                roam.assign_role(me.conn, team, leaning)
            }
            None => Role::Objective,
        };
    }

    fn die(&mut self, me: &Me, world: &World, roam: &mut Roam) -> Vec<Record> {
        roam.claims.remove(&me.conn);
        roam.approaches.remove(&me.conn);
        roam.lanes.remove(&me.conn);
        self.purifier_firing = false;
        self.killstar_windup_ms = 0;
        self.set_killstar_firing(false);
        self.killstar_cooling = false;
        if self.dying_sent || !me.active { return Vec::new(); }
        self.dying_sent = true;
        self.report_killer(me, world, roam);
        self.reset_tactics();
        self.target = None;
        self.locomotion += 1;
        self.actions.push(Action::Locomotion { sequence: self.locomotion, kind: DYING });
        if let Some(weapon) = &me.weapon { self.drop_weapon(me, weapon.item, weapon.item_type); }
        let clock = self.clock.map_or(me.now, |clock| me.now.max(clock + 1));
        vec![self.record(clock, me.origin, [0.; 2], STANDING)]
    }

    /// Draws the bot's weapon again after a skill; whether it does so now.
    fn restore_weapon(&mut self, me: &Me) -> bool {
        let restoring = if me.kit.holsters_primary {
            let drawn_at = *self.skill_drawn_at.get_or_insert(me.now);
            me.kit.stow_idle_skill && me.now >= drawn_at + 12_000
        } else {
            self.skill_drawn_at.take().is_some()
        };
        if restoring && let Some(weapon) = &me.weapon {
            self.skill_drawn_at = None;
            self.equip(weapon.item);
        }
        if self.blitz_shield != me.kit.blitz_shield {
            if self.blitz_shield {
                // Blitz Shield's authored holster time is 600 ms (`player_weapon_skill008_weapon.mweapon`),
                // plus the primary weapon's draw time (~500 ms): wait before aiming or firing.
                const BLITZ_SHIELD_STOW_MS: u64 = 1_100;
                self.weapon_ready_at = self.weapon_ready_at.max(me.now + BLITZ_SHIELD_STOW_MS);
            }
            self.blitz_shield = me.kit.blitz_shield;
            self.path.clear();
        }
        restoring
    }

    /// Tracks the ADS stance so snipers, shotguns and marksman rifles slow down, aim before firing and show it to observers.
    fn take_aim(&mut self, me: &Me, stance: &Stance) {
        let Stance { clock, speed, .. } = *stance;
        let target_visible = self.target.is_some_and(|target| target.seen_at == self.decided_at);
        let target_range = self.target.map_or(0., |target| distance(above(self.position, EYE_HEIGHT), target.position));
        let steady = stance.can_use_weapon && self.reload_until.is_none() && target_visible && stance.state != SPRINTING
            && self.jump_step == 0 && self.slide_left == 0;
        let sniper = stance.holding_sniper && steady && speed <= SNIPER_ADS_SPEED + 0.4
            && self.last_damage_at.is_none_or(|hit_at| clock >= hit_at + SNIPER_DAMAGE_RECOVERY_MS);
        let shotgun = stance.holding_shotgun && steady && target_range > 4.5 && speed <= SHOTGUN_ADS_SPEED + 0.4;
        let marksman = stance.holding_marksman && steady && target_range > MARKSMAN_HIP_RANGE && speed <= STRAFE_SPEED + 0.5;
        hold_since(&mut self.sniper_aim_since, sniper, clock);
        hold_since(&mut self.shotgun_aim_since, shotgun, clock);
        hold_since(&mut self.marksman_aim_since, marksman, clock);
        if me.kit.flash_shield.is_some() { return; }
        let sonar = me.kit.sonar_active && target_visible && !stance.traversing && !stance.throwing && self.slide_left == 0;
        // A bot that closes in runs and fires from the hip; one that holds its distance aims and slows down.
        let normal = !stance.holding_sniper && !stance.holding_shotgun && !stance.holding_marksman && steady && target_range > 3.5 && !self.chasing;
        let aim = sniper || shotgun || marksman || sonar || normal;
        if aim != self.aiming { self.set_aim(aim); }
    }
}

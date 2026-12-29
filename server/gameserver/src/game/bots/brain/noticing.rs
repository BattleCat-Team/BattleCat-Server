//! Whom a bot sees and which enemy or device it fights.

use super::*;
use super::super::Difficulty;

/// A cloaked enemy's shimmer gives its position away this long.
const CLOAK_PING_WINDOW_MS: u64 = 450;

/// How well a difficulty notices the shimmer of cloaked enemies.
struct CloakSense {
    range: f32,
    /// Within this range it notices them on any side.
    bump_range: f32,
    initial_ms: u64,
    interval_ms: u64,
    memory_ms: u64,
}

/// Weak bots cannot see cloaked enemies at all; Medium and Strong bots only receive delayed
/// periodic position pings when looking directly at the shimmer within close/mid range.
fn cloak_sense(tier: Difficulty) -> Option<CloakSense> {
    match tier {
        Difficulty::Weak => None,
        Difficulty::Medium => Some(CloakSense { range: 14., bump_range: 0., initial_ms: 1100, interval_ms: 1200, memory_ms: 1600 }),
        Difficulty::Strong => Some(CloakSense { range: 22., bump_range: 4.0, initial_ms: 650, interval_ms: 850, memory_ms: 1800 }),
    }
}

fn exposed(soldier: &Soldier) -> bool { soldier.alive && soldier.in_sight && soldier.entity.is_some() }

fn nearest<'a>(soldiers: impl Iterator<Item = &'a Soldier>, eye: [f32; 3]) -> Option<Soldier> {
    soldiers.copied().min_by(|a, b| distance(eye, a.position).total_cmp(&distance(eye, b.position)))
}

impl Brain {
    /// Picks or keeps a target, reloads when idle and plans where to go.
    pub(super) fn decide(&mut self, me: &Me, world: &World, roam: &mut Roam) {
        let now = me.now;
        self.decided_at = now;
        if self.follow_drill(me, world, roam) { return; }
        if self.control_mode == ControlMode::Passive {
            self.target = None;
            self.reset_tactics();
            roam.decay();
            if self.force_use.is_some() {
                self.use_utility(me, world, roam);
            }
            self.plan_route(me, world, roam);
            return;
        }
        self.notice_cloaked(now, world);
        self.notice(now, world);
        // Track surprise reaction when shot by an enemy not yet noticed.
        for &conn in &me.attackers {
            self.surprised.entry(conn).or_insert(now);
        }
        self.surprised.retain(|conn, _| me.attackers.contains(conn));
        let attacker = self.known_attacker(me, world);
        self.track_target(me, world);
        self.pick_target(me, world, attacker);
        roam.decay();
        self.report_target(me, world, roam);
        self.reload_idle(me);
        if !self.sparring() { self.use_utility(me, world, roam); }
        self.plan_route(me, world, roam);
        self.look_out(me, world, roam);
        self.update_idle_scan(me.now, world, roam);
    }

    /// The ground distance to `point` and how far aside of the bot's heading it lies.
    fn bearing(&self, point: [f32; 3]) -> (f32, f32) {
        let to = sub(point, self.position);
        (flat_length(to), angle_between(self.heading, to[0].atan2(to[2])).abs())
    }

    fn notice_cloaked(&mut self, now: u64, world: &World) {
        let Some(sense) = cloak_sense(self.tier) else {
            self.cloak_pings.clear();
            return;
        };
        for soldier in world.enemies {
            if !soldier.cloaked {
                self.cloak_pings.remove(&soldier.conn);
                continue;
            }
            let (dist, angle) = self.bearing(soldier.position);
            if !exposed(soldier) || dist > sense.range || dist > sense.bump_range && angle > HALF_VISION_CONE { continue; }
            let ping = self.cloak_pings.entry(soldier.conn).or_insert(CloakPing { since: now, last_seen: now, ping_at: 0, position: soldier.position });
            if now.saturating_sub(ping.last_seen) > 300 { *ping = CloakPing { since: now, last_seen: now, ping_at: 0, position: soldier.position }; }
            ping.last_seen = now;
            if now >= ping.since + sense.initial_ms && (ping.ping_at == 0 || now >= ping.ping_at + sense.interval_ms) {
                ping.ping_at = now;
                ping.position = soldier.position;
            }
        }
        self.cloak_pings.retain(|_, ping| now.saturating_sub(ping.last_seen) <= sense.memory_ms);
    }

    fn in_vision(&self, soldier: &Soldier) -> bool {
        let (dist, angle) = self.bearing(soldier.position);
        !soldier.cloaked && exposed(soldier) && dist <= SIGHT_RANGE && (dist <= HEARING_RANGE || angle <= HALF_VISION_CONE)
    }

    /// Updates per-enemy perception timers: continuous sight accumulates toward perception_delay;
    /// losing sight briefly uses the shorter reacquire_delay.
    fn notice(&mut self, now: u64, world: &World) {
        for soldier in world.enemies {
            if soldier.cloaked {
                self.spotted.remove(&soldier.conn);
            } else if self.in_vision(soldier) {
                match self.spotted.get_mut(&soldier.conn) {
                    Some(entry) if now.saturating_sub(entry.last) <= 250 => entry.last = now,
                    known => {
                        let reacquire = known.is_some_and(|entry| now.saturating_sub(entry.last) <= TARGET_MEMORY_MS);
                        self.spotted.insert(soldier.conn, Spotted { since: now, last: now, reacquire });
                    }
                }
            }
        }
        self.spotted.retain(|_, entry| now.saturating_sub(entry.last) <= TARGET_MEMORY_MS);
    }

    fn noticed(&self, soldier: &Soldier, now: u64) -> bool {
        if soldier.cloaked {
            return self.cloak_pings.get(&soldier.conn).is_some_and(|ping| ping.ping_at > 0 && now < ping.ping_at + CLOAK_PING_WINDOW_MS);
        }
        let Some(entry) = self.spotted.get(&soldier.conn).filter(|_| self.in_vision(soldier)) else { return false };
        let delay_s = if entry.reacquire { self.difficulty.reacquire_delay } else {
            let (dist, angle) = self.bearing(soldier.position);
            let angle_frac = (angle / HALF_VISION_CONE).clamp(0., 1.);
            let range_frac = ((dist - 8.) / (SIGHT_RANGE - 8.)).clamp(0., 1.);
            let edge = 1. + (self.difficulty.periphery_multiplier.max(1.) - 1.) * angle_frac.max(range_frac * 0.7);
            self.difficulty.perception_delay * edge
        };
        now >= entry.since + (delay_s.max(0.) * 1000.) as u64
    }

    /// The latest attacker the bot has made out.
    fn known_attacker(&self, me: &Me, world: &World) -> Option<Soldier> {
        let surprise_ms = (self.difficulty.surprise_reaction.max(0.) * 1000.) as u64;
        me.attackers.iter().find_map(|&conn| {
            let soldier = world.enemies.iter().find(|soldier| soldier.conn == conn && exposed(soldier) && !soldier.cloaked)?;
            let ready = self.noticed(soldier, me.now)
                || self.target.is_some_and(|target| target.conn == conn)
                || self.surprised.get(&conn).is_some_and(|&at| me.now >= at + surprise_ms);
            ready.then_some(*soldier)
        })
    }

    /// Follows the current target, or forgets it.
    fn track_target(&mut self, me: &Me, world: &World) {
        let now = me.now;
        let Some(mut target) = self.target else { return };
        let elapsed = now.saturating_sub(target.seen_at).max(1) as f32 / 1000.;
        let velocity = |at: [f32; 3]| std::array::from_fn(|axis| (at[axis] - target.position[axis]) / elapsed);
        if target.device {
            // A device target holds while it can still be shot and seen; any noticed soldier takes over later.
            let eye = above(self.position, EYE_HEIGHT);
            let device = me.hostile_devices.iter().filter_map(|device| device.aim)
                .find(|&aim| distance(aim, target.position) < 1.5 && self.device_in_sight(eye, aim, world));
            self.target = device.map(|aim| Target { position: aim, velocity: velocity(aim), seen_at: now, ..target });
            return;
        }
        self.target = match world.enemies.iter().find(|soldier| soldier.conn == target.conn).filter(|soldier| soldier.alive) {
            Some(soldier) if soldier.cloaked => {
                let memory_ms = cloak_sense(self.tier).map_or(0, |sense| sense.memory_ms);
                self.cloak_pings.get(&soldier.conn).filter(|ping| ping.ping_at > 0 && now < ping.ping_at + memory_ms).map(|ping| {
                    if ping.ping_at == now {
                        target = Target { position: ping.position, velocity: [0.; 3], crouched: soldier.crouched, seen_at: now, ..target };
                    } else if now >= ping.ping_at + CLOAK_PING_WINDOW_MS {
                        target.shooting = false;
                    }
                    target
                })
            }
            Some(soldier) if exposed(soldier) => {
                let velocity = velocity(soldier.position);
                if now > target.seen_at + REACQUIRE_GAP_MS {
                    let reacquire_ms = ((self.difficulty.reacquire_delay + self.difficulty.shoot_reaction) * 1000.) as u64;
                    target.in_view_since = now;
                    target.ready_at = target.ready_at.max(now + reacquire_ms);
                }
                Some(Target { velocity, position: soldier.position, crouched: soldier.crouched, seen_at: now, ..target })
            }
            Some(_) if now < target.seen_at + TARGET_MEMORY_MS => Some(Target { shooting: false, ..target }),
            _ => None,
        };
    }

    /// The nearest hostile device worth shooting, and whether it threatens the bot.
    /// Bots shoot hostile equipment primarily when it is actively hurting or pursuing them;
    /// Weak bots only react to close threats, Medium bots ignore passive equipment, and Strong bots
    /// only shoot unthreatening equipment when it is close and directly in front of them.
    fn shootable_device(&self, me: &Me, world: &World, eye: [f32; 3]) -> Option<([f32; 3], bool)> {
        me.hostile_devices.iter().filter_map(|device| {
            let aim = device.aim?;
            let (dist, (_, angle)) = (distance(eye, aim), self.bearing(aim));
            let eligible = match self.tier {
                _ if !device.threatening => self.tier == Difficulty::Strong && dist <= 8. && angle <= 35_f32.to_radians(),
                Difficulty::Weak => dist <= 10. && (dist <= 5. || angle <= HALF_VISION_CONE),
                Difficulty::Medium | Difficulty::Strong => dist <= DEVICE_SIGHT_RANGE && (dist <= DEVICE_NOTICE_RANGE || angle <= HALF_VISION_CONE),
            };
            (eligible && self.device_in_sight(eye, aim, world)).then_some((aim, device.threatening))
        }).min_by(|a, b| distance(eye, a.0).total_cmp(&distance(eye, b.0)))
    }

    /// Turns to an enemy or a device where the bot has no target in view, or to a much more urgent one.
    fn pick_target(&mut self, me: &Me, world: &World, attacker: Option<Soldier>) {
        let now = me.now;
        let eye = above(self.position, EYE_HEIGHT);
        let current = self.target.filter(|target| target.seen_at == now && !target.device);
        if current.is_some() { self.sprinting = false; }
        let device = self.shootable_device(me, world, eye);
        // Medium/Strong bots shoot a threatening device that is clearly the nearer threat than the soldier they would fight.
        let tier = self.tier;
        let device_first = |soldier: &Soldier| device.is_some_and(|(aim, threatening)| {
            let dist = distance(eye, aim);
            threatening && tier != Difficulty::Weak && dist < distance(eye, soldier.position) * DEVICE_PREFERENCE
                && (dist <= DEVICE_CLOSE_THREAT || !me.attackers.is_empty())
        });
        let Some(current) = current else {
            let free = |soldier: &&Soldier| !self.crowded.contains(&soldier.conn);
            let noticed = || world.enemies.iter().filter(|soldier| self.noticed(soldier, now));
            let soldier = attacker.filter(|soldier| free(&soldier)).or_else(|| nearest(noticed().filter(free), eye))
                .or(attacker).or_else(|| nearest(noticed(), eye));
            match (soldier, device) {
                (Some(soldier), _) if !device_first(&soldier) => self.engage_seen(soldier, me),
                (_, Some((aim, _))) if self.target.is_none() => self.engage_device(aim, now),
                _ => {}
            }
            return;
        };
        // Enough others shoot at that player: this bot turns to someone else it sees.
        if self.crowded.contains(&current.conn) {
            let other = nearest(world.enemies.iter().filter(|soldier| !self.crowded.contains(&soldier.conn) && self.noticed(soldier, now)), eye);
            if let Some(soldier) = other { return self.engage_seen(soldier, me); }
        }
        if self.tier == Difficulty::Weak { return; }
        // Medium/Strong bots switch to a much closer immediate threat or visible attacker.
        let current_dist = distance(eye, current.position);
        let urgent = attacker.filter(|soldier| soldier.conn != current.conn && distance(eye, soldier.position) < current_dist * 0.75)
            .or_else(|| nearest(world.enemies.iter().filter(|soldier| soldier.conn != current.conn && self.noticed(soldier, now)), eye)
                .filter(|soldier| distance(eye, soldier.position) < 12_f32.min(current_dist * 0.55)));
        if let Some(soldier) = urgent {
            self.engage_seen(soldier, me);
        } else if let Some((aim, _)) = device
            && world.enemies.iter().find(|soldier| soldier.conn == current.conn).is_some_and(device_first) {
            self.engage_device(aim, now);
        }
    }

    /// Engages a soldier where the bot knows them to be: a cloaked one at its last shimmer.
    fn engage_seen(&mut self, soldier: Soldier, me: &Me) {
        let ping = self.cloak_pings.get(&soldier.conn).filter(|_| soldier.cloaked);
        let position = ping.map_or(soldier.position, |ping| ping.position);
        self.engage(Soldier { position, ..soldier }, me);
    }

    fn reload_idle(&mut self, me: &Me) {
        let recovering = self.retreat.is_some() && self.target.is_some_and(|target| target.seen_at != me.now);
        if (self.target.is_none() || recovering) && !me.kit.blocks_fire && self.throw_state.is_none()
            && self.reload_until.is_none() && let Some(weapon) = &me.weapon
            && weapon.clip < weapon.capacity / 2 && weapon.reserve > 0 {
            self.reload_until = Some(me.now + reload_duration_ms(weapon));
            self.reload_started = Some((weapon.clip, weapon.reserve));
            self.burst_remaining = 0;
        }
    }
}

//! How a bot moves along its path: speed, slides, jumps and the way around the payload.

use super::*;
use super::super::Difficulty;

/// What limits a bot's movement during one record.
#[derive(Clone, Copy)]
pub(super) struct Gait {
    pub dt: f32,
    pub clock: u64,
    pub shoot_sprint_delay: u64,
    pub speed_scale: f32,
    pub can_sprint: bool,
    pub holding_sniper: bool,
    pub holding_shotgun: bool,
}

/// The way before the bot at the start of a record.
struct Ahead {
    from: [f32; 3],
    length: f32,
    /// How far the bot looks away from the way it goes.
    aside: f32,
    under_low_ceiling: bool,
    approaching_low_ceiling: bool,
    fighting: bool,
    sprint: bool,
}

impl Brain {
    /// Follows the planned path with smooth acceleration/deceleration, low-ceiling slides, slide-cancelling and corner jumps on
    /// harder difficulties; returns the stick (strafe, forward) and the movement state.
    pub(super) fn walk(&mut self, gait: Gait, world: &World) -> ([f32; 2], u8) {
        if self.land_pending {
            self.land_pending = false;
            self.push_locomotion(LAND_END);
        }
        if let Some(stick) = self.step_traverse() { return (stick, RUNNING); }
        // Strip active jump offset so path following operates on the navmesh floor.
        self.position[1] -= self.jump_offset;
        let ahead = self.look_ahead(gait, world);
        // If a previous slide ended without a jump-cancel (e.g. under a low ceiling or into a traversal),
        // jump-cancel as soon as the bot is clear and grounded so remote observers cannot stay stuck sliding.
        if self.slide_exit_pending && !ahead.under_low_ceiling && self.slide_left == 0 && self.jump_step == 0 {
            self.start_jump(gait.clock);
        }
        self.start_tricks(gait, &ahead);
        let sliding = self.advance_slide(gait, &ahead);
        self.change_speed(gait, &ahead, sliding);
        // The payload rolls over nobody: whoever stands where it comes steps aside.
        if self.path.is_empty() && in_cover(world.cover, self.position, COVER_MARGIN - 0.05)
            && let Some(aside) = around_covers(world.cover, self.position, self.position, world.navigation) {
            self.path.push(Leg::Walk(aside));
        }
        if self.path.is_empty() {
            self.coast(gait.dt, world);
        } else if self.follow_path(gait.dt, world, ahead.from, sliding) {
            return self.walk(gait, world);
        }
        self.advance_jump();
        self.position[1] += self.jump_offset;

        let moved = [self.position[0] - ahead.from[0], 0., self.position[2] - ahead.from[2]];
        let moved_len = flat_length(moved);
        if sliding { self.slide_distance += moved_len; }
        if moved_len < 1e-4 { return ([0.; 2], if ahead.under_low_ceiling { CROUCHED } else { STANDING }); }
        self.move_dir = [moved[0] / moved_len, moved[2] / moved_len];
        let direction = moved[0].atan2(moved[2]) - self.heading;
        let state = if sliding { SLIDING } else if ahead.under_low_ceiling { CROUCHED }
            else if ahead.sprint && self.speed > RUN_SPEED + 0.5 { SPRINTING } else { RUNNING };
        ([direction.sin(), direction.cos()], state)
    }

    /// Takes the next step of a mantle or drop; gives its stick.
    fn step_traverse(&mut self) -> Option<[f32; 2]> {
        let (at, action) = self.traverse.pop_front()?;
        if self.traverse.is_empty() { self.facing = None; }
        let moved = sub(at, self.position);
        self.position = at;
        self.jump_step = 0;
        self.jump_offset = 0.;
        if self.slide_left > 0 {
            self.break_slide();
            self.slide_distance = 0.;
            self.slide_limit = 0.;
        }
        self.speed = RUN_SPEED;
        self.actions.extend(action);
        let direction = if flat_length(moved) < 1e-4 { 0. } else { moved[0].atan2(moved[2]) - self.heading };
        Some([direction.sin(), direction.cos()])
    }

    /// Ends a slide that something else interrupts; its jump-cancel follows later.
    fn break_slide(&mut self) {
        self.slide_left = 0;
        self.slide_cancel = false;
        self.slide_exit_pending = true;
        self.push_locomotion(SLIDE_END);
    }

    fn land(&mut self) {
        self.jump_step = 0;
        self.jump_offset = 0.;
        self.push_locomotion(LAND_START);
        self.land_pending = true;
    }

    fn look_ahead(&self, gait: Gait, world: &World) -> Ahead {
        let from = self.position;
        let to = self.path.first().map(|leg| sub(leg.end(), from));
        let under_low_ceiling = low_ceiling(from, world);
        let approaching_low_ceiling = !under_low_ceiling && to.is_some_and(|to| {
            let len = flat_length(to);
            if len < 0.1 { return false; }
            let dir = [to[0] / len, 0., to[2] / len];
            [0.8f32, 1.6].into_iter().any(|dist| {
                let step = dist.min(len);
                low_ceiling([from[0] + dir[0] * step, from[1] + to[1] * (step / len), from[2] + dir[2] * step], world)
            })
        });
        let length = self.path_length(from);
        let aside = to.map(|to| if flat_length(to) < 1e-3 { 0. } else { angle_between(self.heading, to[0].atan2(to[2])).abs() });
        // Soldiers cannot fire while they sprint: a bot that sees its target, or fired just now, does not sprint.
        let fighting = self.target.is_some_and(|target| target.seen_at + 100 >= gait.clock) || gait.clock < self.last_round + gait.shoot_sprint_delay;
        let sprint = gait.can_sprint && !under_low_ceiling && self.sprinting && !self.wary && !fighting && length >= SPRINT_MIN_DISTANCE
            && aside.is_some_and(|aside| aside < SPRINT_TURN);
        Ahead { from, length, aside: aside.unwrap_or(0.), under_low_ceiling, approaching_low_ceiling, fighting, sprint }
    }

    /// Triggers slide-cancels and corner jumps on Medium (occasionally) and Strong (frequently, including in combat) when clear of ledges.
    /// Snipers do not slide-cancel or jump-shot while engaging a visible target.
    /// Under or approaching a low ceiling, bots crouch rather than sliding so they never get stuck in a slide without a jump-cancel.
    fn start_tricks(&mut self, gait: Gait, ahead: &Ahead) {
        if !gait.can_sprint || ahead.under_low_ceiling || ahead.approaching_low_ceiling || gait.holding_sniper && ahead.fighting
            || self.tier == Difficulty::Weak || self.slide_left > 0 || self.jump_step > 0
            || self.path.is_empty() || !self.clear_of_ledges(ahead.from, 4.5) { return; }
        let strong = self.tier == Difficulty::Strong;
        let (corner_chance, slide_chance) = if strong { (1.0, 0.09) } else { (0.35, 0.025) };
        let (clock, running_slide) = (gait.clock, ahead.sprint && self.speed >= 6.0 && gait.clock >= self.next_slide_at);
        if clock >= self.next_jump_at && self.speed >= RUN_SPEED * 0.8 && self.approaching_corner(ahead.from) && self.random.chance(corner_chance) {
            if running_slide && self.random.chance(0.5) {
                self.start_slide(clock, true);
            } else {
                self.start_jump(clock);
            }
        } else if (running_slide && ahead.length >= 5.5 && self.random.chance(slide_chance))
            || (strong && ahead.fighting && ahead.length >= 3.5 && self.speed >= STRAFE_SPEED * 0.8
                && clock >= self.next_slide_at && self.random.chance(0.05)) {
            self.start_slide(clock, true);
        }
    }

    /// Advances an active slide's timer and clamps it to `playermovement.juice` max slide distance and min velocity; whether it goes on.
    /// Exits open-space slides via slide-cancel jump (`SLIDE_END` + `JUMP_START`) so remote observers never stay stuck sliding;
    /// under a low ceiling, defers the jump-cancel until clear of overhead geometry.
    fn advance_slide(&mut self, gait: Gait, ahead: &Ahead) -> bool {
        if self.slide_left == 0 { return false; }
        self.slide_left -= 1;
        let clear = !ahead.under_low_ceiling && !ahead.approaching_low_ceiling;
        if !(!gait.can_sprint && clear || self.slide_left == 0 || self.slide_distance >= self.slide_limit
            || self.speed <= SLIDE_MIN_SPEED || self.path.is_empty()) { return true; }
        let pending = self.slide_exit_pending;
        self.break_slide();
        if !ahead.under_low_ceiling && self.jump_step == 0 {
            self.slide_exit_pending = pending;
            self.start_jump(gait.clock);
        }
        false
    }

    fn change_speed(&mut self, gait: Gait, ahead: &Ahead, sliding: bool) {
        if sliding {
            self.speed = (self.speed - SLIDE_DECEL * gait.dt).max(SLIDE_MIN_SPEED);
            return;
        }
        let aim_speed = if self.aiming && gait.speed_scale == 1. { AIM_SPEED } else { 1. };
        let run_speed = run_speed(ahead.aside) * aim_speed;
        let target_speed = if self.path.is_empty() {
            0.
        } else if ahead.under_low_ceiling {
            CROUCH_SPEED
        } else if gait.holding_sniper && ahead.fighting {
            // Snipers slow down to ADS strafe speed while aiming at a visible target (cannot shoot accurately while running).
            SNIPER_ADS_SPEED
        } else if gait.holding_shotgun && ahead.fighting && self.target.is_some_and(|target| distance(ahead.from, target.position) > 4.5) {
            // Shotguns slow to ADS speed beyond point-blank so bots ADS instead of full-speed hip-fire sniping.
            SHOTGUN_ADS_SPEED
        } else if self.target.is_some() && !self.chasing {
            aim_speed * (STRAFE_SPEED * [0.80, 0.92, 1.][self.tier as usize])
        } else if ahead.sprint {
            SPRINT_SPEED
        } else if ahead.length < 1.2 {
            run_speed * (ahead.length / 1.2).max(0.2)
        } else {
            run_speed
        } * gait.speed_scale;
        self.speed = if target_speed > self.speed {
            (self.speed + ACCEL * gait.dt).min(target_speed)
        } else {
            (self.speed - DECEL * gait.dt).max(target_speed)
        };
    }

    /// Decelerates smoothly along the previous movement direction when stopping from speed (e.g. combat pause).
    fn coast(&mut self, dt: f32, world: &World) {
        let step = self.speed * dt;
        let next = [self.position[0] + self.move_dir[0] * step, self.position[1], self.position[2] + self.move_dir[1] * step];
        let landed = Some(next).filter(|_| self.speed > 0.8 && self.move_dir[0].hypot(self.move_dir[1]) > 0.5)
            .filter(|&next| world.collision.is_none_or(|c| c.obstacle(above(self.position, 0.9), above(next, 0.9)).is_none())
                && !segment_enters_forbidden(world.forbidden_zones, self.position, next, 0.))
            .and_then(|next| match world.navigation {
                Some(navigation) => navigation.snap(next).filter(|at| (at[1] - self.position[1]).abs() < 0.4
                    && flat_length(sub(*at, self.position)) <= step + 0.25),
                None => Some(next),
            })
            .filter(|&next| flat_length(sub(next, self.position)) > 1e-4);
        match landed {
            Some(next) => self.position = next,
            None => self.speed = 0.,
        }
    }

    /// Moves along the path as far as the record allows; true when a mantle or drop starts instead.
    fn follow_path(&mut self, dt: f32, world: &World, from: [f32; 3], sliding: bool) -> bool {
        let mut budget = self.speed * dt;
        if sliding { budget = budget.min((self.slide_limit - self.slide_distance).max(0.)); }
        let mut detours = 0;
        while budget > 0. && let Some(&leg) = self.path.first() {
            let mut detour = false;
            let next = match leg {
                Leg::Walk(next) if detours >= 4 => next,
                Leg::Walk(next) => {
                    let Some(way) = around_covers(world.cover, self.position, next, world.navigation) else {
                        // The way on leads through the payload's body, and this is the side it is reached at.
                        self.path.remove(0);
                        continue;
                    };
                    detour = way != next && !in_cover(world.cover, next, COVER_MARGIN);
                    way
                }
                Leg::Climb(_) if self.blitz_shield => {
                    self.path.clear();
                    break;
                }
                // A ledge reached during this record starts its mantle or drop with the next.
                Leg::Climb(_) | Leg::Drop(_) if self.position != from => break,
                Leg::Climb(ledge) | Leg::Drop(ledge) => {
                    if self.slide_left > 0 { self.break_slide(); }
                    if self.jump_step > 0 { self.land(); }
                    self.path.remove(0);
                    if matches!(leg, Leg::Climb(_)) { self.mantle(ledge) } else { self.drop_down(ledge) }
                    return true;
                }
            };
            let to = sub(next, self.position);
            let flat = flat_length(to);
            let length = if to[1].abs() > 0.5 { flat.hypot(to[1]) } else { flat };
            let arrives = length <= budget;
            let step_end = if arrives { next } else { std::array::from_fn(|axis| self.position[axis] + to[axis] * (budget / length)) };
            // The navigation mesh alone says where a soldier can walk. The baked collision must not veto a step: it
            // keeps every interactive door shut (spawn rooms, garages) and its stairs stand above the mesh, so a bot
            // would plan the same way into them for ever.
            if segment_enters_forbidden(world.forbidden_zones, self.position, step_end, 0.) {
                self.hinder("zone", next);
                self.path.clear();
                self.speed = 0.;
                break;
            }
            self.position = step_end;
            if !arrives { break; }
            budget -= length;
            if detour { detours += 1; } else { self.path.remove(0); }
        }
        false
    }

    /// Advances an active jump's arc.
    fn advance_jump(&mut self) {
        if self.jump_step == 0 {
            self.jump_offset = 0.;
            return;
        }
        if self.jump_step == 2 { self.push_locomotion(JUMP_AIR); }
        if self.jump_step >= JUMP_RECORDS {
            self.land();
            return;
        }
        let t = self.jump_step as f32 / JUMP_RECORDS as f32;
        self.jump_offset = 4. * JUMP_HEIGHT * t * (1. - t);
        self.jump_step += 1;
    }
}

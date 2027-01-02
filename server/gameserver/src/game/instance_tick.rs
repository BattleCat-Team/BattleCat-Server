//! The fixed tick of a world: its members, the match's states and everything that moves by itself.
use super::*;
use super::super::{JoinSelection, match_info::{EliminationNotice, GameModeState}, player::Phase};
use crate::backend::Backend;

/// How far below the feet the ground may be: more than a jump's height.
const FOOTING_REACH: f32 = 2.;
/// Walls are looked for at this height, above steps and what players climb over.
const CHEST: f32 = 1.;

/// Uses up the member's boosters; true when one ran out.
fn use_boosters(member: &mut Member, now: Instant) -> bool {
    let elapsed_ms = member.last_booster_tick.replace(now).map_or(0, |last| now.saturating_duration_since(last).as_millis() as u64);
    let mut expired = false;
    for (left, used) in member.player.boosters.iter_mut().zip(&mut member.booster_used_ms) {
        let elapsed = (*left).min(elapsed_ms);
        *left -= elapsed;
        *used += elapsed;
        expired |= elapsed > 0 && *left == 0;
    }
    expired
}

/// Saves what a player who left a running match earned in it.
fn save_left_match(member: &mut Member, backend: Backend, log: &EventLog) {
    let profile = member.admission.player.profile.clone();
    let xp_delta = (member.player.progression.xp - member.match_start_xp).max(0);
    let weapon_deltas: Vec<(Id, u32)> = member.match_weapon_xp.iter().filter(|&(_, &xp)| xp > 0).map(|(&id, &xp)| (id, xp)).collect();
    let character_deltas = std::mem::take(&mut member.match_character_xp);
    let (playtime_seconds, faction_playtime) = member.playtime();
    let anticheat = anticheat_report(member);
    let stat_deltas = super::super::progression::match_badge_deltas(&member.stats, member.match_badge_stats.iter().chain(member.badges.counts()));
    let stat_bests = member.badges.bests().clone();
    let counted = !stat_deltas.is_empty() || !stat_bests.is_empty();
    if playtime_seconds == 0 && !counted && xp_delta == 0 && weapon_deltas.is_empty() && character_deltas.is_empty() && anticheat.is_none() { return; }
    let stats = &member.stats;
    let career = crate::backend::MatchLeftRequest {
        kills: stats.kills, deaths: stats.deaths, assists: stats.assists, score: stats.score, damage: stats.damage,
        playtime_seconds, faction_playtime, stat_deltas, stat_bests,
    };
    let (log, conn) = (log.clone(), member.conn());
    tokio::spawn(async move {
        if (playtime_seconds > 0 || counted) && let Err(error) = backend.record_leave(&profile, &career).await {
            log.event("progression-save-failed", json!({"conn": conn, "profile": profile, "error": format!("{error:#}")}));
        }
        let _ = backend.grant_xp(&profile, xp_delta).await;
        for (weapon_uid, amount) in weapon_deltas { let _ = backend.grant_weapon_xp(&profile, weapon_uid, amount).await; }
        for (character, amount) in character_deltas { let _ = backend.grant_character_xp(&profile, character, amount).await; }
        if let Some(report) = anticheat
            && let Err(error) = backend.report_anticheat(&profile, &report).await
        {
            log.event("anticheat-report-failed", json!({"conn": conn, "profile": profile, "error": format!("{error:#}")}));
        }
    });
}

pub(super) fn save_booster_usage(member: &mut Member, backend: Option<&Backend>, log: &EventLog) {
    let used = std::mem::take(&mut member.booster_used_ms);
    let (Some(backend), Some(plan)) = (backend.cloned(), member.match_plan()) else { return };
    if used == [0; 2] { return; }
    let profile = member.admission.player.profile.clone();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let participation = format!("{}-{stamp}{:020}", plan.id.to_guid(), member.conn());
    let log = log.clone();
    tokio::spawn(async move {
        if let Err(error) = backend.use_boosters(&profile, &participation, used).await {
            log.event("booster-save-failed", json!({"profile": profile, "error": format!("{error:#}")}));
        }
    });
}

impl Instance {
    /// Advances every member's world state, drops members whose session ended and shows new players.
    pub(super) fn on_tick(&mut self) {
        self.ads_interceptions();
        self.share_abilities();
        self.tick_members();
        self.check_footing();
        // Bots play only with players (unless running headless in the match simulator).
        if !self.instances.headless && self.members.iter().all(|seat| seat.member.brain.is_some()) { self.members.clear(); }
        self.refill_bots(crate::game::time::now());
        self.sync_match_roster(false);
        let now = crate::game::time::now();
        self.capture_zones(now);
        self.hold_points(now);
        self.occupy_hill(now);
        self.collect_bounties(now);
        self.collect_weapon_drops(now);
        self.push_payload(now);
        self.attach_escort_spline();
        self.play_bomb(now);
        self.check_knockout();
        self.trophy(now);
        self.award_medals();
        self.advance_match(now);
        self.open_join_selections(now);
        self.report_joinable(now);
        self.act(self.is_live(now));
        for index in 0..self.members.len() {
            self.show(index);
        }
        self.sense();
        for seat in &mut self.members {
            let frames = seat.member.render_pending();
            if !frames.is_empty() {
                seat.send(("remote-use", frames), &self.log);
            }
        }
        self.share();
        self.announce_joins();
        self.record_tick(now);
    }

    /// Tells everyone about the players who joined in progress and have spawned.
    pub(super) fn announce_joins(&mut self) {
        let joined: Vec<usize> = self.members.iter_mut().map(|seat| &mut seat.member)
            .filter(|member| member.joined_in_progress && member.gameplay.as_ref().is_some_and(|gameplay| gameplay.spawned()))
            .map(|member| { member.joined_in_progress = false; member.conn() }).collect();
        for conn in joined {
            for seat in self.members.iter_mut().filter(|seat| seat.member.brain.is_none()) {
                let Some(agent) = agent_in_view(&seat.member, conn) else { continue; };
                let frames = super::super::events::joined_in_progress(seat.member.build, agent, &seat.member.ids);
                if !frames.is_empty() { seat.send(("joined-in-progress", frames), &self.log); }
            }
        }
    }

    fn tick_members(&mut self) {
        let log = &self.log;
        let is_match = self.match_flow.is_some();
        let in_game = self.match_flow.as_ref().is_some_and(|flow| flow.in_game());
        let tick_ms = self.tick.as_millis() as u64;
        let now = crate::game::time::now();
        let mut left = Vec::new();
        self.members.retain_mut(|seat| {
            let member = &mut seat.member;
            let is_player = member.brain.is_none();
            if !is_player || !seat.outgoing.is_closed() {
                if is_match && is_player && let Some(gameplay) = &member.gameplay
                    && gameplay.player.phase == Phase::Playing && let Some(applied) = gameplay.player.applied
                {
                    *member.faction_playtime_ms.entry(applied.faction).or_insert(0) += tick_ms;
                }
                if !(in_game && member.ready && is_player) {
                    member.last_booster_tick = None;
                } else if use_boosters(member, now) {
                    let frames = super::super::events::booster_status(member.build, member.player.boosters);
                    seat.send(("booster-expired", frames), log);
                }
                let member = &mut seat.member;
                if is_match && is_player { track_challenge_state(member, tick_ms); }
                let clock = member.server_clock();
                let reply = member.tick(clock);
                member.let_leave();
                if reply.is_none_or(|reply| seat.send(reply, log)) { return true; }
            }
            let member = &mut seat.member;
            save_booster_usage(member, self.instances.backend.as_ref(), log);
            if is_match && is_player && !member.match_persisted && let Some(backend) = self.instances.backend.clone() {
                save_left_match(member, backend, log);
            }
            log_conduct(member, log);
            left.push((member.conn(), departure(member)));
            false
        });
        for (conn, departed) in left {
            self.forget(conn, departed);
        }
    }

    /// Notes whether the living players of a running match have ground below them and went through walls.
    /// What only a noclip can do locks their damage.
    fn check_footing(&mut self) {
        let live = self.is_live(crate::game::time::now());
        let opened = self.opened_checkpoints();
        for member in self.members.iter_mut().map(|seat| &mut seat.member).filter(|member| member.brain.is_none()) {
            let clock = member.server_clock();
            let (build, Some(plan)) = (member.build, member.match_plan()) else { continue };
            let conn = member.conn();
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            let at = gameplay.player.position.position;
            let step = gameplay.conduct.step_from(at);
            let footing_due = gameplay.conduct.footing_due(clock);
            if step.is_none() && !footing_due { continue; }
            let collision = (live && gameplay.spawned() && gameplay.player.alive()).then(|| collision::for_map(build, plan.map, opened)).flatten();
            let locked = gameplay.conduct.locked(clock);
            let above = |feet: [f32; 3], height: f32| [feet[0], feet[1] + height, feet[2]];
            if let Some(collision) = &collision && let Some(from) = step && collision.walled(above(from, CHEST), above(at, CHEST)) {
                gameplay.conduct.crossed(at, clock);
            }
            if footing_due {
                if let Some(collision) = &collision && let Some(from) = gameplay.conduct.stride_from(at) {
                    gameplay.conduct.strode(collision.blocked(above(from, CHEST), above(at, CHEST), collision::Query::Shot));
                }
                let grounded = collision.map(|collision| collision.obstacle(above(at, 0.5), above(at, -FOOTING_REACH)).is_some());
                gameplay.conduct.footing(grounded, at, clock);
            }
            if !locked && gameplay.conduct.locked(clock) {
                self.log.event("noclip-lock", json!({"instance": self.id, "conn": conn, "player": member.admission.player.name,
                    "map": plan.map.key, "position": at, "evidence": gameplay.conduct.lock_evidence()}));
            }
        }
    }

    /// Advances the match's flow and plays out the states it enters.
    fn advance_match(&mut self, now: Instant) {
        let loaded = self.members.iter().filter(|seat| seat.member.ready && (self.instances.headless || seat.member.brain.is_none())).count();
        // Only an entered state starts its scene. The flow can also resend a state when its timer changes.
        let mut previous = self.match_flow.as_ref().map(|flow| flow.current(now).state);
        let snapshots = self.match_flow.as_mut().map_or_else(Vec::new, |flow| flow.tick(now, loaded));
        for snapshot in snapshots {
            let entered = previous.replace(snapshot.state) != Some(snapshot.state);
            if entered { self.enter_state(snapshot.state); }
            for seat in self.members.iter_mut().filter(|seat| seat.member.ready) {
                let frames = seat.member.match_state(&snapshot);
                seat.send(frames, &self.log);
            }
            if entered && snapshot.state == GameModeState::InGame { self.announce_second_attack(); }
            // Resend the full match roster when entering pre-match/start states so late joiners see a populated scoreboard
            // during the lineup even if the initial PlayerReady roster arrived before their HUD initialized.
            if entered && matches!(snapshot.state, GameModeState::FactionAndLoadoutSelection | GameModeState::RoundStart
                | GameModeState::PlayerPreparation | GameModeState::InGame) {
                self.sync_match_roster(true);
            }
            // The stage streams in with the presentation state, so the cutscene follows it.
            if entered && snapshot.state == GameModeState::PostGamePlayerPresentation {
                self.send_escort("escort-arrival-end", |escort, member| escort.stop_arrival(member.build, &member.ids));
                self.show_mvp();
            }
        }
    }

    /// What the world does on entering `state`, before the members are told of it.
    fn enter_state(&mut self, state: GameModeState) {
        match state {
            GameModeState::FactionAndLoadoutSelection if self.later_round() => self.start_round(),
            GameModeState::PlayerPreparation => self.open_spawns(false),
            GameModeState::InGame => {
                self.first_blood = false;
                self.send_round_info();
                self.open_spawns(true);
            }
            GameModeState::PostRoundLogic => self.end_round(),
            GameModeState::PostGameVictory => {
                // Nobody uses an ability any more, and clients leave from here on.
                for seat in &mut self.members {
                    let frames = seat.member.leave_world(seat.member.server_clock());
                    if !frames.is_empty() { seat.send(("leave-cleanup", frames), &self.log); }
                }
                self.send_escort("escort-victory-doors", |escort, member| escort.victory_doors(member.build, &member.ids));
                self.prepare_mvp();
            }
            GameModeState::PostGameResults => self.hide_mvp(),
            _ => {}
        }
    }

    fn end_round(&mut self) {
        // Team Elimination's scores are its round wins, which change as each round ends.
        if let Some(flow) = self.match_flow.as_ref().filter(|flow| flow.elimination()) { self.send_scores(flow.scores()); }
        if let Some(escort) = &mut self.escort {
            escort.stop();
            let flow = self.match_flow.as_ref().expect("a match world");
            escort.finish(flow.round(), flow.scores());
            self.send_escort("escort-round-end", |escort, member| {
                let mut frames = escort.spline_speed(member.build, &member.ids);
                frames.extend(escort.play_finish(member.build, &member.ids));
                frames.extend(escort.play_arrival(member.build, &member.ids));
                frames
            });
        }
        self.end_bomb_round();
        self.send_round_info();
        let Some(flow) = &self.match_flow else { return; };
        let (final_round, by_trophy) = (flow.final_round(), flow.won_by_trophy());
        if let Some(draws) = flow.elimination_draw_count() {
            let match_draw = flow.elimination_draw_limit_reached();
            self.notify_elimination(|_| EliminationNotice::DrawCount(draws));
            self.notify_elimination(|_| if match_draw { EliminationNotice::MatchDraw } else { EliminationNotice::RoundEnd });
        }
        if final_round && by_trophy { self.notify_elimination(|_| EliminationNotice::WinFromTrophy); }
        if final_round { self.send_results(); }
    }

    fn open_join_selections(&mut self, now: Instant) {
        let Some(snapshot) = self.match_flow.as_ref().map(|flow| flow.current(now)) else { return; };
        let mut joined = false;
        for seat in self.members.iter_mut().filter(|seat| matches!(seat.member.join_selection, Some(JoinSelection::Opening { .. }))) {
            if let Some(frames) = seat.member.join_match(&snapshot) {
                seat.send(frames, &self.log);
                joined = true;
            }
        }
        if joined { self.sync_match_roster(true); }
    }

    /// Tells the proxy when the match opens to late joiners or closes.
    fn report_joinable(&mut self, now: Instant) {
        if let Some(joinable) = self.match_flow.as_mut().and_then(|flow| flow.poll_late_join_change(now))
            && let Some(proxy) = self.instances.proxy.clone()
            && let Some(plan) = self.members.iter().find_map(|seat| seat.member.match_plan())
        {
            let id = plan.instance();
            tokio::spawn(async move { let _ = proxy.report_match_joinable(&id, joinable).await; });
        }
    }

    /// Runs the bots, devices and effects. A decided round freezes play: bots stop and devices, fires and blasts deal
    /// no more damage. The next round's transition clears what is left.
    fn act(&mut self, live: bool) {
        if !live {
            self.flush_dying_bots();
            self.device_views();
            return;
        }
        self.run_bots();
        self.force_respawns();
        self.kill_volumes();
        self.damage_volumes();
        self.teleport_strikes();
        self.lockout();
        self.device_views();
        self.spiderbots();
        self.drones();
        self.legions();
        self.turrets();
        self.ballistic_weapons();
        self.mine_triggers();
        self.stuck_grenades();
        self.grenade_blasts();
        self.flash_victims();
        self.smoke_clouds();
        self.flames();
        self.area_weapons();
        self.combat_fields();
        self.area_heal();
        self.proximity_heal();
        self.resolve_shock_wires();
        self.shock_wires();
    }
}

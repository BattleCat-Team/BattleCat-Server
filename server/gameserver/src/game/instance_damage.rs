//! What a hit does: the victim's wound, and the shooter's feedback, score, XP and statistics.
use super::*;
use super::super::{abilities::{ChargeEvent, FieldEnd}, badges, damage_feedback, player::Attacker, progression};
use super::super::score_feedback::{Kind, ObjectiveBonus};

struct Wound {
    applied: f32,
    health_lost: i32,
    killed: bool,
    /// The victim had full health, or a status effect, before the hit.
    from_full: bool,
    affected: bool,
    blinded: bool,
    smoked: bool,
    assisters: Vec<(usize, bool)>,
    revealers: Vec<usize>,
    shock_wire_owner: Option<usize>,
    cancelled_ultra: Option<Id>,
    incarnation: u64,
    position: [f32; 3],
}

struct Kill {
    streak: i32,
    score: i32,
    weapon_xp: u32,
    savior: bool,
    objective: Option<ObjectiveBonus>,
    /// Ultra charge for a kill near Bomb!'s objective.
    objective_charge: i32,
    through_cover: bool,
    /// The killer stands on nothing.
    airborne: bool,
    /// Kills of bots earn less.
    xp_factor: f32,
}

fn feedback(member: &mut Member, (source, target): (Id, Id), weapon: Id, hit: &PlayerHit, wound: &Wound, burn: bool) -> Vec<u8> {
    let damage_type = if burn { damage_feedback::DAMAGE_TYPE_BURN } else { damage_feedback::DAMAGE_TYPE_PHYSICAL };
    let feedback = damage_feedback::Hit { source, target, weapon, origin: hit.origin, position: hit.impact, part: hit.part,
        damage: wound.applied, health_lost: wound.health_lost, killed: wound.killed };
    let combat_source = if hit.melee { damage_feedback::COMBAT_SOURCE_MELEE } else if burn { damage_feedback::COMBAT_SOURCE_SKILLSCRIPT }
        else { feedback.combat_source(member.build) };
    feedback.message_with_options(member.build, &mut member.ids, combat_source, damage_type, burn)
}

/// Counts a kill in the killer's statistics; gives its streak, score and weapon XP.
fn count_kill(member: &mut Member, weapon: Id, hit: &PlayerHit, savior: bool, objective: Option<ObjectiveBonus>) -> (i32, i32, u32) {
    let player = &mut member.gameplay.as_mut().expect("a shooter plays").player;
    let streak = if player.alive() {
        player.streak += 1;
        if !hit.melee && (member.build.combat.weapons.contains_key(&weapon) || member.build.projectile_weapons.contains_key(&weapon)) {
            player.count_revved_kills(member.build, 1);
        }
        member.stats.longest_streak = member.stats.longest_streak.max(player.streak);
        player.streak
    } else {
        member.count_stat(progression::BADGE_STAT_POST_MORTAL, 1);
        0
    };
    let wxp = &progression::config().weapon_xp;
    let objective_xp = match objective {
        Some(ObjectiveBonus::Offensive) => { member.stats.offensive_kills += 1; wxp.bonuses.offensive }
        Some(ObjectiveBonus::Defensive) => { member.stats.defensive_kills += 1; wxp.bonuses.defensive }
        Some(ObjectiveBonus::HotShot) => wxp.bonuses.high_value_target,
        // `weaponxp_bonus.juice` has no entry for the detonator's carrier.
        Some(ObjectiveBonus::BombCarrier) | None => 0,
    };
    member.stats.headshot_kills += i32::from(hit.part == TargetPart::Head);
    let objective_score = score_feedback::objective_score(objective);
    let score = Kind::Kill.score(member.build) + score_feedback::streak_bonus(streak)
        + if savior { Kind::Kill.savior().1 } else { 0 } + objective_score;
    member.stats.objective_score += objective_score;
    member.stats.score += score;
    // The streak bonus grows with every kill, as the score's does.
    let weapon_xp = wxp.events.kill + wxp.bonuses.kill_streak * (streak - 1).max(0) as u32
        + if savior { wxp.bonuses.savior } else { 0 } + objective_xp;
    (streak, score, weapon_xp)
}

/// The killer's popup, Ultra charge, XP, challenge statistics and medals.
fn reward_kill(member: &mut Member, target: Id, (weapon, gun): (Id, Id), hit: &PlayerHit, wound: &Wound, kill: &Kill, burn: bool) -> Vec<u8> {
    let (now, headshot) = (member.server_clock(), hit.part == TargetPart::Head);
    let gameplay = member.gameplay.as_mut().expect("a shooter plays");
    let sources = &member.build.event_sources;
    let source = match sources.weapons.get(&weapon) {
        Some(&skill) => skill,
        None if hit.melee => sources.melee_attack,
        None if headshot => sources.headshot_kill,
        None => 0,
    };
    let clock = gameplay.player.snapshot_clock(member.build, now);
    let aiming = gameplay.player.aiming;
    let faction = gameplay.player.applied.map(|applied| applied.faction);
    let camo = now <= member.camo_until || skill_active(&gameplay.player, progression::skill_item::ACTIVE_CAMO, now);
    let eagle_vision = skill_active(&gameplay.player, progression::skill_item::EAGLE_VISION, now);
    let record = score_feedback::Record { target, source, clock, streak: kill.streak, kill_assist: false, savior: kill.savior, objective: kill.objective };
    let mut frames = gameplay.popup.add(member.build, record, now, &member.ids);
    let player = &mut gameplay.player;
    frames.extend(player.abilities.add_charge(member.build, &player.inventory, ChargeEvent::Kill, &member.ids));
    if kill.objective_charge > 0 {
        frames.extend(player.abilities.add_charge(member.build, &player.inventory, ChargeEvent::Objective(kill.objective_charge), &member.ids));
    }
    if kill.streak > 0 {
        frames.extend(score_feedback::pvp_stat_update(member.build, &mut member.ids, score_feedback::KILLS_WITHOUT_DYING, kill.streak as u32));
    }
    frames.extend(member.award_player_xp(scale_xp_i32(kill.score, kill.xp_factor)));
    let firearm_shot = !hit.melee && !burn && crate::content::get().weapon_group(weapon).is_some();
    let range = firearm_shot.then(|| distance(hit.origin, hit.impact));
    for stat in progression::kill_challenge_stats(&progression::Kill { weapon, melee: hit.melee, headshot, range, aiming, streak: kill.streak,
        faction, one_shot: wound.from_full, victim_affected: wound.affected, camo, eagle_vision,
        quick_switch: member.switched_at.is_some_and(|at| now.saturating_sub(at) <= QUICK_SWITCH_MS) }) {
        member.count_stat(stat, 1);
    }
    let mut medal_xp = 0;
    if let Some(range) = range {
        use progression::MedalCondition::*;
        if range >= 30. { member.count_stat(progression::BADGE_STAT_LONG_FLIGHT, 1); }
        if !aiming { member.count_stat(progression::BADGE_STAT_ON_THE_GO, 1); }
        let (xp, medals) = member.award_weapon_medals(weapon, [
            (Hipfire, !aiming), (Pointblank, range <= 5.), (Longshot, range >= 30.),
            (Headshot, headshot && !hit.hard_headed), (Cover, kill.through_cover),
        ]);
        medal_xp = xp;
        frames.extend(medals);
    }
    frames.extend(member.award_weapon_xp(gun, scale_xp_u32(kill.weapon_xp + medal_xp, kill.xp_factor)));
    frames
}

/// The kill as the badges judge it; the killer's streak already counts it.
fn badge_kill(member: &Member, victim: usize, weapon: Id, hit: &PlayerHit, wound: &Wound, kill: &Kill, burn: bool) -> badges::Kill {
    let now = member.server_clock();
    let gameplay = member.gameplay.as_ref().expect("a shooter plays");
    let player = &gameplay.player;
    let content = crate::content::get();
    let firearm = !hit.melee && !burn && content.weapon_group(weapon).is_some();
    let attachments = player.loadout_contents.as_ref().and_then(|loadout| [&loadout.primary, &loadout.secondary].into_iter()
        .find(|fitted| fitted.item_type == weapon).map(|fitted| content.fitted(weapon, &fitted.modifiers)));
    badges::Kill {
        now, weapon, victim, victim_feet: wound.position, feet: player.position.position,
        faction: player.applied.map(|applied| applied.faction),
        ultimate_active: player.abilities.active_ultimate(&player.inventory, now).is_some(),
        melee: hit.melee, burn, alive: player.alive(), health: player.health, part: firearm.then_some(hit.part),
        range: firearm.then(|| distance(hit.origin, hit.impact)), streak: kill.streak.max(0) as u32,
        camo: now <= member.camo_until || skill_active(player, progression::skill_item::ACTIVE_CAMO, now),
        eagle_vision: skill_active(player, progression::skill_item::EAGLE_VISION, now),
        blinded: gameplay.is_blinded(now), airborne: kill.airborne, sliding: player.sliding, through_cover: kill.through_cover,
        smoke: wound.smoked || gameplay.smoked.is_some(), victim_blinded: wound.blinded,
        shocked_by_own_wire: wound.shock_wire_owner == Some(member.conn()),
        hit_by_victim_at: player.attackers.iter().find(|attacker| attacker.conn == victim).map(|attacker| attacker.at),
        attachments, objective: kill.objective,
    }
}

impl Instance {
    fn enemies(&self, index: usize) -> Vec<usize> {
        let team = self.members[index].member.team;
        self.members.iter().filter(|seat| seat.member.team.is_some() && seat.member.team != team).map(|seat| seat.member.conn()).collect()
    }

    /// Whether nothing holds up the living player's feet; false on a map without collision data.
    fn airborne(&self, index: usize) -> bool {
        let member = &self.members[index].member;
        let Some(player) = member.gameplay.as_ref().map(|gameplay| &gameplay.player).filter(|player| player.alive()) else { return false };
        let feet = player.position.position;
        member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, self.opened_checkpoints()))
            .is_some_and(|collision| [[0., 0.], [0.4, 0.], [-0.4, 0.], [0., 0.4], [0., -0.4]].into_iter()
                .all(|[x, z]| collision.obstacle([feet[0] + x, feet[1] + 0.3, feet[2] + z], [feet[0] + x, feet[1] - 0.45, feet[2] + z]).is_none()))
    }

    pub(super) fn damage_player(&mut self, shooter: usize, victim: usize, weapon: Id, hit: PlayerHit) {
        self.damage_player_kind(shooter, victim, weapon, hit, DamageKind::Standard);
    }

    /// Whether `shooter`'s damage is refused because they lately moved as only a noclip can. Log mode only records it.
    fn noclip_refuses(&mut self, shooter: usize, victim: usize) -> bool {
        let blocked = self.instances.noclip_lock == HitChecks::Block;
        let victim = self.members[victim].member.conn();
        let member = &mut self.members[shooter].member;
        let (conn, clock) = (member.conn(), member.server_clock());
        let Some(gameplay) = member.gameplay.as_mut().filter(|gameplay| gameplay.conduct.locked(clock)) else { return false };
        *gameplay.rejected_hits.entry("noclip").or_default() += 1;
        self.log.event("noclip-damage", json!({"instance": self.id, "shooter": conn, "victim": victim, "blocked": blocked}));
        blocked
    }

    pub(super) fn damage_player_kind(&mut self, shooter: usize, victim: usize, weapon: Id, hit: PlayerHit, kind: DamageKind) {
        if shooter != victim && self.noclip_refuses(shooter, victim) { return; }
        let burn = matches!(kind, DamageKind::Burn { .. });
        let wound = self.wound(shooter, victim, weapon, &hit, burn);
        // Shotguns and sniper rifles hit heads for other reasons than good aim.
        let aimed = !burn && !hit.melee && matches!(crate::content::get().weapon_group(weapon), Some(crate::content::WeaponGroup::AssaultRifle
            | crate::content::WeaponGroup::SubMachinegun | crate::content::WeaponGroup::LightMachinegun | crate::content::WeaponGroup::Pistol));
        self.record_damage(shooter, victim, &super::super::recording::Damage { weapon, part: hit.part as u8, killed: wound.killed, burn, melee: hit.melee, aimed,
            amount: wound.applied, rewind: hit.rewind, origin: hit.origin, impact: hit.impact, victim_feet: wound.position });
        if shooter == victim {
            // A soldier's own blast gives neither kill credit nor a hit marker.
            if wound.killed { self.after_kill(shooter, victim, weapon, &hit, kind, wound, None); }
            return;
        }
        let (shooter_conn, victim_conn) = (self.members[shooter].member.conn(), self.members[victim].member.conn());
        let enemies: Vec<usize> = if wound.killed { self.enemies(shooter) } else { Vec::new() };
        let bot = self.members[victim].member.brain.is_some();
        let kill = wound.killed.then(|| self.kill(shooter, victim, &hit, wound.position, burn));
        let member = &mut self.members[shooter].member;
        member.stats.damage += wound.health_lost;
        if aimed {
            member.gameplay.as_mut().expect("a shooter plays").conduct.hit(hit.part == TargetPart::Head);
        }
        for (stat, amount) in progression::damage_challenge_stats(weapon, hit.melee, wound.affected, wound.health_lost.max(0) as u32) {
            member.count_stat(stat, amount);
        }
        if let Some(gameplay) = &member.gameplay {
            let (now, player) = (member.server_clock(), &gameplay.player);
            let ultimate = player.abilities.active_ultimate(&player.inventory, now).is_some();
            member.badges.damaged(player.applied.map(|applied| applied.faction), weapon, ultimate, wound.health_lost.max(0) as u32);
        }
        let kill = kill.map(|kill| {
            member.stats.kills += 1;
            member.stats.player_kills += i32::from(!bot);
            member.stats.savior_kills += i32::from(kill.savior);
            let (streak, score, weapon_xp) = count_kill(member, weapon, &hit, kill.savior, kill.objective);
            Kill { streak, score, weapon_xp, ..kill }
        });
        let Some(Some(remote)) = member.remotes.get(&victim_conn) else { return; };
        let target = remote.entity;
        let mut frames = feedback(member, (LOCAL_PLAYER, target), weapon, &hit, &wound, burn);
        if let Some(kill) = &kill {
            let judged = badge_kill(member, victim_conn, weapon, &hit, &wound, kill, burn);
            member.badges.kill(&judged, &enemies);
        }
        // Incendiary rounds burn under their own ID; the gun that fired them earns the kill's weapon XP.
        let gun = match kind {
            DamageKind::Burn { death_weapon } if crate::content::get().weapon_group(death_weapon).is_some() => death_weapon,
            _ => weapon,
        };
        if let Some(kill) = &kill { frames.extend(reward_kill(member, target, (weapon, gun), &hit, &wound, kill, burn)); }
        self.members[shooter].send(("player-hit", frames), &self.log);
        self.log.event("player-damaged", json!({"instance": self.id, "shooter": shooter_conn, "victim": victim_conn,
            "part": format!("{:?}", hit.part), "damage": wound.applied, "killed": wound.killed, "rewind": hit.rewind,
            "weapon": weapon.to_guid(), "burn": burn, "origin": hit.origin, "impact": hit.impact, "victimFeet": wound.position,
            "rtt": self.members[shooter].member.latency.rtt(),
            "jitter": self.members[shooter].member.gameplay.as_ref().expect("a shooter plays").player.arrivals.jitter()}));
        if wound.killed { self.after_kill(shooter, victim, weapon, &hit, kind, wound, Some(target)); }
    }

    /// Damages the victim and shows it to them.
    fn wound(&mut self, shooter: usize, victim: usize, weapon: Id, hit: &PlayerHit, burn: bool) -> Wound {
        let own = shooter == victim;
        let shooter_conn = self.members[shooter].member.conn();
        let member = &mut self.members[victim].member;
        let now = member.server_clock();
        let gameplay = member.gameplay.as_mut().expect("a victim plays");
        let affected = status_affected(gameplay, now);
        let (blinded, smoked) = (gameplay.is_blinded(now), gameplay.smoked.is_some());
        let shock_wire_owner = gameplay.player.abilities.shock_victim.filter(|shock| shock.shocked).map(|shock| shock.owner);
        let player = &mut gameplay.player;
        let from_full = player.at_full_health(member.build);
        let revealers = player.revealed_by.iter().map(|&(_, conn)| conn).collect();
        let (applied, health_lost) = player.take_damage(member.build, hit.amount, now);
        let killed = !player.alive();
        match player.attackers.iter_mut().find(|attacker| attacker.conn == shooter_conn) {
            _ if own => {}
            Some(attacker) => { attacker.damage += health_lost; attacker.at = now; }
            None => player.attackers.push(Attacker { conn: shooter_conn, damage: health_lost, at: now }),
        }
        let assisters = if killed { assisters(&std::mem::take(&mut player.attackers), shooter_conn, now) } else { Vec::new() };
        if !own && !killed && let Some(brain) = member.brain.as_mut() {
            if applied > 0. { brain.damaged(now); }
            // As a player's camera: the shooter's weapon scales the shake by range (melee and weapons without
            // data at full), and the victim's own weapon picks the shake.
            let combat = &member.build.combat;
            let amplitude = combat.weapons.get(&weapon).filter(|_| !hit.melee)
                .map_or(1., |shooter| shooter.flinch_amplitude(distance(hit.origin, player.position.position)));
            let held = player.inventory.held_weapon().and_then(|held| combat.weapons.get(&held.item_type));
            if let Some(shake) = held.and_then(|held| held.flinch?.shake).or(combat.damaged_shake) {
                brain.flinch(now, amplitude, shake);
            }
        }
        member.stats.damage_received += health_lost;
        member.stats.deaths += i32::from(killed);
        // On lethal damage `report_death` sends the victim `KillSync` (mask 0x14: death-info group + health 0)
        // so the victim's client transitions to 0 health with the death-info group and fires `AgentKilledListener`
        // (needed by client passives such as Highwaymen's Revved Reload to reset their HUD meter on death).
        let mut frames = if killed { Vec::new() } else { player.health_snapshot(member.build, &member.ids, now) };
        frames.extend(player.abilities.end_status(member.build, &member.ids, now));
        let cancelled_ultra = (killed && !own).then(|| player.abilities.active_ultimate(&player.inventory, now)).flatten();
        if killed {
            player.revved_kills = 0;
            frames.extend(player.abilities.stop_flash_shield(member.build, &mut player.inventory, &member.ids, now));
            frames.extend(player.abilities.finish_ability_field(member.build, &mut player.inventory, &member.ids, now, FieldEnd::Heard));
            frames.extend(player.abilities.clear_mines(member.build, &member.ids));
            frames.extend(score_feedback::pvp_stat_update(member.build, &mut member.ids, score_feedback::KILLS_WITHOUT_DYING, 0));
        }
        let wound = Wound { applied, health_lost, killed, from_full, affected, blinded, smoked, assisters, revealers, shock_wire_owner, cancelled_ultra,
            incarnation: player.incarnation, position: player.position.position };
        if let Some(Some(remote)) = member.remotes.get(&shooter_conn) {
            let source = remote.entity;
            frames.extend(feedback(member, (source, LOCAL_PLAYER), weapon, hit, &wound, burn));
        }
        self.members[victim].send(("player-damage", frames), &self.log);
        wound
    }

    /// What a kill of a victim at `position` earns apart from its streak and score.
    fn kill(&mut self, shooter: usize, victim: usize, hit: &PlayerHit, position: [f32; 3], burn: bool) -> Kill {
        let victim_conn = self.members[victim].member.conn();
        let savior = self.saved_teammate(shooter, victim_conn);
        let objective = self.kill_objective(shooter, victim_conn, position);
        let objective_charge = objective.map_or(0, |_| self.bomb_kill_charge());
        let through_cover = !hit.melee && !burn && self.through_cover(shooter, hit.origin, hit.impact);
        self.count_kill_medals(shooter);
        let airborne = self.airborne(shooter);
        let xp_factor = if self.members[victim].member.brain.is_some() { self.instances.bot_xp_multiplier } else { 1.0 };
        Kill { streak: 0, score: 0, weapon_xp: 0, savior, objective, objective_charge, through_cover, airborne, xp_factor }
    }

    /// The objective bonus of killing `victim`, who fell at `position`.
    fn kill_objective(&self, shooter: usize, victim: usize, position: [f32; 3]) -> Option<ObjectiveBonus> {
        let member = &self.members[shooter].member;
        let killer = member.team.zip(member.gameplay.as_ref().map(|gameplay| gameplay.player.position.position));
        killer.and_then(|(team, feet)| self.domination.as_ref().and_then(|domination| domination.kill_bonus(team, feet, position))
                .or_else(|| self.occupy.as_ref()?.kill_bonus(team, feet, position)))
            .or_else(|| self.hot_shot.as_ref()?.hot_shot().filter(|&(conn, _)| conn == victim).map(|_| ObjectiveBonus::HotShot))
            .or_else(|| killer.and_then(|(team, feet)| self.bomb_kill_bonus(victim, team, feet, position)))
    }

    /// Credits everyone else involved in a death and reports it; `target` is the killer's ID for the victim.
    fn after_kill(&mut self, shooter: usize, victim: usize, weapon: Id, hit: &PlayerHit, kind: DamageKind, wound: Wound, target: Option<Id>) {
        let (shooter_conn, victim_conn) = (self.members[shooter].member.conn(), self.members[victim].member.conn());
        let killer = (shooter != victim).then_some(shooter_conn);
        if let Some(ultra) = wound.cancelled_ultra {
            self.credit_score_event(shooter, Kind::UltimateCancelled, None, target, Some(ultra), "ultimate-cancelled");
        }
        for (conn, kill_assist) in wound.assisters { self.credit_assist(conn, victim_conn, kill_assist); }
        self.members[victim].member.badges.died(killer.map(|killer| (killer, weapon)));
        if killer.is_some() {
            if let Some(owner) = wound.shock_wire_owner.or_else(|| progression::is_skill(weapon, progression::skill_item::SHOCK_WIRE).then_some(shooter_conn))
                .and_then(|owner| self.index_of(owner)) { self.members[owner].member.badges.shock_wire_kill(); }
            self.count_kill_support_skill_stats(shooter_conn, &wound.revealers, wound.shock_wire_owner);
            self.score_kill(shooter);
        }
        self.sync_match_roster(true);
        self.report_death(shooter, victim, weapon, hit, kind, wound.incarnation, wound.position);
        self.drop_bounties(victim_conn, self.members[victim].member.team, killer, wound.position);
    }
}

//! What a member's input does to the world: joins, client events, backend choices and admin commands.
use super::*;

/// An input batch to pass on: the sender's checkpoint before it, and the origin its positions count from.
struct Relayed {
    previous: Option<input::Checkpoint>,
    body: Vec<u8>,
    origin: [f32; 3],
    correcting: bool,
}

impl Instance {
    pub(super) fn handle(&mut self, input: Input) {
        let conn = match input {
            Input::Lobby { conn, .. } | Input::Client { conn, .. } | Input::Choice { conn, .. } | Input::Admin { conn, .. }
                | Input::Depart { conn } | Input::Leave { conn, .. } | Input::RecoverMenu { conn } => conn,
            Input::Join { member, outgoing, answer } => {
                let conn = member.conn();
                let result = self.join(*member, outgoing);
                self.status.lock().expect("instance status").joining.retain(|joining| *joining != conn);
                let _ = answer.send(result);
                return;
            }
        };
        let Some(index) = self.index_of(conn) else {
            if let Input::Admin { answer, .. } = input {
                let _ = answer.send(Err(anyhow::anyhow!("the player left the world")));
            }
            return;
        };
        if let Input::Admin { command, .. } = &input {
            use admin::Command::*;
            let of_match = self.match_flow.is_some()
                && matches!(command, TimeLeft(_) | FastMatch | Score(..) | BotAmmo(_) | Bots(_) | BotControl { .. });
            if of_match || matches!(command, Team(_) | TeamSync) {
                let Input::Admin { command, answer, .. } = input else { unreachable!() };
                let _ = answer.send(if of_match { self.match_command(command) } else { self.team_command(index, command) });
                return;
            }
            if matches!(command, Spawn(None)) { self.choose_respawn(index); }
        }
        if let Input::Client { event, .. } = &input && self.world_event(index, event) { return; }
        let waiting = self.members[index].member.gameplay.as_ref().is_some_and(|gameplay| !gameplay.placed());
        if waiting { self.set_objective_spawn(index); }
        let member = &mut self.members[index].member;
        let was_ready = member.ready;
        let mut relayed = None;
        let mut reply = match input {
            Input::Lobby { snapshot, .. } => {
                member.lobby.update(snapshot);
                member.ready.then(|| ("lobby-update", member.lobby.frames(member.build, &mut member.ids, &member.playlists)))
            }
            Input::Client { event, .. } => {
                let reply;
                (reply, relayed) = self.client_event(index, event);
                reply
            }
            Input::Choice { choice, .. } => Some(member.confirm(choice)),
            Input::Depart { .. } => crate::game::events::change_server(member.build, &member.ids).filter(|_| member.ready)
                .map(|frames| ("change-server", frames)),
            Input::Leave { cleaned, .. } => {
                let frames = member.leave_world(member.server_clock());
                member.leaving = Some(cleaned);
                (!frames.is_empty()).then_some(("leave-cleanup", frames))
            }
            Input::RecoverMenu { .. } => crate::game::events::change_server(member.build, &member.ids).filter(|_| !member.ready)
                .map(|frames| ("change-server", frames)),
            Input::Admin { command, answer, .. } => {
                let (result, frames) = match member.admin(&command, member.server_clock()) {
                    Ok((value, frames)) => (Ok(value), frames),
                    Err(error) => (Err(error), Vec::new()),
                };
                let _ = answer.send(result);
                (!frames.is_empty()).then_some(("admin", frames))
            }
            Input::Join { .. } => unreachable!("joins are handled above"),
        };
        let entered = !was_ready && self.members[index].member.ready;
        if entered {
            let mut frames = self.enter_match(index);
            frames.extend(self.show_world(index));
            if let Some((_, reply)) = &mut reply { reply.extend(frames); } else { reply = Some(("lobby-update", frames)); }
        }
        if let Some(reply) = reply && !self.members[index].send(reply, &self.log) {
            let mut left = self.members.remove(index);
            log_conduct(&mut left.member, &self.log);
            self.forget(left.member.conn(), departure(&left.member));
            return;
        }
        self.members[index].member.let_leave();
        if let Some(batch) = relayed { self.relay(index, batch.previous, &batch.body, batch.origin, batch.correcting); }
        self.resolve_actions(index);
        self.resolve_member_shock_wires(index);
        self.show(index);
        if entered { self.sync_teams(); self.sync_match_roster(false); }
    }

    fn join(&mut self, mut member: Member, outgoing: Sender<Outgoing>) -> anyhow::Result<Vec<u8>> {
        ensure!(!self.match_flow.as_ref().is_some_and(|flow| flow.in_post_game()), "the match has already ended");
        let plan = member.match_plan();
        member.team = plan.map(|plan| plan.team).or_else(|| (member.world.kind != WorldKind::Menu)
            .then(|| team::for_join(self.members.iter().map(|seat| seat.member.team))));
        self.prepare_join(&mut member);
        let bootstrap = member.bootstrap();
        if bootstrap.is_ok() {
            let (conn, team, is_human) = (member.conn(), member.team, member.brain.is_none());
            self.log.event("instance-joined", json!({"instance": self.id, "conn": conn, "team": team}));
            self.members.push(Seat { member, outgoing, slot: self.next_slot });
            self.next_slot += 1;
            if is_human && let Some(plan) = plan {
                self.replace_bot_for_late_join(conn, team, plan.capacity);
                self.balance_bots();
            }
        }
        self.publish_members();
        bootstrap
    }

    /// What WorldInfo tells a player who joins a running match: where they will spawn, so that the client loads that
    /// place first, and that the client's own flow for joining in progress applies. Modes with one life keep the
    /// player out until the next round's selection instead.
    pub(super) fn prepare_join(&self, member: &mut Member) {
        use super::super::match_info::GameModeState::*;
        let Some(flow) = self.match_flow.as_ref().filter(|flow| !flow.elimination()) else { return; };
        let state = flow.current(crate::game::time::now()).state;
        if member.brain.is_some() || !matches!(state, RoundStart | PlayerPreparation | InGame | PostRoundLogic | RoundEnd) { return; }
        if let Some(spawn) = self.objective_spawn(member) { member.gameplay.as_mut().expect("a match member plays").spawn = spawn; }
        if member.build.events.join_in_progress.is_some() { member.join_selection = Some(super::super::JoinSelection::Native); }
    }

    /// Handles a client event that concerns more than its own player; false leaves it to the member.
    fn world_event(&mut self, index: usize, event: &ClientEvent) -> bool {
        let events = &self.members[index].member.build.events;
        let (opcode, body) = (event.message.opcode, &event.message.body);
        if opcode == events.exit_afterlife {
            self.choose_respawn(index);
            return false;
        }
        if Some(opcode) == events.melee_push {
            self.melee(index, body);
        } else if Some(opcode) == events.kill_reaction {
            self.share_reaction(index, body);
        } else if opcode == events.mvp_emoji_vote {
            self.share_mvp_emoji(index, body);
        } else if Some(opcode) == events.weapon_pickup {
            self.swap_weapon(index, body);
        } else if self.bomb.is_some() && Some(opcode) == events.interaction {
            self.bomb_interaction(index, body);
        } else if Some(opcode) == events.spectator_target {
            self.spectate(index, body);
        } else if Some(opcode) == events.spectator_view {
            self.spectate_view(index, body);
        } else if Some(opcode) == events.spectator_camera {
            self.share_spectator_camera(index, body);
        } else {
            return false;
        }
        true
    }

    fn client_event(&mut self, index: usize, event: ClientEvent) -> (Option<Reply>, Option<Relayed>) {
        let member = &mut self.members[index].member;
        let conn = member.conn();
        let is_input = event.message.opcode == member.build.events.input_batch;
        // Other members see this player through the input that follows their checkpoint.
        // Human records are measured from the origin before any correction this batch acknowledges,
        // whereas bots already rebase their generated batch onto `position_correction` in `Member::think`.
        let relayed = (is_input && member.relayed.is_some()).then(|| {
            let correction = member.gameplay.as_ref().and_then(|gameplay| gameplay.player.position_correction);
            let origin = correction.filter(|_| member.brain.is_some()).map_or_else(|| member.input_origin(), |spawn| spawn.position);
            Relayed { previous: member.input_checkpoint(), body: event.message.body.clone(), origin, correcting: correction.is_some() }
        });
        let now = member.server_clock();
        let reply = member.handle(&event, now);
        if is_input && self.instances.netcode_debug && member.brain.is_none() && member.world.kind != WorldKind::Menu {
            let seq = member.input_checkpoint().map(|checkpoint| checkpoint.sequence);
            if let Some((gap_ms, seq_gap)) = member.netcode.observe_input(now, seq) {
                let jitter = member.gameplay.as_ref().map_or(0, |gameplay| gameplay.player.arrivals.jitter());
                self.log.event("netcode-relay-spike", json!({
                    "instance": self.id, "conn": conn, "name": member.admission.player.name,
                    "rttMs": member.latency.rtt(), "jitterMs": jitter, "gapMs": gap_ms, "seqGap": seq_gap, "seq": seq,
                }));
            }
        }
        if !relayed.as_ref().is_some_and(|batch| batch.previous == member.input_checkpoint()) { return (reply, relayed); }
        // Datagrams overtook this batch while it was sent again: its movement is outdated, its actions are not.
        if event.stream_type == crate::netcode::PACKET_INPUT {
            match input::late_actions(member.build, &event.message.body, LOCAL_PLAYER) {
                Ok(actions) => member.late_actions.extend(actions),
                Err(error) => self.log.event("remote-input-unsupported", json!({"conn": conn, "error": format!("{error:#}")})),
            }
        }
        (reply, None)
    }

    /// Moves the member's spawn to where their side of Escort or Zone Control now starts.
    fn set_objective_spawn(&mut self, index: usize) {
        let Some(spawn) = self.objective_spawn(&self.members[index].member) else { return; };
        self.members[index].member.gameplay.as_mut().expect("a match member plays").spawn = spawn;
    }

    fn objective_spawn(&self, member: &Member) -> Option<crate::content::Spawn> {
        let (plan, team) = (member.match_plan()?, member.team?);
        if let Some(escort) = &self.escort {
            Some(escort_spawn(escort, plan, team))
        } else {
            self.zone_control.as_ref().and_then(|zones| plan.respawns.get(zones.respawn_sector(team)))
                .filter(|spawns| !spawns.is_empty()).map(|spawns| spawns[plan.slot % spawns.len()])
        }
    }

    /// The match's state for a member who just entered it.
    fn enter_match(&mut self, index: usize) -> Vec<u8> {
        use super::super::match_info::GameModeState::*;
        let Some(flow) = &self.match_flow else { return Vec::new(); };
        let snapshot = flow.current(crate::game::time::now());
        if flow.elimination() {
            let member = &mut self.members[index].member;
            let plan = member.match_plan().expect("a match member has a plan");
            let wait = matches!(snapshot.state, InGame | PostRoundLogic | RoundEnd | PostGamePreVictory
                | PostGameVictory | PostGamePlayerPresentation | PostGameResults | PostGameCleanUp);
            let spawn = plan.round_spawn(member.team == Some(flow.attacker()), plan.slot);
            member.gameplay.as_mut().expect("a match member plays").elimination_spawn(spawn, wait);
        }
        self.set_objective_spawn(index);
        let (member, flow) = (&mut self.members[index].member, self.match_flow.as_ref().expect("a match"));
        let selects = matches!(snapshot.state, RoundStart | PlayerPreparation | InGame) && !flow.elimination()
            && member.brain.is_none() && member.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.loadout.is_none());
        let state = if selects { member.select_to_join(&snapshot) } else { member.match_state(&snapshot).1 };
        let mut frames = flow.round_info(member.build);
        // Before the state that has the announcer speak.
        frames.extend(member.gameplay.as_mut().expect("a match member plays").player.first_announcer(member.build, &mut member.ids));
        // Before the state that opens the selection.
        if let Some(rules) = flow.round_rules() { frames.extend(member.enter_round(rules, member.team == Some(flow.attacker()))); }
        frames.extend(state);
        if (self.zone_control.is_some() || self.domination.is_some() || self.occupy.is_some() || self.hot_shot.is_some()
            || self.escort.is_some() || flow.elimination()) && flow.scores() != [0, 0] {
            frames.extend(super::super::match_info::team_scores(member.build, flow.scores()));
        }
        frames
    }

    /// What already stands in the world a member just entered.
    fn show_world(&mut self, index: usize) -> Vec<u8> {
        use super::super::{events::announce, trophy, zone_control};
        let now = crate::game::time::now();
        let member = &mut self.members[index].member;
        let build = member.build;
        let mut frames = Vec::new();
        // Roles before any door: the spawn barriers compare the local player's role with their own.
        if let Some(zones) = &self.zone_control {
            frames.extend(announce(build, &mut member.ids, &zones.ids()));
            frames.extend(zones.roles(build));
            frames.extend(zones.barriers(build, &member.ids));
            frames.extend(zones.doors(build, &member.ids));
            // Publishing points during WaitingForPlayers can leave the first client's HUD without volume listeners.
            // The player-preparation transition publishes the initial points to everyone already in the world.
            if zones.preparation_started() { frames.extend(zones.points(build, &member.ids)); }
        }
        if let Some(escort) = &self.escort {
            frames.extend(announce(build, &mut member.ids, &escort.ids()));
            frames.extend(zone_control::roles(build, escort.attacker()));
            frames.extend(escort.barriers(build, &member.ids));
            frames.extend(escort.doors(build, &member.ids));
            if escort.preparation_started() {
                frames.extend(Self::show_escort_payload(escort, member));
                frames.extend(escort.tracked(build, &member.ids, |conn| agent_in_view(member, conn)));
            }
            if let Some(flow) = self.match_flow.as_ref().filter(|flow| flow.round() > 0 && flow.in_game())
                && let Some(total) = flow.time_to_beat() {
                let remaining = total.saturating_sub(flow.current(now).elapsed);
                frames.extend(super::super::escort::best_time(build, &member.ids, total, remaining));
            }
        }
        if let Some(points) = self.domination.as_ref().filter(|points| points.published()) {
            frames.extend(announce(build, &mut member.ids, &points.ids()));
            frames.extend(points.points(build, &member.ids));
        }
        if let Some(hot_shot) = &self.hot_shot {
            let seconds_left = self.match_flow.as_ref().map_or(0, |flow| flow.seconds_left(now));
            frames.extend(hot_shot.show(build, hot_shot.bounties(), seconds_left, &mut member.ids));
            if let Some(power_ups) = &hot_shot.power_ups { frames.extend(power_ups.show(build, &power_ups.lying(), &mut member.ids)); }
            frames.extend(hot_shot.tracked(build, &member.ids, |conn| agent_in_view(member, conn)));
        }
        if let Some(play) = &self.bomb { frames.extend(Self::bomb_for_newcomer(play, member)); }
        if let Some(occupy) = self.occupy.as_ref().filter(|occupy| occupy.published()) {
            frames.extend(announce(build, &mut member.ids, &occupy.ids()));
            frames.extend(occupy.points(build, &member.ids));
            if occupy.active() { frames.extend(occupy.secondary_timer(build)); }
        }
        if let Some(flow) = &self.match_flow && let Some((position, _)) = flow.trophy_out() {
            frames.extend(announce(build, &mut member.ids, &trophy::ids(flow.round())));
            frames.extend(trophy::spawn(build, position, &member.ids));
            frames.extend(trophy::dynamic_prop(build, true, flow.seconds_left(now), &member.ids));
        }
        if build.events.weapon_pickup.is_some() {
            for loot in self.weapon_drops.visible(now) { frames.extend(loot.show(build, &mut member.ids)); }
        }
        if member.world.kind == WorldKind::Menu { frames.extend(member.lobby.frames(build, &mut member.ids, &member.playlists)); }
        frames
    }

    /// Resolves what the member's input did to others: dropped weapons, shots, hijacks and teleports.
    fn resolve_actions(&mut self, index: usize) {
        let member = &mut self.members[index].member;
        let (conn, swappable) = (member.conn(), member.build.events.weapon_pickup.is_some());
        let Some(gameplay) = member.gameplay.as_mut() else { return; };
        if let Some(thrown) = gameplay.take_weapon_drop() {
            self.log.event("weapon-dropped", json!({"instance": self.id, "conn": conn, "position": thrown.position}));
            self.weapon_drops.add(thrown, crate::game::time::now(), swappable);
        }
        let (late, shots): (Vec<_>, Vec<_>) = gameplay.take_shots().into_iter().partition(|shot| shot.late.is_some());
        for shot in late { self.damage_players(index, &shot); }
        if !shots.is_empty() { self.hear_shots(index, &shots); }
        for shot in shots {
            self.damage_deployments(index, &shot);
            self.damage_field_objects(index, &shot);
            self.damage_skill_objects(index, &shot);
            self.shoot_mines(index, &shot);
            self.damage_players(index, &shot);
        }
        let hijacks = self.members[index].member.gameplay.as_mut().map(|gameplay| gameplay.take_hijacks()).unwrap_or_default();
        for (targets, hijack) in hijacks { self.hijack(index, &targets, &hijack); }
        let teleports = self.members[index].member.gameplay.as_mut().map(|gameplay| gameplay.take_teleports()).unwrap_or_default();
        for (targets, teleport) in teleports { self.teleport(index, &targets, teleport); }
    }
}

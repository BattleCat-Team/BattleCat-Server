//! Watching teammates while out for the round.
use super::*;
use super::super::spectating::{self, Request, Watch};

impl Member {
    /// Plays the round: teammates who are out may watch this player.
    pub(super) fn spectatable(&self) -> bool {
        self.ready && self.gameplay.as_ref().is_some_and(|gameplay| !gameplay.dead() && !gameplay.waiting_for_round())
    }

    /// Out until the next round in a mode with one life.
    fn out_for_the_round(&self) -> bool {
        self.ready && self.brain.is_none() && self.match_plan().is_some_and(|plan| plan.rules.one_life())
            && self.gameplay.as_ref().is_some_and(|gameplay| gameplay.dead() || gameplay.waiting_for_round())
    }
}

impl Instance {
    /// The teammate `target` names in the view of the member at `index`, if they can be watched.
    fn spectator_target(&self, index: usize, target: Id) -> Option<usize> {
        let spectator = &self.members[index].member;
        if !spectator.out_for_the_round() { return None; }
        self.members.iter().map(|seat| &seat.member).find(|member| member.conn() != spectator.conn()
            && member.team.is_some() && member.team == spectator.team && member.spectatable()
            && agent_in_view(spectator, member.conn()) == Some(target)).map(Member::conn)
    }

    /// Whether the member at `index` has a teammate to watch.
    fn has_teammate_to_watch(&self, index: usize) -> bool {
        let spectator = &self.members[index].member;
        self.members.iter().map(|seat| &seat.member).any(|member| member.conn() != spectator.conn()
            && member.team.is_some() && member.team == spectator.team && member.spectatable())
    }

    /// The planted bomb, which the member at `index` may watch once no teammate is left.
    fn watchable_bomb(&self, index: usize) -> Option<Id> {
        let bomb = self.bomb.as_ref()?.bomb.watchable()?;
        (self.members[index].member.out_for_the_round() && !self.has_teammate_to_watch(index)).then_some(bomb)
    }

    /// A player who is out asks to watch a teammate or the planted bomb.
    pub(super) fn spectate(&mut self, index: usize, body: &[u8]) {
        let Ok(request) = Request::read(body) else { return };
        // The client says anew whether it looks through the next target's eyes.
        let target = self.spectator_target(index, request.target).map(|conn| Watch::Teammate { conn, through_eyes: false })
            .or_else(|| (self.watchable_bomb(index) == Some(request.target)).then_some(Watch::Bomb));
        let seat = &mut self.members[index];
        let member = &mut seat.member;
        member.spectating = target;
        self.log.event("spectating", json!({"instance": self.id, "conn": member.conn(), "target": target.map(|watch| match watch {
            Watch::Teammate { conn, .. } => json!(conn),
            Watch::Bomb => json!("bomb"),
        })}));
        let answer = if target.is_some() { request.confirm(member.build, &member.ids) } else { request.refuse(member.build, &member.ids) };
        seat.send(("spectator-target", answer), &self.log);
        self.stream_cameras();
    }

    /// A spectator enters or leaves their target's eyes.
    pub(super) fn spectate_view(&mut self, index: usize, body: &[u8]) {
        let Ok((target, through_eyes)) = spectating::read_view(body) else { return };
        let member = &mut self.members[index].member;
        let Some(conn) = member.remotes.iter().find_map(|(&conn, remote)| remote.as_ref().filter(|remote| remote.entity == target).map(|_| conn)) else { return };
        if !matches!(member.spectating, Some(Watch::Teammate { conn: watched, .. }) if watched == conn) { return; }
        member.spectating = Some(Watch::Teammate { conn, through_eyes });
        self.stream_cameras();
    }

    /// Passes a watched player's camera to those who look through their eyes.
    pub(super) fn share_spectator_camera(&mut self, index: usize, body: &[u8]) {
        let sender = &self.members[index].member;
        if !sender.watched { return; }
        let watched = Some(sender.conn());
        for seat in self.members.iter().filter(|seat| seat.member.spectating.and_then(Watch::through_eyes_of) == watched) {
            let Some(frames) = spectating::camera(seat.member.build, body) else { return };
            seat.send(("spectator-camera", frames), &self.log);
        }
    }

    /// Ends the watching of players who play again, and moves on those whose target died or left.
    pub(super) fn sync_spectators(&mut self) {
        for index in 0..self.members.len() {
            let member = &self.members[index].member;
            let Some(watch) = member.spectating else { continue };
            let watching = member.out_for_the_round();
            let in_sight = match watch {
                Watch::Teammate { conn, .. } => self.members.iter().any(|seat| seat.member.conn() == conn
                    && seat.member.team == member.team && seat.member.spectatable()),
                Watch::Bomb => self.watchable_bomb(index).is_some(),
            };
            if watching && in_sight { continue; }
            let seat = &mut self.members[index];
            seat.member.spectating = None;
            if watching { seat.send(("next-spectator-target", spectating::next(seat.member.build)), &self.log); }
        }
        self.stream_cameras();
    }

    /// Has the clients stream their camera whose eyes a spectator looks through, and only those.
    fn stream_cameras(&mut self) {
        let wanted: std::collections::HashSet<usize> = self.members.iter().filter_map(|seat| seat.member.spectating?.through_eyes_of()).collect();
        for seat in &mut self.members {
            let member = &mut seat.member;
            let watched = member.brain.is_none() && wanted.contains(&member.conn());
            if member.watched == watched { continue; }
            member.watched = watched;
            let frames = spectating::stream_camera(member.build, LOCAL_PLAYER, watched, &member.ids);
            seat.send(("stream-camera", frames), &self.log);
        }
    }
}

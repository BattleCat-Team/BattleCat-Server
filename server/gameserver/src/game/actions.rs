//! Input actions carried inside input records; codec-specific bases and payloads.

use anyhow::ensure;

use crate::build::{Build, Codec};
use crate::wire::{Id, IdTable, Reader, Writer};

mod thrown;
pub use thrown::{ImpactRequest, ThrowRequest, TrajectoryEnd};

/// Only payload-free locomotion variants are supported here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BasicAction {
    pub agent: Id,
    pub clock: i64,
    pub sequence: u32,
    pub kind: i32,
}

/// The locomotion action a dying client sends.
pub const DYING: i32 = 5;

/// S3 serializer 25c6ff0 adds a payload only to 3, 11 and 14. A live client sent 17 on Killstar Temple.
const VERIFIED_LOCOMOTION: [i32; 13] = [1, 2, DYING, 7, 8, 9, 10, 16, 17, 18, 19, 20, 21];

impl BasicAction {
    /// The action's fields in wire order.
    pub fn echo(&self) -> Echo {
        Echo { sequence: self.sequence, fields: vec![Field::Id(self.agent), Field::Long(self.clock), Field::Uint(self.sequence.into()),
            Field::Int(self.kind)] }
    }

    pub fn read(r: &mut Reader, player: Id, codec: Codec) -> anyhow::Result<Self> {
        let agent = if codec == Codec::Season2 { r.raw_id()? } else { player };
        ensure!(agent == player, "input action belongs to a different player");
        let clock = if codec == Codec::Season2 { r.i64()? } else { 0 };
        let sequence = r.uint()?;
        let kind = r.int()?;
        ensure!(VERIFIED_LOCOMOTION.contains(&kind), "unsupported locomotion action {kind}");
        Ok(Self { agent, clock, sequence, kind })
    }

    pub fn message(&self, delimiter: u16, ids: &IdTable, codec: Codec) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.id(self.agent);
        if codec == Codec::Season2 { w.i64(self.clock); }
        w.uint(self.sequence);
        w.int(self.kind);
        w.into_message(delimiter)
    }
}

/// The client applies immediate FactionUpdate confirmations, not echoed requests.
#[derive(Debug, Clone, PartialEq)]
pub struct FactionRequest {
    pub sequence: u32,
    /// Native enum 73d50. Selection sends 1/5 (faction/character on respawn), while
    /// a first selection after match start sends 8 (preferred character) and 0 (faction).
    /// The menu sends 9 for a character's preferred outfit.
    pub kind: i32,
    pub character: Id,
    /// +376: the outfit of a preferred-outfit request.
    pub outfit: Id,
    /// Native faction enum at +412; its "none" value is in the build layout.
    pub faction: i32,
    /// +416: the ability chosen for the faction (kind 0/1), a skill weapon item type.
    pub ability: Id,
    pub echo: Echo,
}

impl FactionRequest {
    pub fn read(r: &mut Reader, player: Id, build: &Build) -> anyhow::Result<Self> {
        let mut f = Recorder::new(r, build.codec);
        let sequence = f.base(player)?; // Some captured requests leave the clock uninitialized.
        ensure!(f.id()? == player, "faction request targets a different player"); // +328
        let kind = f.int()?; // +408
        ensure!((0..13).contains(&kind), "unsupported faction request {kind}");
        let character = f.id()?; // +344; character change requests 4/5/8.
        f.id()?; // +360
        let faction = f.int()?; // +412
        ensure!((0..=build.layout.faction_none).contains(&faction), "invalid faction enum");
        f.boolean()?; // +436
        let ability = f.id()?; // +416
        let outfit = f.id()?; // +376
        f.id()?; // +392
        f.int()?; // +432
        read_selection_item(&mut f)?; // +168
        read_selection_item(&mut f)?; // +8
        f.boolean()?; // +437
        Ok(Self { sequence, kind, character, outfit, faction, ability, echo: Echo { sequence, fields: f.fields } })
    }

    pub fn preferred_outfit(&self) -> Option<(Id, Id)> {
        (self.kind == FactionUpdate::PREFERRED_OUTFIT && self.character != Id::NULL && self.outfit != Id::NULL)
            .then_some((self.character, self.outfit))
    }

    /// The faction requests of an action list the client sends itself (event agentActions; the
    /// menu's outfit choices). Its layout is FactionUpdate::message's, with raw IDs.
    pub fn read_list(build: &Build, body: &[u8], player: Id) -> anyhow::Result<Vec<Self>> {
        let mut r = Reader::new(body);
        ensure!(r.raw_id()? == player, "an action list for another agent");
        if build.codec == Codec::Season2 {
            r.uint()?;
        }
        r.u64()?;
        let count = r.byte()?;
        ensure!(count != 0, "empty action list");
        let mut requests = Vec::new();
        for position in 0..count {
            let index = r.u16()?;
            // The client also sends lists of other actions; only faction requests matter here.
            if position == 0 && index != build.actions.faction {
                return Ok(Vec::new());
            }
            ensure!(index == build.actions.faction, "unsupported action {index} in a client action list");
            requests.push(Self::read(&mut r, player, build)?);
        }
        r.finish()?;
        Ok(requests)
    }

    /// A character choice for this faction; outfit and ability requests carry no choice.
    pub fn selected_character(&self) -> Option<Id> {
        (matches!(self.kind, FactionUpdate::CHARACTER | FactionUpdate::CHARACTER_ON_RESPAWN | FactionUpdate::PREFERRED_CHARACTER)
            && self.character != Id::NULL).then_some(self.character)
    }
}

/// A FactionUpdateAction the server applies on the owning client, one per agent action list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FactionUpdate {
    pub kind: i32,
    pub faction: i32,
    pub character: Id,
    pub ability: Id,
    pub outfit: Id,
    pub announcer: Id,
    /// Skill items as (instance, item type): the ultimate (skill index 0), then the ability
    /// (index 1), in the action's wire order (+168, +8).
    pub skills: [(Id, Id); 2],
    pub skill_modules: [Option<super::inventory::Modifier>; 2],
}

impl FactionUpdate {
    /// RequestChangeImmediate: faction and ability; both skill items enter the presets.
    pub const FACTION: i32 = 0;
    pub const FACTION_ON_RESPAWN: i32 = 1;
    pub const CHARACTER: i32 = 4;
    pub const CHARACTER_ON_RESPAWN: i32 = 5;
    pub const OUTFIT_ON_RESPAWN: i32 = 6;
    pub const OUTFIT: i32 = 7;
    pub const PREFERRED_CHARACTER: i32 = 8;
    /// A character's preferred outfit, applied with the kind the menu requests it with.
    pub const PREFERRED_OUTFIT: i32 = 9;
    pub const ANNOUNCER: i32 = 10;

    pub fn new(kind: i32, faction: i32) -> Self {
        Self { kind, faction, character: Id::NULL, ability: Id::NULL, outfit: Id::NULL, announcer: Id::NULL,
            skills: [(Id::NULL, Id::NULL); 2], skill_modules: [None; 2] }
    }

    /// Lists require a nonzero counter and an action. Send one action per list because booleans share a byte.
    pub fn message(&self, build: &Build, agent: Id, sequence: u32, ids: &IdTable) -> Vec<u8> {
        let codec = build.codec;
        let mut w = Writer::with_ids(ids);
        w.id(agent);
        if codec == Codec::Season2 { w.uint(1); }
        w.u64(0);
        w.byte(1); // Action count.
        w.u16(build.actions.faction);
        if codec == Codec::Season2 {
            w.id(agent);
            w.i64(0);
        }
        w.uint(sequence);
        w.id(agent); // +328 target
        w.int(self.kind); // +408
        w.id(self.character); // +344
        w.id(self.announcer); // +360
        w.int(self.faction); // +412
        w.boolean(false); // +436
        w.id(self.ability); // +416
        w.id(self.outfit); // +376
        w.id(Id::NULL); // +392
        w.int(-1); // +432
        for ((instance, item_type), module) in self.skills.into_iter().zip(self.skill_modules) {
            super::inventory::write_skill_selection(&mut w, instance, item_type, module, codec);
        }
        w.boolean(false); // +437
        w.into_message(build.events.agent_actions)
    }
}

/// A decoded action field in wire order, so an accepted action can be echoed losslessly.
/// Client batches carry raw IDs; server events carry the same IDs as table indices.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Field {
    Uint(u64),
    Int(i32),
    Long(i64),
    Byte(u8),
    Float(f32),
    Bool(bool),
    Id(Id),
}

/// Native collections are capped at 0x2000 entries.
const MAX_COLLECTION: u64 = 0x2000;

struct Recorder<'r, 'a> {
    r: &'r mut Reader<'a>,
    fields: Vec<Field>,
    codec: Codec,
}

impl<'r, 'a> Recorder<'r, 'a> {
    fn new(r: &'r mut Reader<'a>, codec: Codec) -> Self {
        Self { r, fields: Vec::new(), codec }
    }

    fn uint(&mut self) -> anyhow::Result<u64> {
        let value = self.r.varint()?;
        self.fields.push(Field::Uint(value));
        Ok(value)
    }


    fn count(&mut self) -> anyhow::Result<u64> {
        let count = self.uint()?;
        ensure!(count <= MAX_COLLECTION, "action collection too large");
        Ok(count)
    }

    fn int(&mut self) -> anyhow::Result<i32> {
        let value = self.r.int()?;
        self.fields.push(Field::Int(value));
        Ok(value)
    }

    /// A ZigZag int that the native codec stores in 16 bits.
    fn short(&mut self) -> anyhow::Result<i16> {
        let value = self.r.i16()?;
        self.fields.push(Field::Int(value.into()));
        Ok(value)
    }

    fn long(&mut self) -> anyhow::Result<i64> {
        let value = self.r.i64()?;
        self.fields.push(Field::Long(value));
        Ok(value)
    }

    fn byte(&mut self) -> anyhow::Result<u8> {
        let value = self.r.byte()?;
        self.fields.push(Field::Byte(value));
        Ok(value)
    }

    fn float(&mut self) -> anyhow::Result<f32> {
        let value = self.r.f32()?;
        ensure!(value.is_finite(), "non-finite action value");
        self.fields.push(Field::Float(value));
        Ok(value)
    }

    fn vec3(&mut self) -> anyhow::Result<[f32; 3]> {
        Ok([self.float()?, self.float()?, self.float()?])
    }

    fn boolean(&mut self) -> anyhow::Result<bool> {
        let value = self.r.boolean()?;
        self.fields.push(Field::Bool(value));
        Ok(value)
    }

    fn id(&mut self) -> anyhow::Result<Id> {
        let id = self.r.raw_id()?;
        self.fields.push(Field::Id(id));
        Ok(id)
    }

    fn ids(&mut self) -> anyhow::Result<()> {
        for _ in 0..self.count()? {
            self.id()?;
        }
        Ok(())
    }

    /// Base action (177ae60): agent, clock, sequence.
    fn base(&mut self, player: Id) -> anyhow::Result<u32> {
        if self.codec == Codec::Season2 {
            ensure!(self.id()? == player, "input action belongs to a different player");
            self.long()?;
        } else {
            // S3 inherits the actor from the input/action-list context and omits the clock.
            self.fields.extend([Field::Id(player), Field::Long(0)]);
        }
        // S2 leaves the clock uninitialized for some actions.
        Ok(u32::try_from(self.uint()?)?)
    }
}

/// An accepted action that the server confirms through its main event.
#[derive(Debug, Clone, PartialEq)]
pub struct Echo {
    pub sequence: u32,
    fields: Vec<Field>,
}

impl Echo {
    /// What the action costs to pass on.
    pub fn size(&self) -> usize { self.fields.len() }

    /// Requests may carry an uninitialized base clock. The server stamps accepted
    /// actions with simulation time instead of replaying those arbitrary memory bits.
    pub fn at_clock(mut self, clock: u64) -> Self {
        debug_assert!(matches!(self.fields[1], Field::Long(_)));
        self.fields[1] = Field::Long(clock as i64);
        self
    }

    /// Whether this is a locomotion action's echo with the dying kind.
    pub fn is_dying(&self) -> bool {
        matches!(self.fields.as_slice(), [Field::Id(_), Field::Long(_), Field::Uint(_), Field::Int(DYING)])
    }

    /// IDs the event references; they must be in the session table before it is sent.
    pub fn ids(&self) -> Vec<Id> {
        self.fields.iter().filter_map(|field| match field {
            Field::Id(id) => Some(*id),
            _ => None,
        }).collect()
    }

    /// The same fields with every ID passed through `translate`; None when one has no counterpart.
    pub fn translated(&self, translate: impl Fn(Id) -> Option<Id>) -> Option<Echo> {
        let fields = self.fields.iter().map(|field| match *field {
            Field::Id(id) => translate(id).map(Field::Id),
            other => Some(other),
        }).collect::<Option<Vec<_>>>()?;
        Some(Echo { sequence: self.sequence, fields })
    }

    /// S3 records supply the actor and clock; S2 actions carry both explicitly.
    pub fn write_in_record(&self, w: &mut Writer, codec: Codec) {
        let start = if codec == Codec::Season3 { 2 } else { 0 };
        for field in &self.fields[start..] {
            write_field(w, *field);
        }
    }

    /// The same as `write_in_record` for S3, with the booleans apart.
    pub fn action(&self, index: u16, ids: &IdTable) -> crate::wire::compact::movement::Action {
        let (mut w, mut bits) = (Writer::with_ids(ids), Vec::new());
        for field in &self.fields[2..] {
            match field {
                Field::Bool(value) => {
                    let Ok(pos) = u16::try_from(w.len()) else { break; };
                    bits.push((pos, *value));
                }
                field => write_field(&mut w, *field),
            }
        }
        crate::wire::compact::movement::Action { index, bytes: w.into_bytes(), bits }
    }

    pub fn message(&self, delimiter: u16, ids: &IdTable, codec: Codec) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        for (index, field) in self.fields.iter().enumerate() {
            if codec == Codec::Season3 && index == 1 { continue; }
            write_field(&mut w, *field);
        }
        w.into_message(delimiter)
    }
}

fn write_field(w: &mut Writer, field: Field) {
    match field {
        Field::Uint(value) => w.u64(value),
        Field::Int(value) => w.int(value),
        Field::Long(value) => w.i64(value),
        Field::Byte(value) => w.byte(value),
        Field::Float(value) => w.float(value),
        Field::Bool(value) => w.boolean(value),
        Field::Id(id) => w.id(id),
    }
}

/// Kind 1: an EquipItem request.
/// The item is the client's current description, including modifier socket indices.
#[derive(Debug, Clone, PartialEq)]
pub struct EquipRequest {
    /// 0 draws a weapon or equips armor; 2 unequips a swapped-out weapon; 3 puts a thrown item away.
    /// C4 swaps leave this field uninitialized; `c4_swap` identifies those requests.
    pub action: i32,
    pub c4_swap: bool,
    pub item: Id,
    pub item_type: Id,
    pub slot: i32,
    pub counter: u8,
    pub echo: Echo,
    flags_field: usize,
}

impl EquipRequest {
    pub fn read(r: &mut Reader, player: Id, codec: Codec) -> anyhow::Result<Self> {
        let mut f = Recorder::new(r, codec);
        let sequence = f.base(player)?;
        ensure!(f.int()? == 1, "unsupported S2 inventory action kind");
        let action = f.int()?;
        ensure!(f.id()? == player, "equip action targets a different player");
        let (item, item_type) = read_item_base(&mut f)?;
        // The native C4 swap constructor leaves the action field uninitialized.
        ensure!(matches!(action, 0 | 2 | 3) || matches!(item_type, crate::content::C4 | crate::content::C4_DETONATOR), "unsupported equip action type {action}");
        f.int()?; // Item category flags, computed by the client's inventory.
        let slot = f.int()?;
        read_modifiers(&mut f, 0)?;
        f.ids()?;
        if codec == Codec::Season2 {
            read_customization(&mut f)?;
        }
        let flags_field = f.fields.len();
        let flags = f.uint()?;
        let c4_swap = flags == 2 && slot == 5 && matches!(item_type, crate::content::C4 | crate::content::C4_DETONATOR);
        ensure!(c4_swap || flags == 1 && matches!(action, 0 | 3) || action == 2 && matches!(flags, 1 | 3), "unsupported equip request flags or action");
        f.ids()?;
        let counter = f.byte()?;
        Ok(Self { action, c4_swap, item, item_type, slot, counter, echo: Echo { sequence, fields: f.fields }, flags_field })
    }

    /// Server confirmation uses flags 2 and preserves the counter. The native receiver
    /// (2acfb30) ignores a confirmation whose counter is older than the local selection.
    pub fn confirmation(&self) -> Echo {
        let mut echo = self.echo.clone();
        echo.fields[self.flags_field] = Field::Uint(2);
        echo
    }
}

fn read_item_base(f: &mut Recorder) -> anyhow::Result<(Id, Id)> {
    let instance = f.id()?;
    let item_type = f.id()?;
    for _ in 0..4 { f.byte()?; } // Properties: four raw bytes.
    f.uint()?;
    f.int()?;
    f.int()?;
    f.byte()?;
    f.byte()?;
    f.int()?;
    f.boolean()?;
    f.boolean()?;
    f.int()?; // InventoryItemPouchType at +40.
    Ok((instance, item_type))
}

fn read_modifiers(f: &mut Recorder, depth: u8) -> anyhow::Result<()> {
    let count = f.count()?;
    ensure!(count == 0 || depth < 8, "S2 item modifier nesting too deep");
    for _ in 0..count {
        read_item_base(f)?;
        f.int()?; // Socket index, not the modifier's order in the preset list.
        read_modifiers(f, depth + 1)?;
    }
    Ok(())
}

/// WeaponAction, one per shot or reload step. The client predicts its clip and sends the
/// rounds left after the action; the weapon-action event confirms it.
#[derive(Debug, Clone, PartialEq)]
pub struct WeaponAction {
    /// Weapon item instance and its item type (.mitem).
    pub item: Id,
    pub item_type: Id,
    /// 0 fires, 1 starts and 4 completes a reload.
    pub reload_state: u8,
    pub clip_ammo: i32,
    pub projectiles: usize,
    /// Prop contacts resolved through the action's accumulating projectile ID table.
    pub hits: Vec<ProjectileHit>,
    /// Full reported flight segments and broad-phase NPC candidates. These still need a server hitbox test.
    pub rays: Vec<ProjectileRay>,
    /// S3 reports ammo transactions separately from its animation/reload requests.
    pub ammo_operations: Option<Vec<AmmoOperation>>,
    pub echo: Echo,
    /// The action for other players' views: each contact only as a world-space segment.
    pub presentation: Echo,
}

impl WeaponAction {
    pub fn read(r: &mut Reader, player: Id, codec: Codec) -> anyhow::Result<Self> {
        let mut f = Recorder::new(r, codec);
        let sequence = f.base(player)?;
        ensure!(f.id()? == player, "weapon action targets a different player"); // +8
        let item = f.id()?; // +24
        let item_type = f.id()?; // +40
        f.int()?; // +56
        if codec == Codec::Season3 {
            let mut ammo_operations = Vec::new();
            for _ in 0..f.count()? {
                ammo_operations.push(AmmoOperation::read(&mut f)?);
            }
            let projectiles = f.count()?;
            let start = f.fields.len();
            let (hits, rays, shown) = read_projectiles(&mut f, projectiles)?;
            let end = f.fields.len();
            if f.boolean()? { f.int()?; f.int()?; }
            if f.boolean()? { f.int()?; f.float()?; }
            f.int()?;
            let clip_ammo = ammo_operations.iter().rev().find_map(|operation| operation.clip).unwrap_or(0);
            let presentation = Echo { sequence, fields: [&f.fields[..start], &shown, &f.fields[end..]].concat() };
            return Ok(Self { item, item_type, reload_state: 0, clip_ammo, projectiles: projectiles as usize,
                hits, rays, ammo_operations: Some(ammo_operations), echo: Echo { sequence, fields: f.fields }, presentation });
        }
        let reload_state = f.byte()?; // +88
        if reload_state == 3 {
            f.int()?; // +60
        }
        let clip_ammo = f.int()?; // +64
        let projectiles = f.count()?;
        let start = f.fields.len();
        let (hits, rays, shown) = read_projectiles(&mut f, projectiles)?;
        let end = f.fields.len();
        if f.boolean()? {
            f.int()?; // +90
            f.int()?; // +91
        }
        if f.boolean()? {
            f.int()?; // +96
            f.float()?; // +100
        }
        f.int()?; // +104
        let presentation = Echo { sequence, fields: [&f.fields[..start], &shown, &f.fields[end..]].concat() };
        Ok(Self { item, item_type, reload_state, clip_ammo, projectiles: projectiles as usize, hits, rays,
            ammo_operations: None, echo: Echo { sequence, fields: f.fields }, presentation })
    }
}

/// S3 ammo transaction (281e950): operation, wrapping transaction counter and operation-dependent counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmmoOperation {
    pub kind: i32,
    pub counter: u8,
    pub clip: Option<i32>,
    pub reserve: Option<i32>,
}

impl AmmoOperation {
    fn read(f: &mut Recorder) -> anyhow::Result<Self> {
        let kind = f.int()?;
        ensure!((0..=7).contains(&kind), "unsupported S3 ammo operation {kind}");
        let counter = f.byte()?;
        let clip = if matches!(kind, 3..=5 | 7) { Some(f.int()?) } else { None };
        let reserve = if matches!(kind, 3 | 4 | 6 | 7) { Some(f.int()?) } else { None };
        Ok(Self { kind, counter, clip, reserve })
    }
}

/// Native skill cooldown notification; its IDs name a script and attribute, not an inventory item.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillCooldownAction {
    pub script: Id,
    pub attribute: Id,
    pub seconds: f32,
    pub operation: i32,
    pub echo: Echo,
}

/// S2's skill-weapon deploy action (payload 177a840), which S3 dropped. It names the deploy's
/// item and pending skill instance; the deploy script start that follows carries the placement.
pub fn skip_skill_deploy(r: &mut Reader, player: Id, codec: Codec) -> anyhow::Result<()> {
    let mut f = Recorder::new(r, codec);
    f.base(player)?;
    ensure!(f.id()? == player, "skill deploy targets a different player");
    f.byte()?;
    f.long()?;
    // Its 112-byte entries have their own serializer; live deploys send none.
    ensure!(f.count()? == 0, "unsupported skill deploy entries");
    f.vec3()?;
    f.boolean()?;
    for _ in 0..3 { f.id()?; }
    f.long()?;
    f.long()?;
    f.int()?;
    f.boolean()?;
    f.boolean()?;
    Ok(())
}

/// S3's ground weapon-drop action (registry 6, serializer `2247290`, payload `2249dd0`), queued on
/// the client right after a ground weapon swap alongside the new weapon's equip and weapon actions.
/// The swap event already updates both the server's loot piles and observers' appearance.
pub fn skip_weapon_drop(r: &mut Reader, player: Id, codec: Codec) -> anyhow::Result<()> {
    let mut f = Recorder::new(r, codec);
    f.base(player)?;
    f.int()?; // Action kind (+64, live swaps send 2).
    let owner = f.id()?;
    ensure!(owner == player || owner == Id::NULL, "weapon drop targets a different player");
    f.id()?; // Swapped/dropped weapon item instance.
    f.vec3()?; // World drop position.
    Ok(())
}

impl SkillCooldownAction {
    /// Starts a cooldown on the owner's HUD through the action list, as the client's own graph
    /// would. Some graphs report 0 s; the server's cooldown is the real one.
    pub fn start(build: &Build, agent: Id, sequence: u32, script: Id, seconds: f32, ids: &IdTable) -> Option<Vec<u8>> {
        let index = build.actions.skill_cooldown?;
        let codec = build.codec;
        let mut w = Writer::with_ids(ids);
        w.id(agent);
        if codec == Codec::Season2 { w.uint(1); }
        w.u64(0);
        w.byte(1); // Action count.
        w.u16(index);
        if codec == Codec::Season2 {
            w.id(agent);
            w.i64(0);
        }
        w.uint(sequence);
        w.id(agent);
        w.id(script);
        w.id(Id::NULL);
        w.float(seconds);
        w.int(1);
        w.boolean(true);
        Some(w.into_message(build.events.agent_actions))
    }

    pub fn read(r: &mut Reader, player: Id, codec: Codec) -> anyhow::Result<Self> {
        let mut f = Recorder::new(r, codec);
        let sequence = f.base(player)?;
        ensure!(f.id()? == player, "skill cooldown targets a different player");
        let script = f.id()?;
        let attribute = f.id()?;
        let seconds = f.float()?;
        let operation = f.int()?;
        ensure!((0..=5).contains(&operation), "unsupported skill cooldown operation");
        f.boolean()?;
        Ok(Self { script, attribute, seconds, operation, echo: Echo { sequence, fields: f.fields } })
    }
}

/// S3 projectile 2179c80: compressed hit position/normal and no S2 angle tail.
fn read_projectile_season3(f: &mut Recorder, references: &mut Vec<Id>) -> anyhow::Result<ProjectileContact> {
    let flags = f.uint()?;
    ensure!(flags <= u64::from(u16::MAX), "projectile flags exceed 16 bits");
    let set = |bit: u32| flags >> bit & 1 != 0;
    let (origin, clock) = if !set(10) { (Some(f.vec3()?), Some(f.uint()?)) } else { (None, None) };
    let end = f.vec3()?;
    for _ in 0..f.count()? { references.push(f.id()?); }
    ensure!(references.len() <= MAX_COLLECTION as usize, "projectile ID table too large");
    let counter = f.byte()?;
    let skipped = if !set(12) { Some((f.id()?, f.int()?, f.int()?)) } else { None };
    let sixth = if set(6) { Some(f.uint()?) } else { None };
    let mut hit = None;
    let mut shown_hit = None;
    if set(0) {
        let start = f.fields.len();
        let yaw = f32::from(f.short()?.max(-32767)) * (std::f32::consts::PI / 32767.);
        let pitch = f32::from(f.short()?.max(-32767)) * (std::f32::consts::PI / 32767.);
        let distance = f32::from(f.short()?) / 1024.;
        let position = [yaw.sin() * pitch.cos() * distance, pitch.sin() * distance,
            yaw.cos() * pitch.cos() * distance];
        let entity = reference(f, set(11), references)?;
        for _ in 0..2 { f.short()?; }
        let material = reference(f, set(11), references)?; // +288: the surface material.
        let part = if set(9) { reference(f, set(11), references)? } else { None };
        hit = entity.filter(|&entity| entity != Id::NULL).map(|entity| ProjectileHit { entity, position, part, impact: end });
        shown_hit = hit_with_ids(&f.fields[start..], [(3, entity), (6, material)].into_iter().chain(set(9).then_some((7, part))));
    }
    let shorts = [Field::Byte(f.byte()?), Field::Int(f.short()?.into())];
    let agents = read_projectile_agents(f, set(1), set(11), references)?;
    let tail = f.int()?;
    let mut shown = vec![Field::Uint(presented_flags(flags, shown_hit.is_some()))];
    if let (Some(origin), Some(clock)) = (origin, clock) {
        shown.extend(origin.map(Field::Float));
        shown.push(Field::Uint(clock));
    }
    shown.extend(end.map(Field::Float));
    shown.extend([Field::Uint(0), Field::Byte(counter)]);
    if let Some((id, a, b)) = skipped { shown.extend([Field::Id(id), Field::Int(a), Field::Int(b)]); }
    shown.extend(sixth.map(Field::Uint));
    shown.extend(shown_hit.into_iter().flatten());
    shown.extend(shorts);
    shown.push(Field::Int(tail));
    Ok(ProjectileContact { hit, origin, end, agents, clock, counter, shown })
}

fn read_customization(f: &mut Recorder) -> anyhow::Result<()> {
    f.uint()?;
    for _ in 0..f.count()? {
        f.id()?;
        f.byte()?;
        f.float()?;
    }
    Ok(())
}

/// A reported entity hit. A hit is evidence to validate, not damage applied by the server.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectileHit {
    pub entity: Id,
    pub position: [f32; 3],
    /// The body part UID the client reports for a character hit.
    pub part: Option<Id>,
    /// The contact's end point in world space.
    pub impact: [f32; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectileRay {
    pub origin: Option<[f32; 3]>,
    pub end: [f32; 3],
    pub agents: Vec<Id>,
    /// The round: its clock and first pellet's counter, shared by all of its pellets.
    pub shot: Option<(u64, u8)>,
    /// The pellet's reported entity contacts, in flight order.
    pub hits: Vec<ProjectileHit>,
}

/// The broad-phase candidate agents (bit 1) stay with the shooter: a shot near the receiver lists
/// its soldier, and the receiver then draws the tracer towards itself. Other views get IDs instead
/// of indices into the action's ID table (bit 11).
fn presented_flags(flags: u64, hit: bool) -> u64 {
    let flags = flags & !(2 | 0x800);
    if hit { flags } else { flags & !(1 | 0x200) }
}

/// A hit block's fields with each reference at its field index as an ID; None when an index lies
/// outside the action's ID table, and the hit is then left out.
fn hit_with_ids(fields: &[Field], references: impl Iterator<Item = (usize, Option<Id>)>) -> Option<Vec<Field>> {
    let mut fields = fields.to_vec();
    for (at, id) in references { fields[at] = Field::Id(id?); }
    Some(fields)
}

struct ProjectileContact {
    /// The contact as other views get it, in wire order: see `presented_flags`.
    shown: Vec<Field>,
    hit: Option<ProjectileHit>,
    origin: Option<[f32; 3]>,
    end: [f32; 3],
    agents: Vec<Id>,
    clock: Option<u64>,
    /// Each pellet has its own counter; a penetrating pellet's later contacts repeat it.
    counter: u8,
}

fn read_projectiles(f: &mut Recorder, count: u64) -> anyhow::Result<(Vec<ProjectileHit>, Vec<ProjectileRay>, Vec<Field>)> {
    let mut shown = Vec::new();
    let mut hits = Vec::new();
    let mut rays: Vec<ProjectileRay> = Vec::new();
    let mut references = Vec::new();
    let mut round = None;
    let mut counter = None;
    for _ in 0..count {
        let contact = match f.codec {
            Codec::Season2 => read_projectile(f, &mut references)?,
            Codec::Season3 => read_projectile_season3(f, &mut references)?,
        };
        shown.extend_from_slice(&contact.shown);
        if let Some(hit) = contact.hit { hits.push(hit); }
        let ray_hits = contact.hit.into_iter().collect::<Vec<_>>();
        // Only a round's first pellet carries the muzzle and clock; the round's other pellets
        // share them. A contact with the previous counter continues a penetrating pellet.
        if contact.origin.is_some() {
            round = Some((contact.origin, contact.clock.map(|clock| (clock, contact.counter))));
        }
        if contact.origin.is_some() || counter != Some(contact.counter) {
            let (origin, shot) = round.unwrap_or((None, None));
            rays.push(ProjectileRay { origin, end: contact.end, agents: contact.agents, shot, hits: ray_hits });
        } else {
            let ray = rays.last_mut().unwrap();
            ray.end = contact.end;
            ray.hits.extend(ray_hits);
            for agent in contact.agents {
                if !ray.agents.contains(&agent) { ray.agents.push(agent); }
            }
        }
        counter = Some(contact.counter);
    }
    Ok((hits, rays, shown))
}

fn reference(f: &mut Recorder, indexed: bool, references: &[Id]) -> anyhow::Result<Option<Id>> {
    Ok(if indexed { usize::try_from(f.int()?).ok().and_then(|index| references.get(index)).copied() } else { Some(f.id()?) })
}

fn read_projectile_agents(f: &mut Recorder, present: bool, indexed: bool, references: &[Id]) -> anyhow::Result<Vec<Id>> {
    let mut agents = Vec::new();
    if present {
        for _ in 0..f.count()? {
            let agent = if indexed {
                usize::try_from(f.int()?).ok().and_then(|index| references.get(index)).copied()
            } else { Some(f.id()?) };
            if let Some(agent) = agent.filter(|&id| id != Id::NULL) { agents.push(agent); }
        }
    }
    Ok(agents)
}

/// Projectile record 177a2b0: a u16 of flag bits selects the optional fields. Bit 11 swaps
/// the hit IDs for plain integers.
fn read_projectile(f: &mut Recorder, references: &mut Vec<Id>) -> anyhow::Result<ProjectileContact> {
    let flags = f.uint()?;
    ensure!(flags <= u64::from(u16::MAX), "projectile flags exceed 16 bits");
    let set = |bit: u32| flags >> bit & 1 != 0;
    let (origin, clock, second) = if !set(10) {
        let origin = f.vec3()?; // +8 origin
        let clock = f.uint()?; // +184
        let second = f.uint()?; // +192
        (Some(origin), Some(clock), Some(second))
    } else { (None, None, None) };
    let end = f.vec3()?; // +32 endpoint
    for _ in 0..f.count()? { references.push(f.id()?); } // +64: additions to this action's projectile ID table.
    ensure!(references.len() <= MAX_COLLECTION as usize, "projectile ID table too large");
    let counter = f.byte()?; // +80
    let skipped = if !set(12) {
        Some((f.id()?, f.int()?, f.int()?)) // +216, +232, +236
    } else { None };
    let sixth = if set(6) { Some(f.uint()?) } else { None }; // +200
    let mut hit = None;
    let mut shown_hit = None;
    if set(0) {
        let start = f.fields.len();
        let position = f.vec3()?; // +20: position as reported, without interpreting its space.
        // Bit 11 replaces IDs with indices into +64, not into the session ID table.
        let entity = reference(f, set(11), references)?; // +88 / +264
        f.vec3()?; // +104
        let material = reference(f, set(11), references)?; // +152 / +288: the surface material.
        let part = if set(9) { reference(f, set(11), references)? } else { None }; // +168 / +292
        hit = entity.filter(|&id| id != Id::NULL).map(|entity| ProjectileHit { entity, position, part, impact: end });
        shown_hit = hit_with_ids(&f.fields[start..], [(3, entity), (7, material)].into_iter().chain(set(9).then_some((8, part))));
    }
    let shorts = [
        Field::Byte(f.byte()?), // +256, the pellet's index within its round
        Field::Int(f.short()?.into()), // +252, scaled by 1024
        Field::Int(f.short()?.into()), // +240 angle
        Field::Int(f.short()?.into()), // +244 angle
    ];
    let agents = read_projectile_agents(f, set(1), set(11), references)?;
    let tail = f.int()?; // +208
    let mut shown = vec![Field::Uint(presented_flags(flags, shown_hit.is_some()))];
    if let (Some(origin), Some(clock), Some(second)) = (origin, clock, second) {
        shown.extend(origin.map(Field::Float));
        shown.extend([Field::Uint(clock), Field::Uint(second)]);
    }
    shown.extend(end.map(Field::Float));
    shown.extend([Field::Uint(0), Field::Byte(counter)]);
    if let Some((id, a, b)) = skipped { shown.extend([Field::Id(id), Field::Int(a), Field::Int(b)]); }
    shown.extend(sixth.map(Field::Uint));
    shown.extend(shown_hit.into_iter().flatten());
    shown.extend(shorts);
    shown.push(Field::Int(tail));
    Ok(ProjectileContact { hit, origin, end, agents, clock, counter, shown })
}

/// NavigationAction: mantling, vaulting and ladders. The navigation-action event confirms it.
#[derive(Debug, Clone, PartialEq)]
pub struct NavigationAction {
    /// Native navigation type at +84.
    pub kind: i32,
    pub echo: Echo,
}

impl NavigationAction {
    pub fn read(r: &mut Reader, player: Id, codec: Codec) -> anyhow::Result<Self> {
        let mut f = Recorder::new(r, codec);
        let sequence = f.base(player)?;
        let kind = f.int()?; // +84
        f.vec3()?; // +48
        f.int()?; // +352
        if f.boolean()? {
            // +376: the path and the remaining fields follow only when set.
            f.byte()?; // path +104
            f.id()?; // path +8: the navigated object, if any
            f.uint()?; // path +24
            for _ in 0..4 {
                f.vec3()?; // path +28, +40, +52, +64
            }
            for _ in 0..f.count()? {
                for _ in 0..3 {
                    f.vec3()?; // point +8, +20, +32
                }
            }
            f.float()?; // path +96
            f.float()?; // path +100
            f.byte()?; // path +105
            for _ in 0..3 {
                f.float()?; // +360, +364, +368
            }
            f.vec3()?; // +60
            f.vec3()?; // +72
            f.float()?; // +372
            f.int()?; // +356
        }
        Ok(Self { kind, echo: Echo { sequence, fields: f.fields } })
    }
}

/// S3 action registry entry 2: the client's DashToTarget skill node (Ultra008's teleport) reports its dash.
/// Serializer `2245bd0` (vtable `0x7FF72FD1A4A0` in the dump): base, three IDs (+56, +72, +88), three strings
/// (+104, +120, +136; Ultra008 sends its "Ult008_Melee" animation twice), a vector (+152), seven floats
/// (+184..+208), five bools, a vector (+164), five bools and an int (+48).
#[derive(Debug, Clone, PartialEq)]
pub struct DashAction {
    pub sequence: u32,
    pub ids: [Id; 3],
    pub strings: [String; 3],
    pub direction: [f32; 3],
    pub floats: [f32; 7],
    pub flags: [bool; 10],
    pub vector: [f32; 3],
    pub tail: i32,
}

impl DashAction {
    pub fn read(r: &mut Reader, player: Id, codec: Codec) -> anyhow::Result<Self> {
        ensure!(codec == Codec::Season3, "dash actions are a Season 3 action");
        let mut f = Recorder::new(r, codec);
        let sequence = f.base(player)?;
        let ids = [f.id()?, f.id()?, f.id()?];
        let strings = [f.r.string(256)?.to_owned(), f.r.string(256)?.to_owned(), f.r.string(256)?.to_owned()];
        let direction = f.vec3()?;
        let mut floats = [0.; 7];
        for value in &mut floats { *value = f.float()?; }
        let mut flags = [false; 10];
        for flag in &mut flags[..5] { *flag = f.boolean()?; }
        let vector = f.vec3()?;
        for flag in &mut flags[5..] { *flag = f.boolean()?; }
        let tail = f.int()?;
        Ok(Self { sequence, ids, strings, direction, floats, flags, vector, tail })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn animation(&self) -> &str { &self.strings[0] }
}

/// A loadout item inside a faction request: the item codec 168da40, as in equip requests.
fn read_selection_item(f: &mut Recorder) -> anyhow::Result<()> {
    read_item_base(f)?;
    f.int()?; // +88
    f.int()?; // +92
    read_modifiers(f, 0)?;
    f.ids()?;
    if f.codec == Codec::Season2 {
        read_customization(f)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    #[test]
    fn season2_cooldown_action_matches_the_native_decoder() {
        // Validated with S2's event-12 decoder (1922980) and its action registry entry 18; without the
        // trailing flag the decoder reads past the end and the client drops the connection.
        let script = Id { low: 7, high: 9 };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Id { low: 1, high: 2 }, crate::game::world::LOCAL_PLAYER, script]);
        let build = crate::build::season2();
        let message = crate::wire::Message::parse(&SkillCooldownAction::start(build, crate::game::world::LOCAL_PLAYER, 100, script, 0.225, &ids).unwrap()).unwrap();
        assert_eq!(message.opcode, build.events.agent_actions);
        assert_eq!(message.body, fixture!("season2-skill-cooldown-raw"));
    }

    #[test]
    fn other_views_receive_each_contact_with_its_hit_but_without_candidate_agents() {
        for (build, capture) in [(crate::build::season3(), fixture!("season3-shield-player-shot-input")),
            (crate::build::season3(), fixture!("season3-own-shield-shot-input")), (season2(), fixture!("season2-m870-shot-input")),
            (season2(), fixture!("season2-weapon-input-hit"))] {
            let body = Message::parse(&capture).unwrap().body;
            let shot = crate::game::input::decode(build, &body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
            let mut w = Writer::default();
            shot.presentation.write_in_record(&mut w, build.codec);
            let bytes = w.into_bytes();
            let mut r = Reader::new(&bytes);
            let shown = WeaponAction::read(&mut r, LOCAL_PLAYER, build.codec).unwrap();
            r.finish().unwrap();
            assert!(shown.rays.iter().all(|ray| ray.agents.is_empty()));
            assert!(!shot.hits.is_empty());
            assert_eq!(shown.hits, shot.hits);
            let segments = |action: &WeaponAction| action.rays.iter().map(|ray| (ray.origin, ray.end, ray.shot)).collect::<Vec<_>>();
            assert_eq!(segments(&shown), segments(&shot));
            assert_eq!((shown.item, shown.clip_ammo, shown.projectiles), (shot.item, shot.clip_ammo, shot.projectiles));
        }
    }

    #[test]
    fn the_menus_outfit_choice_is_a_preferred_outfit_request() {
        // Captured in the Season 3 menu: De Rosa's outfit Holograph.
        let build = crate::build::season3();
        let message = Message::parse(&fixture!("season3-menu-outfit-request")).unwrap();
        assert_eq!(message.opcode, build.events.agent_actions);
        let requests = FactionRequest::read_list(build, &message.body, LOCAL_PLAYER).unwrap();
        let de_rosa = Id::from_guid("75CD3A246160DE670002FE2E1349B63B").unwrap();
        let holograph = Id::from_guid("841B42A264B04FFC00031AAD7F671BAF").unwrap();
        assert_eq!(requests.iter().map(FactionRequest::preferred_outfit).collect::<Vec<_>>(), [Some((de_rosa, holograph))]);
        // The list the menu sends on joining carries another action.
        let other = Message::parse(&crate::wire::hex::decode("180f8080808010010001010010").unwrap()).unwrap();
        assert!(FactionRequest::read_list(build, &other.body, LOCAL_PLAYER).unwrap().is_empty());
    }

    /// A session table with `id` at `index`, as in the live tests (agent at index 2).
    fn table_with(entries: &[(u32, Id)]) -> IdTable {
        let size = entries.iter().map(|&(index, _)| index).max().unwrap() + 1;
        let mut ids = IdTable::default();
        let filler: Vec<Id> = (0..u64::from(size)).map(|i| match i {
            0 => Id::NULL,
            2 => LOCAL_PLAYER,
            _ => entries.iter().find(|&&(index, _)| u64::from(index) == i).map_or(Id { low: i, high: 0xdead_0000 }, |&(_, id)| id),
        }).collect();
        ids.add(&filler);
        ids
    }

    #[test]
    fn announcer_selection_matches_the_original_season3_codec() {
        let voice = Id::from_guid("D45163A662BA19220002E474D5D39DF2").unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, voice]);
        let update = FactionUpdate { announcer: voice, ..FactionUpdate::new(FactionUpdate::ANNOUNCER, 8) };
        let packet = Message::parse(&update.message(season3(), LOCAL_PLAYER, 7, &ids)).unwrap();
        assert_eq!(packet.opcode, season3().events.agent_actions);
        assert_eq!(&packet.body[..4], &[1, 0, 1, 16]);
        assert_eq!(&packet.body[4..], fixture!("season3-announcer-action"));
    }

    #[test]
    fn faction_updates_match_the_live_applied_actions() {
        // Character is at +24; faction selection stores the ability at +40 and both skill items.
        let character = Id::from_guid("75CD3A246160DE670002FE2E1349B63B").unwrap();
        let ids = table_with(&[(27, character)]);
        let update = FactionUpdate { character, ..FactionUpdate::new(FactionUpdate::CHARACTER, 0) };
        let packet = Message::parse(&update.message(season2(), LOCAL_PLAYER, 7, &ids)).unwrap();
        assert_eq!(packet.opcode, 12);
        assert_eq!(crate::wire::hex::encode(&packet.body), "020100011102000702081b000000000000010000000000000100010000220000010000000000000000000001000100002200000100000000");
        let [ability, ultimate, ultimate_item, ability_item] = [
            "2736EF8C5DA75D6200032CAD1A5EE460", "EBE060C25ED6282300033CB8C360A908",
            "000000000000A0000000000100000000", "000000000000A0010000000100000000"].map(|g| Id::from_guid(g).unwrap());
        let ids = table_with(&[(28, ability), (29, ultimate), (30, ultimate_item), (31, ability_item)]);
        let update = FactionUpdate { ability, skills: [(ultimate_item, ultimate), (ability_item, ability)],
            ..FactionUpdate::new(FactionUpdate::FACTION, 0) };
        let packet = Message::parse(&update.message(season2(), LOCAL_PLAYER, 0x40, &ids)).unwrap();
        assert_eq!(crate::wire::hex::encode(&packet.body), "02010001110200400200000000001c0000011e1d000000000100010000220a0001000000001f1c000000000100010000220a000100000000");
    }

    #[test]
    fn landing_echo_matches_the_native_codec() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Id { low: 42, high: 0 }, LOCAL_PLAYER]);
        let action = BasicAction { agent: LOCAL_PLAYER, clock: 0, sequence: 163, kind: 9 };
        let packet = Message::parse(&action.message(205, &ids, Codec::Season2)).unwrap();
        assert_eq!(packet.opcode, 205);
        assert_eq!(packet.body, fixture!("season2-landing-action"));
    }

    #[test]
    fn foreign_and_unverified_actions_are_rejected() {
        let encode = |agent: Id, kind: i32| {
            let mut w = Writer::default();
            w.raw_id(agent);
            w.i64(0);
            w.uint(1);
            w.int(kind);
            w.into_bytes()
        };
        assert!(BasicAction::read(&mut Reader::new(&encode(LOCAL_PLAYER, 9)), LOCAL_PLAYER, Codec::Season2).is_ok());
        assert!(BasicAction::read(&mut Reader::new(&encode(Id::NULL, 9)), LOCAL_PLAYER, Codec::Season2).is_err());
        assert!(BasicAction::read(&mut Reader::new(&encode(LOCAL_PLAYER, 3)), LOCAL_PLAYER, Codec::Season2).is_err());
    }
}


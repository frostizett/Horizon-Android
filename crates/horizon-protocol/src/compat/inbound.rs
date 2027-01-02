use super::*;
use crate::{
    buf::{Ident, List, Opt, Pos, Vec3d, unpack_degrees},
    entity_data::{self, Particle, ParticleData, Value, serializer as ser},
    ids::play::clientbound as id,
    packets::play::Clientbound as C,
};

fn velocity(r: &mut Reader) -> Result<[f64; 3]> {
    Ok([r.i16()?, r.i16()?, r.i16()?].map(|v| f64::from(v) / 8000.))
}

impl Decoder {
    fn spawn(&mut self, r: &mut Reader) -> Result<play::SpawnInfo> {
        let dimension_type = r.varint()?;
        self.dimension = Ident::read(r)?;
        self.section_count = self
            .dimension_sections
            .get(dimension_type as usize)
            .copied();
        let seed = r.i64()?;
        let game_type = i32::from(r.u8()?);
        let previous = i32::from(r.i8()?);
        Ok(play::SpawnInfo {
            dimension_type,
            dimension: self.dimension.clone(),
            seed,
            game_type,
            previous_game_type: (previous >= 0).then_some(previous),
            debug: r.bool()?,
            flat: r.bool()?,
            last_death: Opt::<play::GlobalPos>::read(r)?,
            portal_cooldown: r.varint()?,
            sea_level: if self.version.0 == 767 {
                63
            } else {
                r.varint()?
            },
        })
    }

    /// The caller resolves the packet ID before reporting errors so logs use
    /// the name from the local protocol rather than an unrelated remote ID.
    pub fn decode(&mut self, id: i32, body: &[u8]) -> Result<Option<C>> {
        let v = self.version;
        let m = v.maps();
        let r = &mut Reader::new(body);
        let p = match id {
            // 1.21.x sends flags before visibility, then a formatting ID (not
            // an optional color), then the two styled components. 1.21.5
            // replaced the visibility/collision strings with enum IDs.
            id::SET_PLAYER_TEAM => {
                let name = r.string(32767)?;
                let method = r.i8()?;
                let parameters = if matches!(method, 0 | 2) {
                    let display_name = r.nbt()?;
                    let options = r.i8()?;
                    let (name_tag_visibility, collision_rule) = if v.0 < 770 {
                        (
                            match r.string(32767)?.as_str() {
                                "never" => 1,
                                "hideForOtherTeams" => 2,
                                "hideForOwnTeam" => 3,
                                _ => 0,
                            },
                            match r.string(32767)?.as_str() {
                                "never" => 1,
                                "pushOtherTeams" => 2,
                                "pushOwnTeam" => 3,
                                _ => 0,
                            },
                        )
                    } else {
                        (r.varint()?, r.varint()?)
                    };
                    let color = r.varint()?;
                    Some(play::TeamParameters {
                        display_name,
                        options,
                        name_tag_visibility,
                        collision_rule,
                        color: (0..16).contains(&color).then_some(color),
                        prefix: r.nbt()?,
                        suffix: r.nbt()?,
                    })
                } else {
                    None
                };
                let players = if matches!(method, 0 | 3 | 4) {
                    List::<crate::buf::Str>::read(r)?
                } else {
                    Vec::new()
                };
                C::SetPlayerTeam(play::SetPlayerTeam {
                    name,
                    method,
                    parameters,
                    players,
                })
            }
            id::LOGIN => C::Login(play::Login {
                player_id: r.i32()?,
                hardcore: r.bool()?,
                levels: List::<Ident>::read(r)?,
                max_players: r.varint()?,
                chunk_radius: r.varint()?,
                simulation_distance: r.varint()?,
                reduced_debug_info: r.bool()?,
                show_death_screen: r.bool()?,
                limited_crafting: r.bool()?,
                spawn: self.spawn(r)?,
                online_mode: self.online_mode,
                enforces_secure_chat: r.bool()?,
            }),
            id::RESPAWN => C::Respawn(play::Respawn {
                spawn: self.spawn(r)?,
                keep: r.i8()?,
            }),
            id::PLAYER_POSITION if v.0 == 767 => C::PlayerPosition(play::PlayerPosition {
                position: Vec3d::read(r)?,
                delta: [0.; 3],
                yaw: r.f32()?,
                pitch: r.f32()?,
                relatives: i32::from(r.u8()?),
                teleport: r.varint()?,
            }),
            id::SET_DEFAULT_SPAWN_POSITION if v.0 < 773 => {
                C::SetDefaultSpawnPosition(play::SetDefaultSpawnPosition {
                    pos: play::GlobalPos {
                        dimension: self.dimension.clone(),
                        pos: Pos::read(r)?,
                    },
                    yaw: r.f32()?,
                    pitch: 0.,
                })
            }
            id::LIGHT_UPDATE => C::LightUpdate(play::LightUpdate {
                x: r.varint()?,
                z: r.varint()?,
                light: super::chunks::light(r)?,
            }),
            id::LEVEL_CHUNK_WITH_LIGHT => C::LevelChunkWithLight(v.column(r, self.section_count)?),
            id::CHUNKS_BIOMES => {
                let mut p = play::ChunksBiomes::read(r)?;
                for c in &mut p.chunks {
                    c.buffer = v.sections(&c.buffer, false, self.section_count)?;
                }
                C::ChunksBiomes(p)
            }
            id::BLOCK_UPDATE => {
                let mut p = play::BlockUpdate::read(r)?;
                p.state = m.states.map(p.state)?;
                C::BlockUpdate(p)
            }
            id::SECTION_BLOCKS_UPDATE => {
                let mut p = play::SectionBlocksUpdate::read(r)?;
                for change in &mut p.changes {
                    let state = i32::try_from(*change >> 12)
                        .map_err(|_| Error::new("invalid block state"))?;
                    *change = (*change & 4095) | (i64::from(m.states.map(state)?) << 12);
                }
                C::SectionBlocksUpdate(p)
            }
            id::BLOCK_ENTITY_DATA => {
                let mut p = play::BlockEntityData::read(r)?;
                p.kind = m.block_entity_type.map(p.kind)?;
                C::BlockEntityData(p)
            }
            id::BLOCK_EVENT => {
                let mut p = play::BlockEvent::read(r)?;
                p.block = m.block.map(p.block)?;
                C::BlockEvent(p)
            }
            id::LEVEL_EVENT => {
                let mut p = play::LevelEvent::read(r)?;
                if p.kind == 2001 {
                    p.data = m.states.map(p.data)?;
                }
                C::LevelEvent(p)
            }
            id::SET_TIME => {
                let game_time = r.i64()?;
                let day = r.i64()?;
                let running = if v.0 == 767 { day >= 0 } else { r.bool()? };
                C::SetTime(play::SetTime {
                    game_time,
                    clocks: vec![play::ClockState {
                        clock: 0,
                        total_ticks: day.saturating_abs(),
                        partial_tick: 0.,
                        rate: if running { 1. } else { 0. },
                    }],
                })
            }
            id::ADD_ENTITY => {
                let mut p = if v.0 < 773 {
                    play::AddEntity {
                        id: r.varint()?,
                        uuid: r.uuid()?,
                        kind: r.varint()?,
                        position: Vec3d::read(r)?,
                        pitch: r.i8()?,
                        yaw: r.i8()?,
                        head_yaw: r.i8()?,
                        data: r.varint()?,
                        velocity: velocity(r)?,
                    }
                } else {
                    play::AddEntity::read(r)?
                };
                let Some(kind) = m.entity_type.get(p.kind) else {
                    return Ok(None);
                };
                p.kind = kind;
                if kind == 52 {
                    p.data = m.states.map(p.data)?;
                } // falling_block on 777
                C::AddEntity(p)
            }
            id::SET_ENTITY_MOTION if v.0 < 773 => C::SetEntityMotion(play::SetEntityMotion {
                id: r.varint()?,
                velocity: velocity(r)?,
            }),
            id::TELEPORT_ENTITY if v.0 == 767 => C::TeleportEntity(play::TeleportEntity {
                id: r.varint()?,
                position: Vec3d::read(r)?,
                delta: [0.; 3],
                yaw: unpack_degrees(r.i8()?),
                pitch: unpack_degrees(r.i8()?),
                relatives: 0,
                on_ground: r.bool()?,
            }),
            id::ENTITY_POSITION_SYNC => {
                let entity = r.varint()?;
                let pos = Vec3d::read(r)?;
                let _velocity = Vec3d::read(r)?;
                C::EntityPositionSync(play::EntityPositionSync {
                    id: entity,
                    path: play::PositionPath::Linear(pos),
                    yaw: r.f32()?,
                    pitch: r.f32()?,
                    on_ground: r.bool()?,
                })
            }
            id::MOVE_ENTITY_POS | id::MOVE_ENTITY_POS_ROT | id::MOVE_ENTITY_ROT => {
                let p = play::MoveEntity {
                    id: r.varint()?,
                    delta: if id != id::MOVE_ENTITY_ROT {
                        Some(play::VecDelta::Linear([r.i16()?, r.i16()?, r.i16()?]))
                    } else {
                        None
                    },
                    rotation: if id != id::MOVE_ENTITY_POS {
                        Some((r.i8()?, r.i8()?))
                    } else {
                        None
                    },
                    on_ground: r.bool()?,
                };
                match id {
                    id::MOVE_ENTITY_POS => C::MoveEntityPos(play::MoveEntityPos(p)),
                    id::MOVE_ENTITY_ROT => C::MoveEntityRot(play::MoveEntityRot(p)),
                    _ => C::MoveEntityPosRot(play::MoveEntityPosRot(p)),
                }
            }
            id::UPDATE_ATTRIBUTES => {
                let mut p = play::UpdateAttributes::read(r)?;
                p.values.retain_mut(|a| {
                    let Some(mapped) = m.attribute.get(a.attribute) else {
                        return false;
                    };
                    a.attribute = mapped;
                    true
                });
                C::UpdateAttributes(p)
            }
            id::SET_ENTITY_DATA => {
                let entity = r.varint()?;
                let mut values = Vec::new();
                loop {
                    let index = r.u8()?;
                    if index == 255 {
                        break;
                    }
                    if values.len() >= 255 {
                        return Err(Error::new("too much entity metadata"));
                    }
                    let kind = r.varint()?;
                    let value = match kind {
                        ser::ITEM_STACK => Value::Item(v.stack(r)?),
                        ser::BLOCK_STATE | ser::OPTIONAL_BLOCK_STATE => {
                            let old = r.varint()?;
                            Value::Id(m.states.map(old)?)
                        }
                        // Variant and particle serializers diverge after these
                        // primitives. Keep the known prefix of this entity.
                        ser::PARTICLE | ser::PARTICLES | 21.. => {
                            r.rest();
                            break;
                        }
                        _ => entity_data::read_value(kind, r)?
                            .ok_or_else(|| Error::new("bad metadata"))?,
                    };
                    values.push((index, kind, value));
                }
                C::SetEntityData(play::SetEntityData { id: entity, values })
            }
            id::SET_EQUIPMENT => {
                let entity = r.varint()?;
                let mut slots = Vec::new();
                loop {
                    let slot = r.u8()?;
                    if slots.len() >= 16 {
                        return Err(Error::new("too many equipment slots"));
                    }
                    slots.push((slot & 127, v.stack(r)?));
                    if slot & 128 == 0 {
                        break;
                    }
                }
                C::SetEquipment(play::SetEquipment { id: entity, slots })
            }
            id::CONTAINER_SET_CONTENT
            | id::CONTAINER_SET_SLOT
            | id::CONTAINER_SET_DATA
            | id::CONTAINER_CLOSE
            | id::OPEN_SCREEN
            | id::SET_CURSOR_ITEM
            | id::SET_PLAYER_INVENTORY => v.inventory(id, r)?,
            id::SOUND | id::SOUND_ENTITY => {
                let mut p = C::decode(id, body)?;
                let sound = match &mut p {
                    C::Sound(p) => &mut p.sound,
                    C::SoundEntity(p) => &mut p.sound,
                    _ => unreachable!(),
                };
                if sound.0 >= 0 {
                    let Some(mapped) = m.sound_event.get(sound.0) else {
                        return Ok(None);
                    };
                    sound.0 = mapped;
                }
                return Ok(Some(p));
            }
            id::LEVEL_PARTICLES => {
                let override_limiter = r.bool()?;
                let always_show = v.0 >= 769 && r.bool()?;
                let pos = Vec3d::read(r)?;
                let dist = [r.f32()?, r.f32()?, r.f32()?];
                let speed = r.f32()?;
                let count = r.i32()?;
                let Some(id) = m.particle_type.get(r.varint()?) else {
                    return Ok(None);
                };
                let data = match id {
                    1 | 2 | 36 | 121 | 125 => Some(ParticleData::State(m.states.map(r.varint()?)?)),
                    _ if r.remaining() == 0 => None,
                    _ => return Ok(None),
                };
                C::LevelParticles(play::LevelParticles {
                    particle: Particle { id, data },
                    override_limiter,
                    always_show,
                    pos,
                    dist,
                    max_speed: [speed; 3],
                    count,
                    randomization: 0,
                })
            }
            id::PLAYER_CHAT if v.0 < 770 => {
                let mut w = Writer::new();
                w.varint(self.chat_index);
                w.bytes(body);
                self.chat_index = self.chat_index.wrapping_add(1);
                return C::decode(id, &w.data).map(Some);
            }
            // These packets have incompatible nested serializers. Never feed
            // foreign recipe/display/command tree IDs to the native decoders.
            id::COMMANDS
            | id::UPDATE_RECIPES
            | id::UPDATE_ADVANCEMENTS
            | id::AWARD_STATS
            | id::RECIPE_BOOK_ADD
            | id::RECIPE_BOOK_REMOVE
            | id::MERCHANT_OFFERS
            | id::EXPLODE => return Ok(None),
            _ => return C::decode(id, body).map(Some),
        };
        finish(r)?;
        Ok(Some(p))
    }
}

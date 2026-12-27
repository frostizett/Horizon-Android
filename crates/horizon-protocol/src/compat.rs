//! Java 1.21.x wire adapter. Only remote TCP sessions that advertise a known
//! protocol opt in. Native packets and the integrated server keep their codecs.
use crate::{
    Error, Result,
    buf::{Codec, Reader, Writer},
    packets::{configuration as cfg, login, play},
};

mod chunks;
mod inbound;
mod inventory;
mod outbound;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
struct Ids(&'static [(u16, i32)]);
impl Ids {
    fn get(self, id: i32) -> Option<i32> {
        let key = u16::try_from(id).ok()?;
        let i = self.0.partition_point(|(start, _)| *start <= key);
        let &(start, base) = self.0.get(i.checked_sub(1)?)?;
        (base >= 0).then_some(base + i32::from(key - start))
    }
    fn map(self, id: i32) -> Result<i32> {
        self.get(id)
            .ok_or_else(|| Error::new(format!("unmapped 1.21 registry ID {id}")))
    }
}

struct Maps {
    configuration_clientbound: Ids,
    configuration_serverbound: Ids,
    play_clientbound: Ids,
    play_serverbound: Ids,
    block: Ids,
    block_entity_type: Ids,
    item: Ids,
    out_item: Ids,
    entity_type: Ids,
    data_component_type: Ids,
    out_component: Ids,
    attribute: Ids,
    sound_event: Ids,
    particle_type: Ids,
    states: Ids,
    menu: Ids,
}
include!("compat/maps.rs");

fn finish(r: &Reader) -> Result<()> {
    if r.remaining() != 0 {
        return Err(Error::new(format!(
            "{} trailing bytes in 1.21 packet",
            r.remaining()
        )));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Version(i32);
impl Version {
    pub fn from_status(id: i64) -> Option<Self> {
        (767..=774).contains(&id).then_some(Self(id as i32))
    }
    pub fn protocol(self) -> i32 {
        self.0
    }
    fn maps(self) -> &'static Maps {
        &TABLES[(self.0 - 767) as usize]
    }
    pub fn login(self, id: i32, body: &[u8]) -> Result<login::Clientbound> {
        if id != crate::ids::login::clientbound::LOGIN_FINISHED {
            return login::Clientbound::decode(id, body);
        }
        let r = &mut Reader::new(body);
        let profile = login::GameProfile::read(r)?;
        if self.0 == 767 {
            r.bool()?;
        } // strict error handling
        finish(r)?;
        Ok(login::Clientbound::LoginFinished(login::LoginFinished {
            profile,
            session: 0,
        }))
    }
    pub fn config_id(self, id: i32) -> Option<i32> {
        self.maps().configuration_clientbound.get(id)
    }
    pub fn configuration(self, packet: &cfg::Serverbound) -> Option<Vec<u8>> {
        let id = self.maps().configuration_serverbound.get(packet.id())?;
        let mut bytes = packet.encode();
        // Configuration packet IDs are all one-byte VarInts on both wires.
        bytes[0] = id as u8;
        if self.0 == 767 && matches!(packet, cfg::Serverbound::ClientInformation(_)) {
            bytes.pop(); // no particle-status enum in 1.21/1.21.1
        }
        Some(bytes)
    }
}

pub struct Decoder {
    pub version: Version,
    pub online_mode: bool,
    dimension: String,
    dimension_sections: Vec<usize>,
    section_count: Option<usize>,
    chat_index: i32,
}
impl Decoder {
    pub fn new(version: Version) -> Self {
        Self {
            version,
            online_mode: false,
            dimension: "minecraft:overworld".into(),
            dimension_sections: Vec::new(),
            section_count: None,
            chat_index: 0,
        }
    }
    /// Rebuild the table on every configuration, including a proxy transfer.
    pub fn configure(&mut self, registries: &crate::registry::Dynamic) {
        self.section_count = None;
        self.dimension_sections = (0..registries.len("minecraft:dimension_type"))
            .map(|id| registries.dimension(id as i32).sections())
            .collect();
    }
    pub fn packet_id(&self, remote: i32) -> Option<i32> {
        self.version.maps().play_clientbound.get(remote)
    }
}

pub struct Encoder {
    pub version: Version,
    pub player_id: i32,
    shift: bool,
}
impl Encoder {
    pub fn new(version: Version) -> Self {
        Self {
            version,
            player_id: 0,
            shift: false,
        }
    }
}

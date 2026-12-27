use super::*;
use crate::{buf::Pos, ids::play::serverbound as id, packets::play::Serverbound as S};

impl Encoder {
    /// Emit directly to the connection so a teleport and its absolute movement
    /// acknowledgement cannot be interleaved by another writer.
    pub fn send(&mut self, p: &S, mut emit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let v = self.version;
        let ids = v.maps().play_serverbound;
        let local = match p {
            S::Attack(_) => id::INTERACT,
            S::Unknown(..) | S::PlaceRecipe(_) => return Ok(()),
            _ => p.id(),
        };
        // Unsupported packets (including tick-end on 767) have no remote ID.
        let Some(remote) = ids.get(local) else {
            return Ok(());
        };
        let mut w = Writer::new();
        w.varint(remote);
        match p {
            S::AcceptTeleportation(p) => {
                w.varint(p.id);
                emit(&w.data)?;
                w.data.clear();
                w.varint(ids.map(id::MOVE_PLAYER_POS_ROT)?);
                w.f64(p.x);
                w.f64(p.y);
                w.f64(p.z);
                w.f32(p.yaw);
                w.f32(p.pitch);
                w.u8(0);
            }
            S::Punch(_) => w.varint(0),
            S::Attack(p) => {
                w.varint(p.id);
                w.varint(1);
                w.bool(self.shift);
            }
            S::Interact(p) => {
                w.varint(p.id);
                w.varint(2);
                for x in p.location {
                    w.f32(x as f32);
                }
                w.varint(p.hand);
                w.bool(p.secondary);
            }
            S::PlayerInput(p) => {
                let shift = p.flags & 32 != 0;
                if v.0 < 771 && shift != self.shift {
                    let mut cmd = Writer::new();
                    cmd.varint(ids.map(id::PLAYER_COMMAND)?);
                    cmd.varint(self.player_id);
                    cmd.varint(i32::from(!shift));
                    cmd.varint(0);
                    emit(&cmd.data)?;
                }
                self.shift = shift;
                if v.0 == 767 {
                    let axis = |bit: u8| f32::from(u8::from(p.flags & bit != 0));
                    w.f32(axis(4) - axis(8));
                    w.f32(axis(1) - axis(2));
                    w.u8((p.flags >> 4) & 3);
                } else {
                    w.u8(p.flags);
                }
            }
            S::PlayerCommand(p) if v.0 < 771 => {
                w.varint(p.id);
                w.varint(p.action + 2);
                w.varint(p.data);
            }
            S::UseItemOn(p) if v.0 == 767 => {
                w.varint(p.hand);
                Pos::write(&p.pos, &mut w);
                w.varint(p.face);
                for d in p.cursor {
                    w.f32(d);
                }
                w.bool(p.inside);
                w.varint(p.sequence);
            }
            S::ContainerClick(p) => {
                if v.0 == 767 {
                    w.u8(p.container as u8);
                } else {
                    w.varint(p.container);
                }
                w.varint(p.state);
                w.i16(p.slot);
                w.i8(p.button);
                w.varint(p.input);
                w.varint(p.changed.len() as i32);
                for (index, predicted) in &p.changed {
                    w.i16(*index);
                    if v.prediction(&mut w, predicted).is_none() {
                        return Ok(());
                    }
                }
                if v.prediction(&mut w, &p.carried).is_none() {
                    return Ok(());
                }
            }
            S::SetCreativeModeSlot(p) => {
                w.i16(p.slot);
                if v.creative_slot(&mut w, &p.item).is_none() {
                    return Ok(());
                }
            }
            S::ContainerClose(p) if v.0 == 767 => w.u8(p.container as u8),
            S::ContainerButtonClick(p) if v.0 == 767 => {
                w.u8(p.container as u8);
                w.u8(p.button as u8);
            }
            _ => {
                // Both serverbound play tables fit in one-byte VarInts.
                let mut bytes = p.encode();
                bytes[0] = remote as u8;
                match p {
                    S::Chat(_) | S::ChatCommandSigned(_) if v.0 < 770 => {
                        bytes.pop();
                    }
                    S::ClientInformation(_) | S::MoveVehicle(_) if v.0 == 767 => {
                        bytes.pop();
                    }
                    S::MovePlayerPos(_)
                    | S::MovePlayerRot(_)
                    | S::MovePlayerPosRot(_)
                    | S::MovePlayerStatus(_)
                        if v.0 == 767 =>
                    {
                        if let Some(flags) = bytes.last_mut() {
                            *flags &= 1;
                        }
                    }
                    _ => {}
                }
                return emit(&bytes);
            }
        }
        emit(&w.data)
    }
}

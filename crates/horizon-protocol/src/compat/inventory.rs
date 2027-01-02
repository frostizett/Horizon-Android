use super::*;
use crate::{
    ids::play::clientbound as id,
    item::{Component, Hashed, HashedSlot, Stack, component::*},
    packets::play::Clientbound as C,
};

fn tooltip(kind: i32) -> bool {
    matches!(
        kind,
        UNBREAKABLE | ENCHANTMENTS | STORED_ENCHANTMENTS | DYED_COLOR | TRIM
    )
}
const ATTRIBUTE_MODIFIERS: i32 = 16;

impl Version {
    // These two unit components have no 26.3 registry ID. They were folded
    // into tooltip_display in 1.21.5 and carry no bytes of their own.
    fn legacy_tooltip(self, wire: i32) -> Option<bool> {
        let first = match self.0 {
            767 => 14,
            768 | 769 => 15,
            _ => return None,
        };
        (wire == first || wire == first + 1).then_some(wire != first)
    }

    fn component(self, kind: i32, r: &mut Reader) -> Result<Component> {
        match kind {
            CUSTOM_MODEL_DATA if self.0 < 769 => Ok(Component::CustomModelData {
                floats: vec![r.varint()? as f32],
                flags: Vec::new(),
                strings: Vec::new(),
                colors: Vec::new(),
            }),
            PROFILE if self.0 < 773 => {
                let name = if r.bool()? { Some(r.string(64)?) } else { None };
                let id = if r.bool()? { Some(r.uuid()?) } else { None };
                let mut properties = Vec::new();
                for _ in 0..r.count(1024)? {
                    let p = login::Property::read(r)?;
                    properties.push((p.name, p.value, p.signature));
                }
                Ok(Component::Profile(crate::item::Profile {
                    name,
                    id,
                    properties,
                    skin: Default::default(),
                }))
            }
            ATTRIBUTE_MODIFIERS if self.0 < 771 => {
                // Older modifiers lack the per-entry display enum. Reading
                // one more varint here consumes the next component or slot.
                let count = r.count(1024)?;
                let mut native = Writer::new();
                native.varint(count as i32);
                for _ in 0..count {
                    native.varint(self.maps().attribute.map(r.varint()?)?);
                    native.string(&r.string(32767)?);
                    native.f64(r.f64()?);
                    native.varint(r.varint()?);
                    native.varint(r.varint()?);
                    native.varint(0);
                }
                Ok(Component::Raw(native.data))
            }
            TOOLTIP_DISPLAY => {
                let hide = r.bool()?;
                let mut hidden = Vec::new();
                for _ in 0..r.count(256)? {
                    if let Some(id) = self.maps().data_component_type.get(r.varint()?) {
                        hidden.push(id);
                    }
                }
                Ok(Component::TooltipDisplay { hide, hidden })
            }
            _ => Component::read(kind, r),
        }
    }

    pub(super) fn stack(self, r: &mut Reader) -> Result<Option<Stack>> {
        let count = r.varint()?;
        if count == 0 {
            return Ok(None);
        }
        if count < 0 {
            return Err(Error::new("negative stack size"));
        }
        let m = self.maps();
        let mut stack = Stack::new(m.item.map(r.varint()?)?, count);
        let add = r.count(256)?;
        let remove = r.count(256)?;
        let mut hidden = Vec::new();
        let mut hide = false;
        for _ in 0..add {
            let wire = r.varint()?;
            if let Some(all) = self.legacy_tooltip(wire) {
                hide |= all;
                continue;
            }
            let kind = m.data_component_type.map(wire)?;
            let value = self.component(kind, r)?;
            if self.0 <= 769 && (tooltip(kind) || kind == ATTRIBUTE_MODIFIERS) && !r.bool()? {
                hidden.push(kind);
            }
            stack.added.push((kind, value));
        }
        if hide || !hidden.is_empty() {
            stack
                .added
                .push((TOOLTIP_DISPLAY, Component::TooltipDisplay { hide, hidden }));
        }
        for _ in 0..remove {
            let wire = r.varint()?;
            if self.legacy_tooltip(wire).is_none() {
                stack.removed.push(m.data_component_type.map(wire)?);
            }
        }
        Ok(Some(stack))
    }

    fn container(self, r: &mut Reader) -> Result<i32> {
        if self.0 == 767 {
            Ok(i32::from(r.u8()?))
        } else {
            r.varint()
        }
    }
    pub(super) fn inventory(self, id: i32, r: &mut Reader) -> Result<C> {
        Ok(match id {
            id::CONTAINER_SET_CONTENT => {
                let container = self.container(r)?;
                let state = r.varint()?;
                let count = r.count(4096)?;
                let items = (0..count).map(|_| self.stack(r)).collect::<Result<_>>()?;
                C::ContainerSetContent(play::ContainerSetContent {
                    container,
                    state,
                    items,
                    carried: self.stack(r)?,
                })
            }
            id::CONTAINER_SET_SLOT => {
                let container = self.container(r)?;
                let state = r.varint()?;
                let slot = r.i16()?;
                let item = self.stack(r)?;
                match (self.0, container) {
                    (767, 255) => C::SetCursorItem(play::SetCursorItem { item }),
                    (767, 254) => C::SetPlayerInventory(play::SetPlayerInventory {
                        slot: i32::from(slot),
                        item,
                    }),
                    _ => C::ContainerSetSlot(play::ContainerSetSlot {
                        container,
                        state,
                        slot,
                        item,
                    }),
                }
            }
            id::CONTAINER_CLOSE => C::ContainerClose(play::ContainerClose {
                container: self.container(r)?,
            }),
            id::CONTAINER_SET_DATA => C::ContainerSetData(play::ContainerSetData {
                container: self.container(r)?,
                id: r.i16()?,
                value: r.i16()?,
            }),
            id::SET_CURSOR_ITEM => C::SetCursorItem(play::SetCursorItem {
                item: self.stack(r)?,
            }),
            id::SET_PLAYER_INVENTORY => C::SetPlayerInventory(play::SetPlayerInventory {
                slot: r.varint()?,
                item: self.stack(r)?,
            }),
            id::OPEN_SCREEN => {
                let mut p = play::OpenScreen::read(r)?;
                p.menu = self.maps().menu.map(p.menu)?;
                C::OpenScreen(p)
            }
            _ => unreachable!(),
        })
    }

    pub(super) fn creative_slot(self, w: &mut Writer, slot: &Option<Stack>) -> Option<()> {
        let Some(stack) = slot else {
            w.varint(0);
            return Some(());
        };
        let m = self.maps();
        w.varint(stack.count);
        w.varint(m.out_item.get(stack.item)?);
        w.varint(stack.added.len() as i32);
        w.varint(stack.removed.len() as i32);
        for (kind, component) in &stack.added {
            // Nested stacks and binary patches can carry local registry IDs.
            if !matches!(
                *kind,
                DAMAGE
                    | MAX_DAMAGE
                    | MAX_STACK_SIZE
                    | CUSTOM_NAME
                    | CUSTOM_DATA
                    | ITEM_NAME
                    | LORE
                    | RARITY
                    | ENCHANTMENTS
                    | STORED_ENCHANTMENTS
                    | DYED_COLOR
                    | UNBREAKABLE
                    | ENCHANTMENT_GLINT_OVERRIDE
                    | REPAIR_COST
                    | MAP_ID
                    | WRITABLE_BOOK_CONTENT
                    | WRITTEN_BOOK_CONTENT
            ) {
                return None;
            }
            w.varint(m.out_component.get(*kind)?);
            component.write(*kind, w);
            if self.0 <= 769 && tooltip(*kind) {
                w.bool(true);
            }
        }
        for kind in &stack.removed {
            w.varint(m.out_component.get(*kind)?);
        }
        Some(())
    }

    pub(super) fn prediction(self, w: &mut Writer, slot: &Option<Hashed>) -> Option<()> {
        let m = self.maps();
        if self.0 < 770 {
            // Older servers expect a full Stack for the client's prediction.
            // Hashes are not reversible. Predict plain stacks and let the
            // server correct modified components from its authoritative menu.
            if let Some(h) = slot {
                w.varint(h.count);
                w.varint(m.out_item.get(h.item)?);
                w.varint(0);
                w.varint(0);
            } else {
                w.varint(0);
            }
        } else {
            let mut slot = slot.clone();
            if let Some(h) = &mut slot {
                h.item = m.out_item.get(h.item)?;
                for (id, _) in &mut h.added {
                    *id = m.out_component.get(*id)?;
                }
                for id in &mut h.removed {
                    *id = m.out_component.get(*id)?;
                }
            }
            HashedSlot::write(&slot, w);
        }
        Some(())
    }
}

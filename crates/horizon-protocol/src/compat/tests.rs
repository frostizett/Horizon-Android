use super::*;
use crate::{
    chunk::{ChunkData, storage_len},
    ids::play::{clientbound as cb, serverbound as sb},
    item::Stack,
    packets::{
        Empty,
        play::{Clientbound as C, Serverbound as S},
    },
};

fn version() -> Version {
    Version::from_status(767).unwrap()
}

fn outgoing(v: Version, packet: S) -> Vec<Vec<u8>> {
    let mut result = Vec::new();
    Encoder::new(v)
        .send(&packet, |bytes| {
            result.push(bytes.to_vec());
            Ok(())
        })
        .unwrap();
    result
}

#[test]
fn maps_have_bounds_gaps_and_bidirectional_items() {
    for version in [0, 766, 775, 777, i64::MAX] {
        assert!(Version::from_status(version).is_none());
    }
    for protocol in 767..=774 {
        let v = Version::from_status(protocol).unwrap();
        let m = v.maps();
        assert_eq!(v.protocol() as i64, protocol);
        assert!(m.states.get(-1).is_none());
        assert!(m.states.get(65536).is_none());
        assert!(m.states.get(65535).is_none());
        for (src, inverse) in [
            (m.item, m.out_item),
            (m.data_component_type, m.out_component),
        ] {
            for id in 0..4096 {
                if let Some(native) = src.get(id) {
                    assert_eq!(inverse.get(native), Some(id));
                }
            }
        }
        assert!(m.play_serverbound.get(sb::CHUNK_BATCH_RECEIVED).is_some());
        assert!(m.play_serverbound.get(sb::ATTACK).is_none());
        assert_eq!(m.states.map(0).unwrap(), 0);
    }
    let m = version().maps();
    assert_eq!(m.play_clientbound.get(0x40), Some(cb::PLAYER_POSITION));
    assert_eq!(m.play_serverbound.get(sb::CLIENT_TICK_END), None);
    assert_eq!(m.play_serverbound.get(sb::CHUNK_BATCH_RECEIVED), Some(8));
}

#[test]
fn position_and_ack_are_not_native_layouts() {
    let mut w = Writer::new();
    for x in [1.5, 65.0, -3.25] {
        w.f64(x);
    }
    w.f32(70.);
    w.f32(-20.);
    w.u8(0);
    w.varint(153);
    let mut d = Decoder::new(version());
    let Some(C::PlayerPosition(pos)) = d.decode(cb::PLAYER_POSITION, &w.data).unwrap() else {
        panic!()
    };
    assert_eq!(pos.teleport, 153);
    let [x, y, z] = pos.position;
    let replies = outgoing(
        version(),
        S::AcceptTeleportation(play::AcceptTeleportation {
            id: pos.teleport,
            x,
            y,
            z,
            yaw: pos.yaw,
            pitch: pos.pitch,
        }),
    );
    assert_eq!(replies.len(), 2);
    assert_eq!(&replies[0], &[0, 153, 1]);
    assert_eq!(replies[1][0], 0x1b);
    assert_eq!(&replies[1][1..], &w.data[..33]);
    assert!(outgoing(version(), S::ClientTickEnd(Empty)).is_empty());
    assert_eq!(
        outgoing(version(), S::Attack(play::Attack { id: 15 })),
        vec![vec![0x16, 15, 1, 0]]
    );
}

#[test]
fn indexed_and_direct_section_palettes_and_malformed_lengths() {
    for protocol in 767..=774 {
        let v = Version::from_status(protocol).unwrap();
        for bits in [0, 4, 15] {
            let mut w = Writer::new();
            w.i16(4096);
            w.u8(bits);
            if bits == 0 {
                w.varint(15000);
            }
            if bits == 4 {
                w.varint(2);
                w.varint(0);
                w.varint(15000);
            }
            let words = storage_len(bits, 4096);
            if protocol <= 769 {
                w.varint(words as i32);
            }
            for _ in 0..words {
                w.i64(if bits == 4 {
                    0x1111111111111111
                } else {
                    15000 * 0x200040008001
                });
            }
            w.u8(0);
            w.varint(2);
            if protocol <= 769 {
                w.varint(0);
            }
            let buffer = v.sections(&w.data, true, Some(1)).unwrap();
            let c = ChunkData {
                heightmaps: vec![],
                buffer,
                block_entities: vec![],
            };
            let sections = c.sections(1, 16, 6).unwrap();
            let mapped = v.maps().states.map(15000).unwrap();
            for index in 0..4096 {
                assert_eq!(sections[0].states.get(index), mapped);
            }
            assert_eq!(sections[0].biomes.get(42), 2);
            w.data.pop();
            assert!(v.sections(&w.data, true, Some(1)).is_err());
        }
    }
    for bad in [&[0, 0, 255][..], &[0, 0, 4, 0], &[0, 0, 0, 5, 1, 0]] {
        assert!(version().sections(bad, true, Some(1)).is_err());
    }
}

#[test]
fn legacy_light_masks_use_least_significant_bits_of_network_longs() {
    let mut w = Writer::new();
    w.long_array(&[1 << 10]);
    w.long_array(&[]);
    w.long_array(&[]);
    w.long_array(&[1]);
    w.varint(1);
    w.byte_array(&[0x97; 2048]);
    w.varint(0);
    let mut reader = Reader::new(&w.data);
    let data = super::chunks::light(&mut reader).unwrap();
    assert_eq!(reader.remaining(), 0);
    let layers = data.layers(12);
    assert_eq!(layers[10].0.as_ref().unwrap()[0], 0x97);
    assert_eq!(layers[0].1.as_ref().unwrap()[0], 0);
    assert_eq!(layers[1], (None, None));
}

#[test]
fn inventory_uses_the_peer_registry_and_old_cursor_sentinels() {
    let v = version();
    let local = v.maps().item.map(800).unwrap();
    assert_ne!(local, 800);
    let mut d = Decoder::new(v);
    let body = [255, 0, 0, 0, 2, 160, 6, 0, 0];
    let Some(C::SetCursorItem(item)) = d.decode(cb::CONTAINER_SET_SLOT, &body).unwrap() else {
        panic!()
    };
    assert_eq!(item.item, Some(Stack::new(local, 2)));
    let packet = S::SetCreativeModeSlot(play::SetCreativeModeSlot {
        slot: 36,
        item: item.item,
    });
    let sent = outgoing(v, packet);
    assert_eq!(&sent[0][1..], &[0, 36, 2, 160, 6, 0, 0]);
}

#[test]
fn only_770_allows_exact_zero_padding_after_the_dimension_sections() {
    let v = Version::from_status(770).unwrap();
    // One four-bit block palette (256 words), then 23 empty sections.
    let mut column = vec![0, 1, 4, 1, 0];
    column.resize(column.len() + 256 * 8 + 2 + 23 * 6, 0);
    let parsed = v.sections(&column, true, Some(24)).unwrap();
    assert!(v.sections(&column, true, Some(25)).is_err());
    column.extend([0; 49]);
    assert_eq!(v.sections(&column, true, Some(24)).unwrap(), parsed);
    assert!(
        Version::from_status(771)
            .unwrap()
            .sections(&column, true, Some(24))
            .is_err()
    );
    *column.last_mut().unwrap() = 1;
    assert!(v.sections(&column, true, Some(24)).is_err());
    column.pop();
    assert!(v.sections(&column, true, Some(24)).is_err());
    assert_eq!(v.sections(&[0; 6], false, Some(2)).unwrap(), [0; 4]);
}

#[test]
fn legacy_team_prefix_color_and_members_reach_the_client() {
    use horizon_world::nbt::Tag;
    // The fields on the 1.21 wire have a different order than the native writer.
    for (wire, packet) in [
        (767, 0x60),
        (768, 0x67),
        (769, 0x67),
        (770, 0x66),
        (771, 0x66),
        (772, 0x66),
        (773, 0x6b),
        (774, 0x6b),
    ] {
        let v = Version::from_status(wire).unwrap();
        let mut d = Decoder::new(v);
        assert_eq!(d.packet_id(packet), Some(cb::SET_PLAYER_TEAM));
        for mode in 0..=4 {
            let mut w = Writer::new();
            w.string("rank");
            w.i8(mode);
            let prefix = Tag::Compound(std::collections::BTreeMap::from([
                ("text".into(), Tag::String("\u{e215} ".into())),
                ("font".into(), Tag::String("test:icons".into())),
                ("color".into(), Tag::String("#55AAFF".into())),
            ]));
            if mode == 0 || mode == 2 {
                w.nbt(&Tag::String("rank".into()));
                w.i8(3);
                if wire <= 769 {
                    w.string("hideForOtherTeams");
                    w.string("pushOwnTeam");
                } else {
                    w.varint(2);
                    w.varint(3);
                }
                w.varint(if mode == 0 { 11 } else { 21 });
                w.nbt(&prefix);
                w.nbt(&Tag::String("!".into()));
            }
            if matches!(mode, 0 | 3 | 4) {
                w.varint(1);
                w.string("TestPlayer");
            }
            let Some(C::SetPlayerTeam(team)) = d.decode(cb::SET_PLAYER_TEAM, &w.data).unwrap()
            else {
                panic!("team dropped")
            };
            assert_eq!(team.method, mode);
            assert_eq!(team.name, "rank");
            if matches!(mode, 0 | 2) {
                let p = team.parameters.unwrap();
                assert_eq!(p.color, (mode == 0).then_some(11));
                assert_eq!(p.prefix, prefix);
                assert_eq!(p.suffix, Tag::String("!".into()));
                assert_eq!(
                    (p.name_tag_visibility, p.collision_rule, p.options),
                    (2, 3, 3)
                );
            } else {
                assert!(team.parameters.is_none());
            }
            if matches!(mode, 0 | 3 | 4) {
                assert_eq!(team.players, ["TestPlayer"]);
            } else {
                assert!(team.players.is_empty());
            }
            w.data.pop();
            assert!(d.decode(cb::SET_PLAYER_TEAM, &w.data).is_err());
        }
    }
}

#[test]
fn server_weapon_components_leave_the_following_slot_readable() {
    use crate::item::{Component, component::*};
    for wire in 767..=774 {
        let v = Version::from_status(wire).unwrap();
        let mut d = Decoder::new(v);
        let mut w = Writer::new();
        // Full two-slot menu. A single misread component used to lose every icon.
        w.varint(0);
        w.varint(8);
        w.varint(2);
        w.varint(1);
        w.varint(800);
        let (attribute, custom, profile, hide) = match wire {
            767 => (12, 13, 47, 15),
            768 | 769 => (13, 14, 57, 16),
            770..=773 => (13, 14, 61, 15),
            _ => (16, 17, 68, 18),
        };
        w.varint(3 + i32::from(wire >= 768));
        w.varint(0);
        w.varint(attribute);
        w.varint(1);
        w.varint(0);
        w.string("example:reach");
        w.f64(4.0);
        w.varint(0);
        w.varint(1);
        if wire < 770 {
            w.bool(false);
        }
        if wire >= 771 {
            w.varint(0);
        }
        w.varint(hide);
        if wire >= 770 {
            w.bool(true);
            w.varint(1);
            w.varint(custom);
        }
        w.varint(custom);
        if wire < 769 {
            w.varint(512);
        } else {
            w.varint(1);
            w.f32(512.0);
            w.varint(1);
            w.bool(true);
            w.varint(1);
            w.string("rare");
            w.varint(1);
            w.i32(0x55aaff);
        }
        if wire >= 768 {
            w.varint(if wire == 774 { 10 } else { 7 });
            w.string("example:weapon");
        }
        w.varint(1);
        w.varint(801);
        w.varint(1);
        w.varint(0);
        w.varint(profile);
        if wire >= 773 {
            w.u8(0);
        }
        w.bool(true);
        w.string("Icon");
        w.bool(false);
        w.varint(1);
        w.string("textures");
        w.string("fixture");
        w.bool(false);
        if wire >= 773 {
            for _ in 0..4 {
                w.bool(false);
            }
        }
        w.varint(0);
        let Some(C::ContainerSetContent(menu)) = d
            .decode(cb::CONTAINER_SET_CONTENT, &w.data)
            .unwrap_or_else(|e| panic!("{wire}: {e}"))
        else {
            panic!("dropped")
        };
        let weapon = menu.items[0].as_ref().unwrap();
        let Some(Component::CustomModelData {
            floats,
            flags,
            strings,
            colors,
        }) = weapon.component(CUSTOM_MODEL_DATA)
        else {
            panic!("model data missing")
        };
        assert_eq!(floats, &[512.0]);
        if wire >= 769 {
            assert_eq!(colors, &[0x55aaff]);
            assert_eq!(strings, &["rare"]);
            assert_eq!(flags, &[true]);
        }
        if wire >= 768 {
            assert_eq!(
                weapon.component(ITEM_MODEL),
                Some(&Component::Ident("example:weapon".into()))
            );
        }
        assert!(matches!(
            weapon.component(TOOLTIP_DISPLAY),
            Some(Component::TooltipDisplay { hide: true, .. })
        ));
        let Some(Component::Profile(icon)) = menu.items[1].as_ref().unwrap().component(PROFILE)
        else {
            panic!("profile missing")
        };
        assert_eq!(icon.name.as_deref(), Some("Icon"));
        assert_eq!(icon.properties[0].1, "fixture");
        assert!(menu.carried.is_none());
        w.data.truncate(w.data.len() - 2);
        assert!(d.decode(cb::CONTAINER_SET_CONTENT, &w.data).is_err());
    }
}

fn main() {}

#[cfg(test)]
mod loopback {
    //! Explicit localhost integration test. Start an offline, disposable creative
    //! server on loopback. Never run this against a player's saved world.
    use horizon_client::net::{self, Event, Session};
    use horizon_protocol::{
        packets::{
            configuration::ClientInformation,
            play::{self, Clientbound as C, Serverbound as S},
        },
        registry::ceil_log2,
    };
    use std::{
        path::PathBuf,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    #[ignore = "requires a disposable vanilla 1.21.x server on 127.0.0.1:25679"]
    fn vanilla_121_session() {
        let port = std::env::var("HORIZON_TEST_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(25679);
        let address = format!("127.0.0.1:{port}");
        // With an installed launch profile the server can disable status entirely.
        let version = if let Ok(id) = std::env::var("HORIZON_TEST_RELEASE") {
            use horizon_client::official_install::versions::{self, Release};
            let home = PathBuf::from(std::env::var_os("HORIZON_VERSION_TEST_HOME").unwrap());
            let release = Release::lookup(&id);
            assert_eq!(release.id, id);
            versions::activate(&home, release).unwrap();
            serde_json::json!({"name":id, "protocol":versions::active_protocol()})
        } else {
            net::ping(&address, Duration::from_secs(8)).unwrap().0["version"].clone()
        };
        assert!(matches!(version["protocol"].as_i64(), Some(767..=774)));
        let mut session = Session::connect(
            &address,
            "HorizonTest",
            None,
            ClientInformation::new(4),
            Default::default(),
            PathBuf::new(),
        );
        let deadline = Instant::now() + Duration::from_secs(70);
        let mut registries = None;
        let mut sections = 0;
        let mut chunks = 0;
        let mut confirmed = false;
        let mut inventory = false;
        // Optional extra check on a temporary world with an operator account.
        // Set slot 36, ask vanilla to count it and then clear it.
        let exercise_slots = std::env::var_os("HORIZON_TEST_CREATIVE").is_some();
        let mut item_verified = !exercise_slots;
        let mut slot_cleared = !exercise_slots;
        let mut requested = false;
        let mut count_after = None;
        let mut response = false;
        let mut batches = 0;
        let mut solid = false;
        let mut errors = Vec::new();
        while Instant::now() < deadline {
            for event in session.poll() {
                match event {
                    Event::Joined {
                        registries: data, ..
                    } => {
                        assert!(data.len("minecraft:worldgen/biome") > 0);
                        registries = Some(data);
                    }
                    Event::Disconnected { reason, .. } => {
                        panic!("{version} disconnected: {reason}. {errors:?}")
                    }
                    Event::DecodeError(err) => {
                        eprintln!("decode error {err}");
                        errors.push(err);
                    }
                    Event::Packet(packet) => match *packet {
                        C::Login(p) => {
                            let data = registries.as_ref().unwrap();
                            sections = data.dimension(p.spawn.dimension_type).sections();
                            assert!(sections > 0);
                        }
                        C::PlayerPosition(p) => {
                            let [x, y, z] = p.position;
                            session.send(S::AcceptTeleportation(play::AcceptTeleportation {
                                id: p.teleport,
                                x,
                                y,
                                z,
                                yaw: p.yaw,
                                pitch: p.pitch,
                            }));
                            session.send(S::PlayerLoaded(horizon_protocol::packets::Empty));
                            confirmed = true;
                        }
                        C::ContainerSetContent(p) if p.container == 0 => {
                            assert!(p.items.len() >= 36);
                            if requested && p.items.get(36) == Some(&None) {
                                slot_cleared = true;
                            }
                            inventory = true;
                        }
                        C::ContainerSetSlot(p) if requested && p.container == 0 && p.slot == 36 => {
                            if p.item.is_none() {
                                slot_cleared = true;
                            }
                        }
                        C::LevelChunkWithLight(p) => {
                            let biomes =
                                registries.as_ref().unwrap().len("minecraft:worldgen/biome");
                            let decoded =
                                p.chunk.sections(sections, 16, ceil_log2(biomes)).unwrap();
                            assert!(!decoded.is_empty());
                            solid |= decoded.iter().any(|s| s.states.get(0) != 0);
                            chunks += 1;
                        }
                        C::ChunkBatchFinished(p) => {
                            assert!(p.size > 0);
                            session.send(S::ChunkBatchReceived(play::ChunkBatchReceived {
                                chunks_per_tick: 4.0,
                            }));
                            batches += 1;
                            if !requested {
                                session.send(S::ChatCommand(play::ChatCommand {
                                    command: "list".into(),
                                }));
                                if exercise_slots {
                                    session.send(S::SetCreativeModeSlot(
                                        play::SetCreativeModeSlot {
                                            slot: 36,
                                            item: Some(horizon_protocol::item::Stack::new(1012, 3)),
                                        },
                                    ));
                                    // 1.21.11 can dispatch chat commands ahead
                                    // of writes queued for the game thread.
                                    count_after = Some(Instant::now() + Duration::from_secs(1));
                                }
                                requested = true;
                            }
                        }
                        C::SystemChat(p) if requested => {
                            let message =
                                horizon_protocol::text::plain(&p.content, &Default::default());
                            println!("server reply {message}");
                            response |= message.contains("commands.list");
                            // Wait for the count before clearing. Vanilla may
                            // execute the commands on separate server ticks.
                            if !item_verified && message.contains("commands.clear.test.single") {
                                item_verified = true;
                                slot_cleared = false;
                                session.send(S::ChatCommand(play::ChatCommand {
                                    command: "clear @s minecraft:diamond".into(),
                                }));
                            }
                        }
                        C::Ping(p) => session.send(S::Pong(p)),
                        _ => {}
                    },
                    _ => {}
                }
            }
            if batches >= 4 && count_after.is_some_and(|t| Instant::now() >= t) {
                count_after = None;
                session.send(S::ChatCommand(play::ChatCommand {
                    command: "clear @s minecraft:diamond 0".into(),
                }));
            }
            if confirmed
                && solid
                && inventory
                && batches >= 2
                && response
                && item_verified
                && slot_cleared
            {
                session.disconnect();
                println!(
                    "{version}: teleport confirmed, inventory received, {chunks} chunks, {batches} batches, /list response, creative slot test={exercise_slots}, decoder errors: {errors:?}"
                );
                assert!(errors.is_empty(), "{errors:?}");
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "{version} timeout: position={confirmed}, inventory={inventory}, chunks={chunks}, solid={solid}, batches={batches}, response={response}, item={item_verified}, cleared={slot_cleared}, errors={errors:?}"
        );
    }
}

//! A synthetic server ZIP, through the real overlay, HUD and item renderer.
use horizon_assets::item_model::{DisplayContext, NoEnv};
use horizon_client::{
    hud::HudAtlas,
    item_render::{ItemRenderer, NoHost, stack_view},
    item_sync, packs,
};
use horizon_protocol::{
    item::{Component, Stack, component::*},
    registry::{Builtin, Dynamic, Ids},
};
use std::{fs, io::Write};

#[test]
fn server_weapon_uses_its_own_sprites_and_tint_in_gui_and_hand() -> horizon_client::Result<()> {
    let dir = std::env::temp_dir().join(format!("turbo-server-item-{}", std::process::id()));
    let base = dir.join("base");
    fs::create_dir_all(&base)?;
    fs::write(
        base.join("items.json"),
        r#"{"minecraft:stick":{"minecraft:item_model":"minecraft:stick"}}"#,
    )?;
    let path = dir.join("pack.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path)?);
    let options = zip::write::SimpleFileOptions::default();
    for (name, data) in [
        (
            "pack.mcmeta",
            r#"{"pack":{"description":"test","pack_format":46}}"#,
        ),
        (
            "assets/minecraft/items/stick.json",
            r#"{"model":{"type":"model","model":"item/stick"}}"#,
        ),
        (
            "assets/minecraft/models/item/stick.json",
            r#"{"parent":"builtin/generated","textures":{"layer0":"item/stick"},"overrides":[
            {"predicate":{"custom_model_data":10},"model":"example:old"},
            {"predicate":{"custom_model_data":8},"model":"example:rare"},
            {"predicate":{"custom_model_data":8,"pulling":1},"model":"example:other"},
            {"predicate":{"custom_model_data":20},"model":"example:other"}]}"#,
        ),
        (
            "assets/example/items/weapon.json",
            r#"{"model":{"type":"condition","property":"custom_model_data",
            "on_true":{"type":"model","model":"example:special","tints":[{"type":"custom_model_data","default":0}]},
            "on_false":{"type":"empty"}}}"#,
        ),
        (
            "assets/example/models/special.json",
            r#"{"parent":"builtin/generated","textures":{"layer0":"minecraft:custom/weapon"}}"#,
        ),
        (
            "assets/example/models/rare.json",
            r#"{"parent":"builtin/generated","textures":{"layer0":"example:icons/rare"}}"#,
        ),
    ] {
        zip.start_file(name, options)?;
        zip.write_all(data.as_bytes())?;
    }
    for file in [
        "minecraft/textures/custom/weapon",
        "example/textures/icons/rare",
        "minecraft/textures/item/stick",
    ] {
        zip.start_file(format!("assets/{file}.png"), options)?;
        let mut png = png::Encoder::new(&mut zip, 16, 16);
        png.set_color(png::ColorType::Rgba);
        png.set_depth(png::BitDepth::Eight);
        png.write_header()?.write_image_data(&[255; 1024])?;
    }
    zip.finish()?;
    let pack = packs::server_pack_for(2, &path, (46, 0)).unwrap();
    let root = packs::resource_root(&base, &[pack], &dir.join("cache"))?;
    let atlas = HudAtlas::build_over(&root, &base)?;
    let renderer = ItemRenderer::load(&root)?;
    let mut names = vec![String::new(); 60];
    names[ITEM_MODEL as usize] = "minecraft:item_model".into();
    names[CUSTOM_MODEL_DATA as usize] = "minecraft:custom_model_data".into();
    let builtin = Builtin {
        registries: [
            (
                "minecraft:item".into(),
                Ids::from_names(vec!["minecraft:air".into(), "minecraft:stick".into()]),
            ),
            (
                "minecraft:data_component_type".into(),
                Ids::from_names(names),
            ),
        ]
        .into(),
    };
    for (custom, number, sprite) in [
        (true, 12.0, "custom/weapon"),
        (false, 12.0, "example:icons/rare"),
        (false, 7.0, "item/stick"),
    ] {
        assert!(atlas.sprites.contains_key(sprite), "missing {sprite}");
        let mut wire = Stack::new(1, 1);
        wire.added.push((
            CUSTOM_MODEL_DATA,
            Component::CustomModelData {
                floats: vec![number],
                flags: vec![true],
                strings: vec![],
                colors: vec![0x55aaff],
            },
        ));
        if custom {
            wire.added
                .push((ITEM_MODEL, Component::Ident("example:weapon".into())));
        }
        let stack = stack_view(&item_sync::from_network(
            &wire,
            &builtin,
            &Dynamic::default(),
        ));
        for context in [DisplayContext::Gui, DisplayContext::FirstPersonRightHand] {
            let state = renderer.resolve(&stack, context, None, None, 0, &NoEnv);
            assert_eq!(state.layers.len(), 1, "{sprite}");
            assert_eq!(state.layers[0].particle, sprite);
            let mut quads = Vec::new();
            state.submit(
                &renderer,
                &atlas.sprites,
                &NoHost,
                glam::Mat4::IDENTITY,
                &mut quads,
            );
            assert!(!quads.is_empty());
            if custom {
                assert_eq!(quads[0].color, 0xff55aaff);
            }
        }
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

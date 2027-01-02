//! Run the Android-relevant client modules with their own in-tree tests.
//! This small harness is independent of test-only fixtures for desktop mods.
#![allow(dead_code)]

fn main() {}

#[cfg(test)]
use horizon_client::*;

#[cfg(test)]
#[path = "../src/android_resources.rs"]
mod android_resources;
#[cfg(test)]
#[path = "../src/chunk_io.rs"]
mod chunk_io;
#[cfg(test)]
#[path = "../src/container_screen.rs"]
mod container_screen;
#[cfg(test)]
#[path = "../src/control.rs"]
mod control;
#[cfg(test)]
#[path = "../src/creative.rs"]
mod creative;
#[cfg(test)]
#[path = "../src/flatgen.rs"]
mod flatgen;
#[cfg(test)]
#[path = "../src/game_mode_switcher.rs"]
mod game_mode_switcher;
#[cfg(test)]
#[path = "../src/hotbar.rs"]
mod hotbar;
#[cfg(test)]
#[path = "../src/item_sync.rs"]
mod item_sync;
#[cfg(test)]
#[path = "../src/net.rs"]
mod net;
#[cfg(test)]
#[path = "../src/official_install.rs"]
mod official_install;
#[cfg(test)]
#[path = "../src/resource_install.rs"]
mod resource_install;
#[cfg(test)]
#[path = "smoke/server_items.rs"]
mod server_items;
#[cfg(test)]
#[path = "../src/server_packs.rs"]
mod server_packs;
#[cfg(test)]
#[path = "../src/android/settings_transfer.rs"]
mod settings_transfer;
#[cfg(test)]
#[path = "../src/ui_theme.rs"]
mod ui_theme;
#[cfg(test)]
#[path = "../src/android/version_layout.rs"]
mod version_layout;

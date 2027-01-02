//! Android launch profiles. The native engine keeps its own registries, world
//! generator and UI. A verified release JAR supplies textures and a wire version.
//! Nothing from the JAR is executed, extracted into the engine or added to the APK.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Release {
    pub id: &'static str,
    pub protocol: Option<i64>,
    pub size: u64,
    sha1: &'static str,
}

pub const NATIVE: Release = Release {
    id: horizon_core::VANILLA_VERSION,
    protocol: None,
    size: 0,
    sha1: "",
};

// Mojang release client pins. Metadata and asset indexes can be reissued.
#[rustfmt::skip]
pub const RELEASES: &[Release] = &[
    NATIVE,
    Release::new("1.21.11", 774, 31_152_600, "ba2df812c2d12e0219c489c4cd9a5e1f0760f5bd"),
    Release::new("1.21.10", 773, 30_592_168, "d3bdf582a7fa723ce199f3665588dcfe6bf9aca8"),
    Release::new("1.21.9", 773, 30_591_861, "ce92fd8d1b2460c41ceda07ae7b3fe863a80d045"),
    Release::new("1.21.8", 772, 29_525_242, "a19d9badbea944a4369fd0059e53bf7286597576"),
    Release::new("1.21.7", 772, 29_522_178, "a2db1ea98c37b2d00c83f6867fb8bb581a593e07"),
    Release::new("1.21.6", 771, 29_516_555, "740a125b83dd3447feaa3c5e891ead7fbb21ae28"),
    Release::new("1.21.5", 770, 28_984_409, "b88808bbb3da8d9f453694b5d8f74a3396f1a533"),
    Release::new("1.21.4", 769, 28_335_587, "a7e5a6024bfd3cd614625aa05629adf760020304"),
    Release::new("1.21.3", 768, 27_844_259, "6f67d19b4467240639cb2c368ffd4b94ba889705"),
    Release::new("1.21.2", 768, 27_842_947, "c7ac2d0d86f4ca416cab9064ff8a281852ad0c7b"),
    Release::new("1.21.1", 767, 26_836_906, "30c73b1c5da787909b2f73340419fdf13b9def88"),
    Release::new("1.21", 767, 26_836_080, "0e9a07b9bb3390602f977073aa12884a4ce12431"),
];

impl Release {
    const fn new(id: &'static str, protocol: i64, size: u64, sha1: &'static str) -> Self {
        Self {
            id,
            protocol: Some(protocol),
            size,
            sha1,
        }
    }

    pub fn lookup(id: &str) -> Self {
        RELEASES
            .iter()
            .copied()
            .find(|r| r.id == id)
            .unwrap_or(NATIVE)
    }

    /// Resource pack versions in the release manifests (not data pack versions).
    pub fn pack_format(self) -> (i64, i64) {
        match self.protocol {
            Some(767) => (34, 0),
            Some(768) => (42, 0),
            Some(769) => (46, 0),
            Some(770) => (55, 0),
            Some(771) => (63, 0),
            Some(772) => (64, 0),
            Some(773) => (69, 0),
            Some(774) => (75, 0),
            _ => horizon_core::version::RESOURCE_PACK_FORMAT,
        }
    }

    fn root(self, home: &Path) -> PathBuf {
        home.join(".local/horizon-versions").join(self.id)
    }

    // Only stat files on the render thread. Recheck the digests before mounting.
    pub fn downloaded(self, home: &Path) -> bool {
        if self == NATIVE {
            return super::ready(home);
        }
        let root = self.root(home);
        root.join("verified.sha1").is_file()
            && root.join("version.json").is_file()
            && root.join("asset-index.json").is_file()
            && root
                .join("client.jar")
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() == self.size)
    }

    pub fn ready(self, home: &Path) -> bool {
        super::ready(home) && (self == NATIVE || self.downloaded(home))
    }

    fn files(self, root: &Path, bytes: &[u8], checksum: &str) -> Result<[Download; 2]> {
        if format!("{:x}", Sha1::digest(bytes)) != checksum {
            return Err("Неверная контрольная сумма описания версии".into());
        }
        let manifest: Value = serde_json::from_slice(bytes)?;
        let client = Download::from(&manifest["downloads"]["client"], root.join("client.jar"))?;
        let index = Download::from(&manifest["assetIndex"], root.join("asset-index.json"))?;
        if manifest["id"] != self.id
            || client.sha1 != self.sha1
            || client.size != self.size
            || index.size == 0
            || index.size > 16 * 1024 * 1024
        {
            return Err(format!("Файлы не соответствуют Minecraft {}", self.id).into());
        }
        Ok([client, index])
    }

    fn verify_jar(self, jar: &Path) -> Result<()> {
        let zip = crate::zip::Zip::open(jar)?;
        let info: Value = serde_json::from_slice(&zip.read("version.json")?)?;
        if info["id"] != self.id
            || info["protocol_version"].as_i64() != self.protocol
            || !zip
                .names()
                .any(|name| name == "assets/minecraft/textures/block/stone.png")
        {
            return Err(format!("Неверная версия или протокол Minecraft {}", self.id).into());
        }
        Ok(())
    }

    fn verify_cached(self, root: &Path) -> Result<()> {
        let checksum = fs::read_to_string(root.join("verified.sha1"))?;
        let bytes = fs::read(root.join("version.json"))?;
        for file in self.files(root, &bytes, &checksum)? {
            let input = fs::File::open(&file.path)?;
            if input.metadata()?.len() != file.size || hash(input)? != file.sha1 {
                return Err("Повреждены файлы версии".into());
            }
        }
        Ok(())
    }

    fn install(
        self,
        root: &Path,
        report: &impl Fn(Release, InstallProgress),
        check: &impl Fn() -> Result<()>,
    ) -> Result<()> {
        check()?;
        report(self, InstallProgress::default());
        let catalog = json(CATALOG)?;
        let entry = catalog["versions"]
            .as_array()
            .and_then(|list| {
                list.iter()
                    .find(|v| v["id"] == self.id && v["type"] == "release")
            })
            .ok_or("Версия отсутствует в каталоге Mojang")?;
        let checksum = entry["sha1"].as_str().ok_or("Missing version hash")?;
        check()?;
        let bytes = metadata_bytes(entry["url"].as_str().ok_or("Missing version URL")?)?;
        self.install_manifest(root, &bytes, checksum, report, check)
    }

    fn install_manifest(
        self,
        root: &Path,
        bytes: &[u8],
        checksum: &str,
        report: &impl Fn(Release, InstallProgress),
        check: &impl Fn() -> Result<()>,
    ) -> Result<()> {
        let files = self.files(root, bytes, checksum)?;
        let total = files.iter().map(|f| f.size).sum();
        let mut done = 0;
        report(
            self,
            InstallProgress {
                stage: InstallStage::Download,
                done,
                total,
            },
        );
        for file in &files {
            file.get_tracked(check, |n| {
                done += n;
                report(
                    self,
                    InstallProgress {
                        stage: InstallStage::Download,
                        done,
                        total,
                    },
                );
            })?;
        }
        check()?;
        report(
            self,
            InstallProgress {
                stage: InstallStage::Extract,
                done,
                total,
            },
        );
        self.verify_jar(&files[0].path)?;
        let index: Value = serde_json::from_reader(fs::File::open(&files[1].path)?)?;
        if !index["objects"].is_object() {
            return Err("Неверный индекс ресурсов".into());
        }
        check()?;
        // Never expose a partially written manifest or ready marker.
        for (name, data) in [
            ("version.json", bytes),
            ("verified.sha1", checksum.as_bytes()),
        ] {
            let partial = root.join(format!("{name}.partial"));
            fs::write(&partial, data)?;
            fs::rename(partial, root.join(name))?;
        }
        report(
            self,
            InstallProgress {
                stage: InstallStage::Finalize,
                done,
                total,
            },
        );
        Ok(())
    }
}

/// Keep each completed profile, including when a later shared installation is interrupted.
pub fn prepare(
    home: &Path,
    target: Release,
    progress: impl Fn(Release, InstallProgress) + Sync,
    check: impl Fn() -> Result<()> + Sync,
) -> Result<()> {
    if target != NATIVE {
        let _guard = INSTALLATION.lock().unwrap_or_else(|e| e.into_inner());
        check()?;
        let root = target.root(home);
        if !target.downloaded(home) || target.verify_cached(&root).is_err() {
            if root.join("verified.sha1").exists() {
                fs::remove_file(root.join("verified.sha1"))?;
            }
            target.install(&root, &progress, &check)?;
        }
    }
    check()?;
    if !super::ready(home) {
        install_checked(home, |step| progress(NATIVE, step), check)?;
    }
    Ok(())
}

// The launcher and the game share a process. Scope the selection to a game session
// and freeze it while the game is running, including resource-pack reloads.
static ACTIVE: Mutex<Option<(Release, PathBuf)>> = Mutex::new(None);

pub fn activate(home: &Path, release: Release) -> Result<()> {
    deactivate();
    if release != NATIVE {
        let root = release.root(home);
        if let Err(e) = release.verify_cached(&root) {
            let _ = fs::remove_file(root.join("verified.sha1"));
            return Err(format!("{} — {e}. Нажмите «Скачать» ещё раз.", release.id).into());
        }
        *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((release, root.join("client.jar")));
    }
    Ok(())
}

pub fn deactivate() {
    *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn active_protocol() -> Option<i64> {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|(r, _)| r.protocol)
}

/// Auto can negotiate a legacy connection without a selected JAR. Retain the
/// selected patch for shared protocol IDs, otherwise use their newest patch.
pub fn for_connection(version: Option<horizon_protocol::compat::Version>) -> Release {
    let Some(version) = version else {
        return NATIVE;
    };
    let protocol = Some(i64::from(version.protocol()));
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(r, _)| *r)
        .filter(|r| r.protocol == protocol)
        .or_else(|| RELEASES.iter().copied().find(|r| r.protocol == protocol))
        .unwrap_or(NATIVE)
}

pub fn active_pack() -> Option<crate::packs::Pack> {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(r, jar)| crate::packs::version_pack(r.id, jar))
}

// The opt-in network test can run on a host behind a system HTTPS proxy.
// Keep certificate verification enabled and the Android trust store unchanged.
#[cfg(all(test, not(target_os = "android")))]
pub(crate) fn host_test_transport(builder: ureq::AgentBuilder) -> ureq::AgentBuilder {
    use ureq::rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, pem::PemObject},
    };
    let builder = builder.try_proxy_from_env(true);
    let Some(certs) = std::env::var_os("SSL_CERT_FILE") else {
        return builder;
    };
    let mut roots = RootCertStore::empty();
    let certs = CertificateDer::pem_file_iter(certs).expect("host certificate bundle");
    roots.add_parsable_certificates(certs.map(|cert| cert.unwrap()));
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    builder.tls_config(std::sync::Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{cache_home, mark_cache_install_ready};
    use super::*;
    use serde_json::json;
    use std::{cell::Cell, io::Cursor};

    #[test]
    fn exact_releases_have_unique_pins_and_supported_protocols() {
        let mut hashes = HashSet::new();
        assert_eq!(RELEASES.len(), 13);
        assert_eq!(Release::lookup("../../saves"), NATIVE);
        for (i, protocol) in [767, 767, 768, 768, 769, 770, 771, 772, 772, 773, 773, 774]
            .into_iter()
            .enumerate()
        {
            let id = if i == 0 {
                "1.21".into()
            } else {
                format!("1.21.{i}")
            };
            let r = Release::lookup(&id);
            assert_eq!(r.protocol, Some(protocol));
            assert_eq!(
                horizon_protocol::compat::Version::from_status(protocol)
                    .unwrap()
                    .protocol() as i64,
                protocol
            );
            assert_eq!(r.sha1.len(), 40);
            assert!(hashes.insert(r.sha1));
            assert!(r.size > 0);
        }
    }

    #[test]
    fn transfer_pauses_between_blocks_and_retries_do_not_inflate_progress() {
        let data = vec![5; 140_000];
        let size = data.len() as u64;
        let mut high = 0;
        let mut sent = 0;
        let events = Cell::new(0);
        let check = || {
            events.set(events.get() + 1);
            if events.get() == 2 {
                return Err("stop".into());
            }
            Ok(())
        };
        let mut partial = Vec::new();
        assert!(
            transfer(&data[..], &mut partial, size, &mut high, &check, |n| {
                sent += n
            })
            .is_err()
        );
        assert_eq!(sent, 65536);
        assert_eq!(partial.len(), 65536);
        let mut output = Vec::new();
        transfer(&data[..], &mut output, size, &mut high, &check, |n| {
            sent += n
        })
        .unwrap();
        assert_eq!(sent, size);
        assert_eq!(output, data);
        assert!(transfer(&data[..], std::io::sink(), 5, &mut high, &check, |_| {}).is_err());
    }

    #[test]
    fn profile_is_atomic_scoped_and_offline_after_install() -> Result<()> {
        let home = cache_home();
        let home = home.path();
        let mut zip = ::zip::ZipWriter::new(Cursor::new(Vec::new()));
        let stone = "assets/minecraft/textures/block/stone.png";
        let shader = "assets/minecraft/shaders/core/test.vsh";
        for (name, data) in [
            ("version.json", r#"{"id":"fixture","protocol_version":767}"#),
            (stone, "fixture texture"),
            (
                "assets/minecraft/textures/block/stone.png.mcmeta",
                "metadata",
            ),
            ("assets/minecraft/textures/gui/test.png", "ignored"),
            (shader, "ignored"),
            ("data/minecraft/tags/token.json", "ignored"),
            ("Main.class", "ignored"),
        ] {
            zip.start_file(name, ::zip::write::SimpleFileOptions::default())?;
            zip.write_all(data.as_bytes())?;
        }
        let jar = zip.finish()?.into_inner();
        let index = br#"{"objects":{}}"#;
        let sha = hash(&jar[..])?;
        let target = Release::new(
            "fixture",
            767,
            jar.len() as u64,
            Box::leak(sha.into_boxed_str()),
        );
        let root = target.root(home);
        fs::create_dir_all(&root)?;
        fs::write(root.join("client.jar"), &jar)?;
        fs::write(root.join("asset-index.json"), index)?;
        let manifest = serde_json::to_vec(&json!({
            "id":target.id,
            "downloads":{"client":{"sha1":target.sha1, "url":"https://piston-data.mojang.com/client.jar","size":target.size}},
            "assetIndex":{"url":"https://piston-meta.mojang.com/index", "sha1":hash(&index[..])?, "size":index.len()}
        }))?;
        let digest = hash(&manifest[..])?;
        assert!(target.files(&root, &manifest, "mismatch").is_err());
        assert!(RELEASES[1].files(&root, &manifest, &digest).is_err());
        assert!(
            Release {
                protocol: Some(768),
                ..target
            }
            .verify_jar(&root.join("client.jar"))
            .is_err()
        );
        let done = Cell::new(0);
        let report = |r, p: InstallProgress| {
            assert_eq!(target, r);
            if p.stage == InstallStage::Download {
                done.set(p.done);
            }
        };
        let cancel = || {
            if done.get() > 0 {
                Err("stop".into())
            } else {
                Ok(())
            }
        };
        assert!(
            target
                .install_manifest(&root, &manifest, &digest, &report, &cancel)
                .is_err()
        );
        assert!(!target.downloaded(home));
        target.install_manifest(&root, &manifest, &digest, &report, &|| Ok(()))?;
        assert_eq!(done.get(), target.size + index.len() as u64);
        assert!(target.downloaded(home));
        assert!(!target.ready(home));
        mark_cache_install_ready(home);
        assert!(target.ready(home));
        prepare(home, target, |_, _| panic!("already installed"), || Ok(()))?;
        assert!(active_protocol().is_none());
        activate(home, target)?;
        assert_eq!(active_protocol(), Some(767));
        assert_eq!(
            for_connection(horizon_protocol::compat::Version::from_status(767)),
            target
        );
        assert_eq!(
            for_connection(horizon_protocol::compat::Version::from_status(769)).id,
            "1.21.4"
        );
        assert_eq!(for_connection(None), NATIVE);
        let base = home.join("base");
        fs::create_dir_all(base.join("assets/minecraft/textures/block"))?;
        fs::create_dir_all(base.join("assets/minecraft/shaders/core"))?;
        fs::write(base.join(stone), "base")?;
        fs::write(base.join(shader), "base shader")?;
        let view =
            crate::packs::resource_root(&base, &[active_pack().unwrap()], &home.join("overlay"))?;
        assert_eq!(fs::read_to_string(view.join(stone))?, "fixture texture");
        assert_eq!(
            fs::read_to_string(view.join(format!("{stone}.mcmeta")))?,
            "metadata"
        );
        assert_eq!(fs::read_to_string(view.join(shader))?, "base shader");
        assert!(!view.join("assets/minecraft/textures/gui/test.png").exists());
        assert!(!view.join("Main.class").exists());
        assert!(!view.join("data/minecraft/tags/token.json").exists());
        activate(home, NATIVE)?;
        assert!(active_protocol().is_none() && active_pack().is_none());
        // A same-size edit is invisible to the quick launcher check.
        fs::write(root.join("client.jar"), vec![0; jar.len()])?;
        assert!(activate(home, target).is_err());
        assert!(!target.ready(home));
        assert!(super::super::ready(home));
        assert!(home.join("saves/keep").is_file());
        Ok(())
    }

    #[test]
    #[ignore = "downloads one release into a temporary directory from Mojang"]
    fn check_mojang_download() -> Result<()> {
        let home = cache_home();
        let home = home.path();
        mark_cache_install_ready(home);
        let release = Release::lookup("1.21.1");
        let bytes = AtomicU64::new(0);
        prepare(
            home,
            release,
            |part, step| {
                assert_eq!(part, release);
                if step.stage == InstallStage::Download {
                    assert!(bytes.swap(step.done, Ordering::Relaxed) <= step.done);
                    assert!(step.done <= step.total);
                }
            },
            || Ok(()),
        )?;
        assert!(bytes.load(Ordering::Relaxed) > release.size);
        assert!(release.ready(home));
        release.verify_cached(&release.root(home))?;
        prepare(
            home,
            release,
            |_, _| panic!("unnecessary second transfer"),
            || Ok(()),
        )?;
        Ok(())
    }

    #[cfg(not(feature = "audio"))]
    #[test]
    #[ignore = "downloads the common files, controls and 1.21.1 into a fresh test directory"]
    fn check_fresh_install() -> Result<()> {
        let home = PathBuf::from(std::env::var("HORIZON_FRESH_TEST_HOME")?);
        assert!(home.join("engine-data.zip").is_file());
        assert!(!super::super::ready(&home));
        let target = Release::lookup("1.21.1");
        let last = Mutex::new(None);
        prepare(
            &home,
            target,
            |r, step| {
                let mut previous = last.lock().unwrap();
                let state = (r.id, step.stage);
                if *previous != Some(state) {
                    println!("{} {:?}, total {}", r.id, step.stage, step.total);
                    *previous = Some(state);
                }
            },
            || Ok(()),
        )?;
        assert!(target.ready(&home));
        target.verify_cached(&target.root(&home))?;
        let root = home.join(".local/horizon-client").join(NATIVE.id);
        assert!(
            root.join("assets/minecraft/textures/gui/bedrock/LICENSE.md")
                .is_file()
        );
        assert!(root.join("worldgen/biomes.json").is_file());
        // Mount the real archive over the installed shared resources, including a cache hit.
        let jar = target.root(&home).join("client.jar");
        let pack = crate::packs::version_pack(target.id, &jar);
        let texture = "assets/minecraft/textures/block/stone.png";
        let bytes = crate::zip::Zip::open(&jar)?.read(texture)?;
        for _ in 0..2 {
            let mounted = crate::packs::resource_root(
                &root,
                std::slice::from_ref(&pack),
                &home.join("overlay"),
            )?;
            assert_eq!(fs::read(mounted.join(texture))?, bytes);
            assert!(mounted.join("worldgen/biomes.json").is_file());
        }
        prepare(
            &home,
            target,
            |_, _| panic!("unnecessary second transfer"),
            || Ok(()),
        )?;
        Ok(())
    }

    #[test]
    #[ignore = "requires an external installation directory with official release files"]
    fn check_installed_releases() -> Result<()> {
        let home = PathBuf::from(std::env::var("HORIZON_VERSION_TEST_HOME")?);
        for &r in &RELEASES[1..] {
            let root = r.root(&home);
            r.verify_cached(&root)?;
            r.verify_jar(&root.join("client.jar"))?;
            println!("{} checked", r.id);
        }
        Ok(())
    }
}

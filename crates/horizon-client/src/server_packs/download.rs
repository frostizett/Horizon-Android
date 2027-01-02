//! Server pack downloads into the game directory's `downloads/` cache, as
//! vanilla keeps it (`DownloadQueue`, `HttpUtil.downloadFile`,
//! `DownloadCacheCleaner`): `downloads/<pack id>/<SHA-1 of the file>`, one
//! batch at a time on a thread of its own, every download logged in
//! `downloads/log.json`, and the cache cut to its 20 newest files on start.
use super::{Batch, Request};
use sha1::{Digest, Sha1};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, Sender, channel},
    time::SystemTime,
};

/// `DownloadedPackSource`'s MAX_PACK_SIZE_BYTES (250 MiB).
pub const MAX_SIZE: u64 = 262_144_000;
/// `DownloadQueue.MAX_KEPT_PACKS`.
const MAX_KEPT: usize = 20;
/// Longest wait for a connection, and for any one read from the server. The
/// queue runs batches on one thread, so a server that accepts the connection
/// and then goes silent would otherwise hold the pack screen forever.
const NET_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// `createDownloadHeaders`: who is downloading, with which game.
pub fn headers(name: &str, uuid: u128) -> Vec<(&'static str, String)> {
    headers_for(name, uuid, crate::official_install::versions::NATIVE)
}

/// Keep HTTP and overlay selection on the same release as the handshake.
pub fn headers_for(
    name: &str,
    uuid: u128,
    release: crate::official_install::versions::Release,
) -> Vec<(&'static str, String)> {
    let (major, minor) = release.pack_format();
    let pack_format = if major <= 64 {
        major.to_string()
    } else {
        format!("{major}.{minor}")
    };
    let version = release.id;
    let version_id = if release.protocol.is_none() {
        horizon_core::version::VERSION_ID
    } else {
        version
    };
    vec![
        ("X-Minecraft-Username", name.to_owned()),
        ("X-Minecraft-UUID", format!("{uuid:032x}")),
        ("X-Minecraft-Version", version.to_owned()),
        ("X-Minecraft-Version-ID", version_id.to_owned()),
        ("X-Minecraft-Pack-Format", pack_format),
        ("User-Agent", format!("Minecraft Java/{version}")),
        // HttpURLConnection adds these even when they aren't in the game map.
        ("Accept", "*/*".into()),
        ("Connection", "keep-alive".into()),
    ]
}

/// Only fixed categories leave the network worker. Responses can echo the
/// complete request including a temporary download token or the player's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadRequest {
    Unknown,
    Expired,
    Version,
    Profile,
    Address,
}

impl BadRequest {
    fn from_response(response: ureq::Response) -> Self {
        // Read at most one small buffer, and only from a bounded error body.
        let len = response
            .header("Content-Length")
            .and_then(|v| v.parse::<usize>().ok());
        if !matches!(len, Some(1..=8192)) {
            return Self::Unknown;
        }
        let mut bytes = [0; 2048];
        let count = response.into_reader().read(&mut bytes).unwrap_or(0);
        let text = String::from_utf8_lossy(&bytes[..count]).to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
        if has(&["expired", "истек", "просроч"]) {
            Self::Expired
        } else if has(&[
            "unsupported version",
            "invalid version",
            "minecraft-version",
            "pack format",
            "pack_format",
            "верси",
        ]) {
            Self::Version
        } else if has(&["uuid", "username", "player name", "player id"]) {
            Self::Profile
        } else if has(&[
            "invalid url",
            "invalid request target",
            "invalid uri",
            "malformed url",
            "bad query",
            "invalid parameter",
        ]) {
            Self::Address
        } else {
            Self::Unknown
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Expired => "HTTP 400 • ссылка истекла",
            Self::Version => "HTTP 400 • версия",
            Self::Profile => "HTTP 400 • профиль",
            Self::Address => "HTTP 400 • адрес",
            Self::Unknown => "HTTP 400 • 2 попытки",
        }
    }
}

/// `HttpUtil.DownloadProgressListener`, on the channel a batch was given.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Progress {
    /// `requestStart`: the batch's next request begins.
    RequestStart,
    /// Retry this same request. It is still one pack in the batch.
    Retrying400,
    /// `downloadStart`: the response came, with its Content-Length if it
    /// said one.
    DownloadStart(Option<u64>),
    /// `downloadedBytes`: what this request has written so far.
    Bytes(u64),
    /// `requestFinished`: whether it succeeded.
    RequestFinished(Result<(), Failure>),
}

/// URL-free diagnostics. The server may use a signed path or query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Http(u16),
    RejectedTwice(BadRequest),
    ErrorPage,
    Network(ureq::ErrorKind),
    Io(io::ErrorKind),
    TooLarge,
    HashMismatch,
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::FileTooLarge => Self::TooLarge,
            kind => Self::Io(kind),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(code) => write!(f, "HTTP {code}"),
            Self::RejectedTwice(hint) => write!(f, "HTTP 400 twice ({hint:?})"),
            Self::ErrorPage => f.write_str("Received an error page instead of a ZIP"),
            Self::Network(kind) => write!(f, "network: {kind:?}"),
            Self::Io(kind) => write!(f, "I/O: {kind:?}"),
            Self::TooLarge => f.write_str("Filesize is bigger than maximum allowed"),
            Self::HashMismatch => {
                f.write_str("Hash of downloaded file did not match requested SHA-1")
            }
        }
    }
}

type Job = (Vec<Request>, Vec<(&'static str, String)>, Sender<Progress>);

/// `DownloadQueue`: batches download in order, on one thread.
pub struct Queue {
    jobs: Sender<Job>,
    done: Receiver<Batch>,
}
impl Queue {
    pub fn open(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        vacuum(&dir, MAX_KEPT);
        let (jobs, todo) = channel::<Job>();
        let (finished, done) = channel();
        std::thread::Builder::new()
            .name("download-queue".into())
            .spawn(move || {
                for (requests, headers, progress) in todo {
                    if finished
                        .send(run(&dir, &requests, &headers, &progress))
                        .is_err()
                    {
                        break;
                    }
                }
            })?;
        Ok(Self { jobs, done })
    }
    pub fn download(
        &self,
        requests: Vec<Request>,
        headers: Vec<(&'static str, String)>,
        progress: Sender<Progress>,
    ) {
        let _ = self.jobs.send((requests, headers, progress));
    }
    /// The batches finished since the last call.
    pub fn finished(&self) -> Vec<Batch> {
        self.done.try_iter().collect()
    }
}

/// `DownloadQueue.runDownload`: each pack into `<dir>/<id>/`, logged.
fn run(
    dir: &Path,
    requests: &[Request],
    headers: &[(&'static str, String)],
    progress: &Sender<Progress>,
) -> Batch {
    let mut batch = Batch::default();
    for request in requests {
        let id = horizon_protocol::crypto::uuid_string(request.id);
        let _ = progress.send(Progress::RequestStart);
        let result = download_file_within(
            &dir.join(&id),
            request,
            headers,
            MAX_SIZE,
            progress,
            NET_TIMEOUT,
        );
        let _ = progress.send(Progress::RequestFinished(
            result.as_ref().map(|_| ()).map_err(|e| *e),
        ));
        // Keep signed URLs out of both the cache log and exported diagnostics.
        let mut entry = vec![
            ("id", serde_json::Value::from(id)),
            (
                "time",
                chrono::Utc::now()
                    .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
                    .into(),
            ),
        ];
        if let Some(sha1) = &request.sha1 {
            entry.push(("hash", sha1.as_str().into()));
        }
        entry.push(match &result {
            Ok(path) => match fs::metadata(path) {
                Ok(meta) => {
                    log::info!("Horizon: server pack ready ({} bytes)", meta.len());
                    let name = path.strip_prefix(dir).unwrap_or(path);
                    let name = name.to_string_lossy().replace('\\', "/");
                    (
                        "file",
                        serde_json::json!({"name": name, "size": meta.len()}),
                    )
                }
                Err(_) => ("error", "no_access".into()),
            },
            Err(e) => {
                log::error!("Horizon: server pack download failed: {e}");
                ("error", e.to_string().into())
            }
        });
        if let Err(e) = append_log(&dir.join("log.json"), &entry) {
            log::error!("Horizon: failed to log server pack download: {e}");
        }
        match result {
            Ok(path) => batch.downloaded.push((request.id, path)),
            Err(_) => batch.failed.push(request.id),
        }
    }
    batch
}

/// `JsonEventLog.write`: one JSON object a line, as Gson writes it (with
/// its HTML escaping).
fn append_log(path: &Path, entry: &[(&str, serde_json::Value)]) -> io::Result<()> {
    let fields: Vec<String> = entry
        .iter()
        .map(|(k, v)| format!("{}:{v}", serde_json::Value::from(*k)))
        .collect();
    let mut line = String::new();
    for c in format!("{{{}}}", fields.join(",")).chars() {
        match c {
            '<' | '>' | '&' | '=' | '\'' => line.push_str(&format!("\\u{:04x}", c as u32)),
            c => line.push(c),
        }
    }
    line.push('\n');
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

fn sha1_of(path: &Path) -> io::Result<String> {
    let mut hasher = Sha1::new();
    io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    Ok(hex(&hasher.finalize()))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
/// `checkExistingFile`: the file is there with that hash.
fn matches(path: &Path, sha1: &str) -> bool {
    path.exists() && sha1_of(path).is_ok_and(|actual| actual == sha1)
}
/// `updateModificationTime`: used now, so the cleaner keeps it longest.
fn touch(path: &Path) {
    let _ = fs::File::options()
        .append(true)
        .open(path)
        .and_then(|f| f.set_modified(SystemTime::now()));
}

/// Start with the vanilla request. Some file endpoints reject game-specific
/// metadata. On a plain 400, try one file GET with the same signed URL and
/// User-Agent. Never retry authentication failures, throttling or a bad hash.
fn get_pack(
    request: &Request,
    headers: &[(&'static str, String)],
    timeout: std::time::Duration,
    progress: &Sender<Progress>,
) -> Result<ureq::Response, Failure> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(timeout)
        .timeout_read(timeout)
        .build();
    let get = |plain: bool| {
        let mut call = agent.get(&request.url);
        for (name, value) in headers {
            if plain && name.starts_with("X-Minecraft-") {
                continue;
            }
            call = call.set(name, value);
        }
        if plain {
            call = call
                .set(
                    "Accept",
                    "application/zip, application/octet-stream, */*;q=0.1",
                )
                .set("Connection", "close");
        }
        call.call()
    };
    let result = match get(false) {
        Err(ureq::Error::Status(400, response))
            if headers.iter().any(|(key, _)| *key == "X-Minecraft-Version")
                && response.header("Retry-After").is_none()
                && response.header("WWW-Authenticate").is_none() =>
        {
            drop(response);
            let _ = progress.send(Progress::Retrying400);
            log::info!("Horizon: pack HTTP 400, retrying once without game metadata");
            match get(true) {
                Err(ureq::Error::Status(400, second)) => {
                    return Err(Failure::RejectedTwice(BadRequest::from_response(second)));
                }
                other => other,
            }
        }
        other => other,
    };
    match result {
        Ok(response) if response.status() == 200 => Ok(response),
        Ok(response) => Err(Failure::Http(response.status())),
        Err(ureq::Error::Status(code, _)) => Err(Failure::Http(code)),
        Err(ureq::Error::Transport(error)) => Err(Failure::Network(error.kind())),
    }
}

/// `HttpUtil.downloadFile`: into `<dir>/<SHA-1>`. With a hash the cached file
/// is used when it matches, and a download that does not is an error;
/// without one the file is named after the hash of what came.
pub fn download_file(
    dir: &Path,
    request: &Request,
    headers: &[(&'static str, String)],
    max_size: u64,
    progress: &Sender<Progress>,
) -> Result<PathBuf, String> {
    download_file_within(dir, request, headers, max_size, progress, NET_TIMEOUT)
        .map_err(|e| e.to_string())
}
/// `download_file` with the connect and read timeout given.
fn download_file_within(
    dir: &Path,
    request: &Request,
    headers: &[(&'static str, String)],
    max_size: u64,
    progress: &Sender<Progress>,
    timeout: std::time::Duration,
) -> Result<PathBuf, Failure> {
    let target = request.sha1.as_ref().map(|sha1| dir.join(sha1));
    if let (Some(target), Some(sha1)) = (&target, &request.sha1) {
        if matches(target, sha1) {
            log::info!("Horizon: returning cached file since actual hash matches requested");
            touch(target);
            return Ok(target.clone());
        }
        if target.exists() {
            log::warn!(
                "Horizon: existing file {} not found or had mismatched hash",
                target.display()
            );
        }
        fs::remove_file(target).or_else(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(e)
            }
        })?;
    }
    let response = get_pack(request, headers, timeout, progress)?;
    let gzip = response
        .header("Content-Encoding")
        .is_some_and(|s| s.eq_ignore_ascii_case("gzip"));
    let size = response
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok());
    fs::create_dir_all(dir)?;
    // Content-Length describes the compressed HTTP body. The limit and hash
    // also apply to the decoded ZIP, and progress must count the same bytes.
    let _ = progress.send(Progress::DownloadStart(if gzip { None } else { size }));
    if let Some(size) = size
        && size > max_size
    {
        return Err(Failure::TooLarge);
    }
    let mut input: Box<dyn Read> = if gzip {
        Box::new(flate2::read::GzDecoder::new(response.into_reader()))
    } else {
        response.into_reader()
    };
    let mut report = |written: u64| {
        let _ = progress.send(Progress::Bytes(written));
    };
    // Expose only complete, verified files in the cache. An interrupted or
    // mismatched transfer must never replace a pack that is still in use.
    let tmp = dir.join(format!("download{:016x}.tmp", rand_suffix()));
    let result = (|| {
        let actual = save_hashed(&mut input, &tmp, max_size, &mut report)?;
        if let Some(expected) = &request.sha1
            && &actual != expected
        {
            return Err(Failure::HashMismatch);
        }
        // A CDN can return an HTML login or a JSON error with HTTP 200.
        // Never cache these or tell the game to mount them as ZIP archives.
        if request.sha1.is_none() {
            let mut prefix = [0; 128];
            let count = fs::File::open(&tmp)?.read(&mut prefix)?;
            let start = prefix[..count]
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&prefix[..count]);
            if start
                .trim_ascii_start()
                .first()
                .is_none_or(|b| matches!(b, b'<' | b'{' | b'['))
            {
                return Err(Failure::ErrorPage);
            }
        }
        let path = dir.join(&actual);
        if matches(&path, &actual) {
            touch(&path);
        } else {
            fs::rename(&tmp, &path)?;
        }
        Ok(path)
    })();
    let _ = fs::remove_file(&tmp);
    result
}
fn rand_suffix() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(std::time::Instant::now())
}
/// `downloadAndHash`: write what comes, at most `max_size` bytes.
fn save_hashed(
    input: &mut dyn Read,
    path: &Path,
    max_size: u64,
    progress: &mut dyn FnMut(u64),
) -> io::Result<String> {
    let mut out = fs::File::create(path)?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 8196];
    let mut read_so_far = 0u64;
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        read_so_far += n as u64;
        progress(read_so_far);
        if read_so_far > max_size {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        out.write_all(&buffer[..n])?;
        hasher.update(&buffer[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// `DownloadCacheCleaner.vacuumCacheDir`: keep the `max_files` files most
/// worth keeping (in the pack folders: the newest, and one per pack before a
/// second of any), then drop the folders left empty.
pub fn vacuum(dir: &Path, max_files: usize) {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() && path.parent() != Some(dir) {
                let time = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((path, time));
            }
        }
    }
    let Some(remove) = files.len().checked_sub(max_files).filter(|n| *n > 0) else {
        return;
    };
    // Newest first, then each file's rank in its folder (0 for a folder's
    // newest), reversed, and stably sorted by rank, highest first.
    files.sort_by_key(|f| std::cmp::Reverse(f.1));
    let mut counts = std::collections::HashMap::<PathBuf, usize>::new();
    let mut ranked: Vec<(PathBuf, usize)> = files
        .into_iter()
        .map(|(path, _)| {
            let count = counts
                .entry(path.parent().unwrap_or(dir).to_path_buf())
                .or_default();
            let rank = *count;
            *count += 1;
            (path, rank)
        })
        .collect();
    ranked.reverse();
    ranked.sort_by_key(|f| std::cmp::Reverse(f.1));
    let mut emptied = std::collections::HashSet::new();
    for (path, rank) in ranked.into_iter().take(remove) {
        match fs::remove_file(&path) {
            Ok(()) if rank == 0 => {
                emptied.insert(path.parent().unwrap_or(dir).to_path_buf());
            }
            Ok(()) => {}
            Err(e) => log::warn!(
                "Horizon: failed to delete cache file {}: {e}",
                path.display()
            ),
        }
    }
    emptied.remove(dir);
    for d in emptied {
        let _ = fs::remove_dir(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A one-shot HTTP server answering `status` with `body`; the request it got.
    fn serve(status: &str, body: Vec<u8>) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/pack.zip", listener.local_addr().unwrap());
        let status = status.to_owned();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.ends_with(b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                request.extend_from_slice(&buf[..n]);
            }
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        (url, handle)
    }
    fn sha1(bytes: &[u8]) -> String {
        hex(&Sha1::digest(bytes))
    }
    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("horizon-packs-{:016x}", rand_suffix()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn offline_263_get_matches_java_25_and_preserves_the_signed_query() {
        let dir = scratch();
        let (url, server) = serve("200 OK", b"test".to_vec());
        let target = "/packs/base%2fitem.zip?test=a%2Bb%3D&h=A+B%26C&z=2&z=1";
        let url = format!("{}{target}", &url[..url.rfind('/').unwrap()]);
        let request = Request {
            id: 1,
            url,
            sha1: None,
        };
        let uuid = horizon_protocol::crypto::offline_uuid("Alex123");
        download_file(
            &dir,
            &request,
            &headers("Alex123", uuid),
            MAX_SIZE,
            &channel().0,
        )
        .unwrap();
        let sent = server.join().unwrap();
        // Captured from Java 25's HttpURLConnection with the 26.3 headers.
        assert_eq!(
            sent.lines().next(),
            Some(format!("GET {target} HTTP/1.1").as_str())
        );
        for header in [
            "X-Minecraft-Username: Alex123",
            "X-Minecraft-UUID: 00e3cd56cea23d56b7613cbc6c9be7f1",
            "X-Minecraft-Version: 26.3",
            "X-Minecraft-Version-ID: 26.3",
            "X-Minecraft-Pack-Format: 97.1",
            "User-Agent: Minecraft Java/26.3",
            "Accept: */*",
            "Connection: keep-alive",
        ] {
            assert_eq!(sent.lines().filter(|l| *l == header).count(), 1, "{sent}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    /// One CDN path, two independent GETs. The link is opaque to the client.
    fn rejecting_cdn(
        second: &'static str,
        extra: &'static str,
        body: Vec<u8>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/a%2fb.zip?ticket=redacted%2B%3D&dup=a&dup=b",
            listener.local_addr().unwrap()
        );
        let task = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, headers, data) in [
                ("400 Bad Request", "", b"bad metadata".as_slice()),
                (second, extra, body.as_slice()),
            ] {
                let (mut client, _) = listener.accept().unwrap();
                client
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut buf = [0; 512];
                    let n = client.read(&mut buf).unwrap();
                    assert_ne!(n, 0);
                    request.extend_from_slice(&buf[..n]);
                }
                requests.push(String::from_utf8(request).unwrap());
                write!(
                    client,
                    "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                )
                .unwrap();
                let _ = client.write_all(data);
            }
            requests
        });
        (url, task)
    }

    #[test]
    fn one_400_retry_preserves_the_link_checks_decoded_bytes_and_mounts_the_pack() {
        use crate::server_packs::{Prompt, ServerPacks, action};
        let dir = scratch();
        let mut zip = ::zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (name, data) in [
            (
                "Pack/pack.mcmeta",
                r#"{"pack":{"description":"test","pack_format":34},"overlays":{"entries":[{"directory":"new","min_format":97,"max_format":97}]}}"#,
            ),
            ("Pack/assets/example/textures/item/test.png", "legacy"),
            ("Pack/new/assets/example/textures/item/test.png", "new"),
        ] {
            zip.start_file(name, ::zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&bytes).unwrap();
        let (url, srv) =
            rejecting_cdn("200 OK", "Content-Encoding: gzip\r\n", gz.finish().unwrap());
        let mut state = ServerPacks::default();
        state.connect(Prompt::Pending);
        state.allow();
        state.push(7, &url, Some(sha1(&bytes)));
        let tick = state.tick();
        let (send, receive) = channel();
        let batch = run(&dir, &tick.download, &headers("Alex123", 0x1234), &send);
        let requests = srv.join().unwrap();
        assert_eq!(requests[0].lines().next(), requests[1].lines().next());
        assert!(requests[0].contains("X-Minecraft-Username: Alex123"));
        assert!(!requests[1].contains("X-Minecraft-"));
        assert!(requests[1].contains("User-Agent: Minecraft Java/26.3"));
        assert!(requests[1].contains("ticket=redacted%2B%3D&dup=a&dup=b"));
        let events: Vec<_> = receive.try_iter().collect();
        assert!(matches!(
            events.as_slice(),
            [
                Progress::RequestStart,
                Progress::Retrying400,
                Progress::DownloadStart(None),
                ..,
                Progress::RequestFinished(Ok(()))
            ]
        ));
        assert_eq!(fs::read(&batch.downloaded[0].1).unwrap(), bytes);
        state.downloaded(batch);
        let load = state.tick().reload.unwrap();
        let pack = crate::packs::checked_server_pack(7, &load[0].1, (97, 1)).unwrap();
        let vanilla = dir.join("base");
        fs::create_dir_all(vanilla.join("assets")).unwrap();
        let root = crate::packs::resource_root(&vanilla, &[pack], &dir.join("cache")).unwrap();
        assert_eq!(
            fs::read(root.join("assets/example/textures/item/test.png")).unwrap(),
            b"new"
        );
        state.reloaded(true);
        assert_eq!(
            state.take_replies(),
            [
                (7, action::ACCEPTED),
                (7, action::DOWNLOADED),
                (7, action::SUCCESSFULLY_LOADED)
            ]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn persistent_400_is_not_a_reload_and_cannot_leak_the_url_or_player() {
        use crate::server_packs::{Prompt, ServerPacks, action};
        let dir = scratch();
        let (url, server) = rejecting_cdn(
            "400 Bad Request",
            "",
            b"URL expired, ticket=redacted, player Alex123".to_vec(),
        );
        let mut state = ServerPacks::default();
        state.connect(Prompt::Allowed);
        state.push(8, &url, None);
        let (tx, rx) = channel();
        let batch = run(&dir, &state.tick().download, &headers("Alex123", 1), &tx);
        assert_eq!(server.join().unwrap().len(), 2);
        assert_eq!(
            rx.try_iter().last(),
            Some(Progress::RequestFinished(Err(Failure::RejectedTwice(
                BadRequest::Expired
            ))))
        );
        state.downloaded(batch);
        assert!(state.tick().reload.is_none());
        assert_eq!(
            state.take_replies(),
            [(8, action::ACCEPTED), (8, action::FAILED_DOWNLOAD)]
        );
        let log = fs::read_to_string(dir.join("log.json")).unwrap();
        assert!(log.contains("400 twice"));
        for sensitive in ["redacted", "ticket", "Alex123", "127.0.0.1", "URL expired"] {
            assert!(!log.contains(sensitive));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_retries_for_access_errors_and_no_error_pages_in_the_cache() {
        let root = scratch();
        let dir = root.join("cache");
        for (status, expected) in [
            ("401 Unauthorized", Failure::Http(401)),
            ("403 Forbidden", Failure::Http(403)),
            ("429 Too Many Requests", Failure::Http(429)),
            ("200 OK", Failure::ErrorPage),
            ("206 Partial Content", Failure::Http(206)),
        ] {
            let (url, srv) = serve(status, b"\xef\xbb\xbf  <!doctype html>".to_vec());
            let (tx, rx) = channel();
            let req = Request {
                id: 1,
                url,
                sha1: None,
            };
            assert_eq!(
                download_file_within(&dir, &req, &headers("Alex", 1), MAX_SIZE, &tx, NET_TIMEOUT),
                Err(expected)
            );
            srv.join().unwrap();
            assert!(!rx.try_iter().any(|e| e == Progress::Retrying400));
            assert!(!dir.exists() || fs::read_dir(&dir).unwrap().next().is_none());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retry_cannot_skip_integrity_or_expansion_limits() {
        let root = scratch();
        for (limit, expected) in [(4096, Failure::HashMismatch), (512, Failure::TooLarge)] {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gz.write_all(&[1; 2048]).unwrap();
            let (url, srv) =
                rejecting_cdn("200 OK", "Content-Encoding: gzip\r\n", gz.finish().unwrap());
            let req = Request {
                id: 1,
                url,
                sha1: Some(sha1(b"expected")),
            };
            assert_eq!(
                download_file_within(
                    &root,
                    &req,
                    &headers("Alex", 1),
                    limit,
                    &channel().0,
                    NET_TIMEOUT
                ),
                Err(expected)
            );
            srv.join().unwrap();
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn release_headers_match_the_connection() {
        let formats = [
            "97.1", "75.0", "69.0", "69.0", "64", "64", "63", "55", "46", "42", "42", "34", "34",
        ];
        let releases = crate::official_install::versions::RELEASES;
        assert_eq!(formats.len(), releases.len());
        for (&release, format) in releases.iter().zip(formats) {
            let headers = headers_for("Alex", 0xab, release);
            let get = |name| headers.iter().find(|h| h.0 == name).unwrap().1.as_str();
            assert_eq!(get("X-Minecraft-Pack-Format"), format);
            assert_eq!(get("X-Minecraft-Version"), release.id);
            assert_eq!(get("X-Minecraft-Version-ID"), release.id);
            assert_eq!(get("User-Agent"), format!("Minecraft Java/{}", release.id));
        }
    }

    #[test]
    fn accepted_multiversion_pack_mounts_the_right_overlay_on_cache_hits() {
        use crate::official_install::versions::{NATIVE, Release};
        use crate::server_packs::{Prompt, ServerPacks, action};
        let dir = scratch();
        let base = dir.join("base");
        fs::create_dir_all(base.join("assets/minecraft/font")).unwrap();
        let mut zip = ::zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (name, data) in [
            (
                "pack.mcmeta",
                r#"{"pack":{"pack_format":46,"description":"test"},"overlays":{"entries":[
                {"formats":46,"directory":"legacy"},
                {"min_format":[97,0],"max_format":[97,1],"directory":"current"}]}}"#,
            ),
            ("assets/example/textures/gui/hotbar.png", "common"),
            ("legacy/assets/example/textures/font/badges.png", "legacy"),
            ("current/assets/example/textures/font/badges.png", "current"),
            (
                "legacy/assets/example/font/badges.json",
                concat!(
                    "\u{feff}",
                    r#"{"providers":[{"type":"space","advances":{"a":1}}]}"#
                ),
            ),
            (
                "current/assets/example/font/badges.json",
                r#"{"providers":[{"type":"space","advances":{"a":2}}]}"#,
            ),
        ] {
            zip.start_file(name, ::zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        let body = zip.finish().unwrap().into_inner();
        let hash = sha1(&body);
        let (url, server) = serve("200 OK", body);
        let legacy = Release::lookup("1.21.4");
        for (release, expected, width) in [
            (legacy, "legacy", 1),
            (NATIVE, "current", 2),
            (legacy, "legacy", 1),
        ] {
            let mut state = ServerPacks::default();
            state.connect(Prompt::Pending);
            state.allow();
            state.push(7, &url, Some(hash.clone()));
            let tick = state.tick();
            assert!(tick.reload.is_none());
            assert_eq!(state.take_replies(), [(7, action::ACCEPTED)]);
            let headers = headers_for("Alex", 0xab, release);
            state.downloaded(run(
                &dir.join("downloads"),
                &tick.download,
                &headers,
                &channel().0,
            ));
            assert_eq!(state.take_replies(), [(7, action::DOWNLOADED)]);
            let reload = state.tick().reload.unwrap();
            let pack =
                crate::packs::server_pack_for(7, &reload[0].1, release.pack_format()).unwrap();
            assert_eq!(pack.overlays, [expected]);
            let root = crate::packs::resource_root(&base, &[pack], &dir.join("cache")).unwrap();
            let assets = root.join("assets/example");
            assert_eq!(
                fs::read_to_string(assets.join("textures/gui/hotbar.png")).unwrap(),
                "common"
            );
            assert_eq!(
                fs::read_to_string(assets.join("textures/font/badges.png")).unwrap(),
                expected
            );
            let font: serde_json::Value =
                serde_json::from_slice(&fs::read(assets.join("font/badges.json")).unwrap())
                    .unwrap();
            assert_eq!(font["providers"][0]["advances"]["a"], width);
            assert!(state.reloaded(true).is_none());
            assert_eq!(state.take_replies(), [(7, action::SUCCESSFULLY_LOADED)]);
        }
        let sent = server.join().unwrap();
        for header in [
            "X-Minecraft-Pack-Format: 46",
            "X-Minecraft-Version: 1.21.4",
            "User-Agent: Minecraft Java/1.21.4",
        ] {
            assert!(sent.lines().any(|line| line == header), "{sent}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pack_lands_under_its_hash_and_is_reused_from_the_cache() {
        let dir = scratch();
        let body = b"PK pack".to_vec();
        let (url, server) = serve("200 OK", body.clone());
        let request = Request {
            id: 7,
            url,
            sha1: Some(sha1(&body)),
        };
        let path = download_file(
            &dir,
            &request,
            &headers("Alex", 0xab),
            MAX_SIZE,
            &channel().0,
        )
        .unwrap();
        assert_eq!(path, dir.join(sha1(&body)));
        assert_eq!(fs::read(&path).unwrap(), body);
        let sent = server.join().unwrap();
        assert!(sent.contains("X-Minecraft-Username: Alex"), "{sent}");
        assert!(sent.contains("X-Minecraft-Pack-Format: 97.1"), "{sent}");
        // Cached: no server this time.
        let cached = Request {
            url: "http://127.0.0.1:9/gone.zip".into(),
            ..request
        };
        assert_eq!(
            download_file(&dir, &cached, &[], MAX_SIZE, &channel().0).unwrap(),
            path
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_wrong_hash_a_dead_url_and_a_large_pack_fail() {
        let dir = scratch();
        let (url, server) = serve("200 OK", b"other bytes".to_vec());
        let wrong = Request {
            id: 1,
            url,
            sha1: Some("0".repeat(40)),
        };
        let err = download_file(&dir, &wrong, &[], MAX_SIZE, &channel().0).unwrap_err();
        assert!(err.contains("did not match requested"), "{err}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        server.join().unwrap();
        let dead = Request {
            id: 2,
            url: "http://127.0.0.1:9/pack.zip".into(),
            sha1: None,
        };
        assert!(download_file(&dir.join("dead"), &dead, &[], MAX_SIZE, &channel().0).is_err());
        assert!(!dir.join("dead").exists());
        let (url, server) = serve("200 OK", vec![0; 100]);
        let large = Request {
            id: 3,
            url,
            sha1: None,
        };
        let err = download_file(&dir, &large, &[], 10, &channel().0).unwrap_err();
        assert!(err.contains("bigger than maximum"), "{err}");
        let _ = server.join();
        let (url, server) = serve("404 Not Found", Vec::new());
        let missing = Request {
            id: 4,
            url,
            sha1: None,
        };
        assert_eq!(
            download_file(&dir, &missing, &[], MAX_SIZE, &channel().0).unwrap_err(),
            "HTTP 404"
        );
        server.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_server_that_goes_silent_fails_the_download() {
        let dir = scratch();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/pack.zip", listener.local_addr().unwrap());
        let (release, hold) = channel::<()>();
        let server = std::thread::spawn(move || {
            // Accept, then answer nothing until the test is done.
            let (_stream, _) = listener.accept().unwrap();
            let _ = hold.recv();
        });
        let request = Request {
            id: 9,
            url,
            sha1: None,
        };
        let started = std::time::Instant::now();
        let result = download_file_within(
            &dir,
            &request,
            &[],
            MAX_SIZE,
            &channel().0,
            std::time::Duration::from_millis(300),
        );
        assert!(result.is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        drop(release);
        server.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_queue_logs_each_download() {
        let dir = scratch();
        let (url, server) = serve("200 OK", b"zip".to_vec());
        let queue = Queue::open(dir.clone()).unwrap();
        let (progress, events) = channel();
        let id = 0x5b2c_7a4e_1f3d_4c8b_9a6e_2d4f_8b1c_3e5a;
        queue.download(
            vec![Request {
                id,
                url,
                sha1: None,
            }],
            Vec::new(),
            progress,
        );
        let batch = loop {
            if let Some(b) = queue.finished().pop() {
                break b;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        server.join().unwrap();
        let file = dir
            .join("5b2c7a4e-1f3d-4c8b-9a6e-2d4f8b1c3e5a")
            .join(sha1(b"zip"));
        assert_eq!(batch.downloaded, [(id, file)]);
        // HttpUtil.downloadFile's listener calls, in order.
        assert_eq!(
            events.iter().collect::<Vec<_>>(),
            [
                Progress::RequestStart,
                Progress::DownloadStart(Some(3)),
                Progress::Bytes(3),
                Progress::RequestFinished(Ok(())),
            ]
        );
        let log = fs::read_to_string(dir.join("log.json")).unwrap();
        let entry: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
        assert_eq!(entry["id"], "5b2c7a4e-1f3d-4c8b-9a6e-2d4f8b1c3e5a");
        assert_eq!(entry["file"]["size"], 3);
        assert!(entry.get("url").is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_cleaner_keeps_the_newest_file_of_each_pack_longest() {
        let dir = scratch();
        let at = |secs| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        for (pack, file, time) in [
            ("a", "1", 10),
            ("a", "2", 20),
            ("a", "3", 30),
            ("b", "1", 5),
        ] {
            fs::create_dir_all(dir.join(pack)).unwrap();
            let path = dir.join(pack).join(file);
            fs::write(&path, b"x").unwrap();
            fs::File::options()
                .append(true)
                .open(&path)
                .unwrap()
                .set_modified(at(time))
                .unwrap();
        }
        fs::write(dir.join("log.json"), b"").unwrap();
        vacuum(&dir, 2);
        assert!(dir.join("a/3").exists() && dir.join("b/1").exists());
        assert!(!dir.join("a/1").exists() && !dir.join("a/2").exists());
        assert!(dir.join("log.json").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}

//! The speech models on disk: downloaded once into the models directory,
//! resumable through a `.part` file, and verified by SHA-256 before use.

use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// A model file and where to get it.
pub(crate) struct ModelSpec<'a> {
    pub(crate) file_name: &'a str,
    pub(crate) url: &'a str,
    pub(crate) size: u64,
    /// Lowercase hex SHA-256 of the whole file.
    pub(crate) sha256: &'a str,
}

/// whisper.cpp's English-only base model (ggml), from the ggerganov/whisper.cpp
/// Hugging Face repository.
pub(crate) const BASE_EN: ModelSpec<'static> = ModelSpec {
    file_name: "ggml-base.en.bin",
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en.bin",
    size: 147_964_211,
    sha256: "a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002",
};

/// whisper.cpp's Silero voice activity detector (ggml), from the
/// ggml-org/whisper-vad Hugging Face repository.
pub(crate) const SILERO_VAD: ModelSpec<'static> = ModelSpec {
    file_name: "ggml-silero-v5.1.2.bin",
    url: "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin",
    size: 885_098,
    sha256: "29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf",
};

/// How often download progress is reported.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// How often a download waiting for another one's lock checks back.
const LOCK_POLL: Duration = Duration::from_millis(100);

#[derive(Debug, PartialEq)]
pub(crate) enum DownloadError {
    Cancelled,
    /// A human-readable reason.
    Failed(String),
}

/// The path of `spec` in `dir`, downloading it first if it isn't there.
///
/// `progress` gets `(done, total)` bytes as the download advances; `cancelled`
/// is polled between reads. A failed or cancelled download leaves its `.part`
/// file behind, and the next call resumes from it. One download of a file at
/// a time: another call (another process, or the tests) waits for it on a
/// `.lock` file, then uses what it downloaded.
pub(crate) fn ensure(
    spec: &ModelSpec,
    dir: &Path,
    progress: &mut dyn FnMut(u64, u64),
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf, DownloadError> {
    let path = dir.join(spec.file_name);
    if let Some(path) = present(spec, dir) {
        return Ok(path);
    }
    fs::create_dir_all(dir).map_err(|e| failed(spec, &format!("couldn't create {}", dir.display()), e))?;
    let _lock = lock(spec, &dir.join(format!("{}.lock", spec.file_name)), cancelled)?;
    match fs::metadata(&path) {
        // Downloaded while this call waited for the lock.
        Ok(meta) if meta.len() == spec.size => return Ok(path),
        // A different size is a stale or foreign file: replace it.
        Ok(_) => fs::remove_file(&path).map_err(|e| failed(spec, "couldn't replace the old model file", e))?,
        Err(_) => {},
    }
    let part = dir.join(format!("{}.part", spec.file_name));
    download(spec, &part, progress, cancelled)?;
    let digest = sha256_hex(&part).map_err(|e| failed(spec, "couldn't read the download back", e))?;
    if digest != spec.sha256 {
        let _ = fs::remove_file(&part);
        return Err(DownloadError::Failed(
            "The speech model download was corrupted (checksum mismatch). Try again to download it afresh.".into(),
        ));
    }
    fs::rename(&part, &path).map_err(|e| failed(spec, "couldn't move the model into place", e))?;
    Ok(path)
}

/// The path of `spec` in `dir` if it is there (the right size), without
/// downloading anything.
pub(crate) fn present(spec: &ModelSpec, dir: &Path) -> Option<PathBuf> {
    let path = dir.join(spec.file_name);
    fs::metadata(&path).is_ok_and(|meta| meta.len() == spec.size).then_some(path)
}

/// Hold `path` locked until the returned file is dropped, waiting while
/// someone else holds it (`cancelled` is polled meanwhile).
fn lock(spec: &ModelSpec, path: &Path, cancelled: &dyn Fn() -> bool) -> Result<File, DownloadError> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| failed(spec, &format!("couldn't create {}", path.display()), e))?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {},
            Err(TryLockError::Error(e)) => return Err(failed(spec, &format!("couldn't lock {}", path.display()), e)),
        }
        if cancelled() {
            return Err(DownloadError::Cancelled);
        }
        thread::sleep(LOCK_POLL);
    }
}

/// Bring `part` to `spec.size` bytes, continuing from what it already holds.
fn download(
    spec: &ModelSpec,
    part: &Path,
    progress: &mut dyn FnMut(u64, u64),
    cancelled: &dyn Fn() -> bool,
) -> Result<(), DownloadError> {
    let mut have = fs::metadata(part).map_or(0, |m| m.len());
    if have > spec.size {
        fs::remove_file(part).map_err(|e| failed(spec, "couldn't reset the partial download", e))?;
        have = 0;
    }
    if have == spec.size {
        return Ok(());
    }
    progress(have, spec.size);

    let agent = http_agent();
    let mut request = agent.get(spec.url).header("Accept-Encoding", "identity");
    if have > 0 {
        request = request.header("Range", format!("bytes={have}-"));
    }
    let mut response = request.call().map_err(|e| failed(spec, "couldn't reach the download server", e))?;
    let status = response.status().as_u16();
    let append = match status {
        206 if have > 0 => {
            // The server must continue exactly where the file ends.
            let start = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes "))
                .and_then(|v| v.split('-').next())
                .and_then(|v| v.trim().parse::<u64>().ok());
            if start != Some(have) {
                let _ = fs::remove_file(part);
                return Err(DownloadError::Failed(
                    "The download server resumed at the wrong place. Try again to download the speech model afresh."
                        .into(),
                ));
            }
            true
        },
        // A server that ignores ranges sends the whole file again.
        200 => false,
        // The range starts at or past the end: whatever is there gets verified.
        416 if have > 0 => return Ok(()),
        _ => return Err(DownloadError::Failed(format!("The speech model download failed: the server answered {status}."))),
    };
    if !append {
        have = 0;
        progress(0, spec.size);
    }

    let mut file = if append { OpenOptions::new().append(true).open(part) } else { File::create(part) }
        .map_err(|e| failed(spec, &format!("couldn't write {}", part.display()), e))?;
    let mut body = response.body_mut().as_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut reported = Instant::now();
    loop {
        if cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(failed(spec, "the connection dropped", e)),
        };
        file.write_all(&buf[..n]).map_err(|e| failed(spec, &format!("couldn't write {}", part.display()), e))?;
        have += n as u64;
        if have > spec.size {
            drop(file);
            let _ = fs::remove_file(part);
            return Err(DownloadError::Failed("The speech model download was larger than expected.".into()));
        }
        if reported.elapsed() >= PROGRESS_INTERVAL {
            progress(have, spec.size);
            reported = Instant::now();
        }
    }
    file.flush().map_err(|e| failed(spec, &format!("couldn't write {}", part.display()), e))?;
    progress(have, spec.size);
    if have < spec.size {
        return Err(DownloadError::Failed(format!(
            "The speech model download stopped early ({} of {} MB). Try again to resume it.",
            have / 1_000_000,
            spec.size / 1_000_000
        )));
    }
    Ok(())
}

/// Large file: no overall deadline; connecting, the response headers and
/// each read (a stalled transfer) are bounded instead.
fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn failed(spec: &ModelSpec, what: &str, error: impl std::fmt::Display) -> DownloadError {
    DownloadError::Failed(format!("Couldn't download the speech model ({}): {what}: {error}.", spec.file_name))
}

fn sha256_hex(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        match file.read(&mut buf)? {
            0 => break,
            n => hasher.update(&buf[..n]),
        }
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    /// How the test server answers.
    #[derive(Clone, Copy)]
    enum Behaviour {
        /// Honour `Range` with 206.
        Ranges,
        /// Always send the whole file with 200.
        IgnoreRanges,
        /// Honour ranges, but hang up after this many body bytes.
        DropAfter(usize),
    }

    struct Server {
        url: String,
        /// The `Range` header of each request (`None` if absent).
        ranges: Arc<Mutex<Vec<Option<String>>>>,
    }

    /// A one-file HTTP/1.1 server on localhost.
    fn serve(content: Arc<Vec<u8>>, behaviour: Behaviour) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model.bin", listener.local_addr().unwrap());
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let seen = ranges.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let content = content.clone();
                let seen = seen.clone();
                thread::spawn(move || answer(stream, &content, behaviour, &seen));
            }
        });
        Server { url, ranges }
    }

    fn answer(mut stream: TcpStream, content: &[u8], behaviour: Behaviour, seen: &Mutex<Vec<Option<String>>>) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut range = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("range")
            {
                range = Some(value.trim().to_string());
            }
        }
        seen.lock().unwrap().push(range.clone());
        let start = match (behaviour, &range) {
            (Behaviour::IgnoreRanges, _) | (_, None) => None,
            (_, Some(r)) => r.strip_prefix("bytes=").and_then(|r| r.strip_suffix('-')).and_then(|s| s.parse::<usize>().ok()),
        };
        let total = content.len();
        let head = match start {
            Some(start) if start >= total => {
                let _ = write!(stream, "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                return;
            },
            Some(start) => format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                total - 1,
                total - start
            ),
            None => format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"),
        };
        let body = &content[start.unwrap_or(0)..];
        let _ = stream.write_all(head.as_bytes());
        let body = match behaviour {
            Behaviour::DropAfter(n) => &body[..n.min(body.len())],
            _ => body,
        };
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    fn content(len: usize) -> Arc<Vec<u8>> {
        Arc::new((0..len).map(|i| (i * 31 % 251) as u8).collect())
    }

    fn spec_for<'a>(server: &'a Server, content: &[u8], sha256: &'a str) -> ModelSpec<'a> {
        ModelSpec { file_name: "model.bin", url: &server.url, size: content.len() as u64, sha256 }
    }

    fn hex(content: &[u8]) -> String {
        Sha256::digest(content).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn never() -> bool {
        false
    }

    #[test]
    fn downloads_verifies_and_reports_progress() {
        let data = content(3 * 1024 * 1024 + 17);
        let server = serve(data.clone(), Behaviour::Ranges);
        let sha = hex(&data);
        let dir = tempfile::tempdir().unwrap();
        let mut events = Vec::new();
        let path = ensure(&spec_for(&server, &data, &sha), dir.path(), &mut |d, t| events.push((d, t)), &never).unwrap();
        assert_eq!(fs::read(&path).unwrap(), *data);
        assert!(!dir.path().join("model.bin.part").exists());
        assert_eq!(events.first(), Some(&(0, data.len() as u64)));
        assert_eq!(events.last(), Some(&(data.len() as u64, data.len() as u64)));
        assert!(events.windows(2).all(|w| w[0].0 <= w[1].0));
        assert_eq!(*server.ranges.lock().unwrap(), [None]);

        // Present and the right size: no second request.
        let again = ensure(&spec_for(&server, &data, &sha), dir.path(), &mut |_, _| {}, &never).unwrap();
        assert_eq!(again, path);
        assert_eq!(server.ranges.lock().unwrap().len(), 1);
    }

    #[test]
    fn resumes_from_the_part_file() {
        let data = content(1024 * 1024);
        let server = serve(data.clone(), Behaviour::Ranges);
        let sha = hex(&data);
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("model.bin.part"), &data[..400_000]).unwrap();
        let mut first = None;
        let path = ensure(
            &spec_for(&server, &data, &sha),
            dir.path(),
            &mut |d, _| {
                first.get_or_insert(d);
            },
            &never,
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), *data);
        assert_eq!(*server.ranges.lock().unwrap(), [Some("bytes=400000-".to_string())]);
        assert_eq!(first, Some(400_000));
    }

    #[test]
    fn a_dropped_connection_keeps_the_part_and_the_retry_resumes() {
        let data = content(1024 * 1024);
        let sha = hex(&data);
        let dir = tempfile::tempdir().unwrap();

        let flaky = serve(data.clone(), Behaviour::DropAfter(300_000));
        let error = ensure(&spec_for(&flaky, &data, &sha), dir.path(), &mut |_, _| {}, &never).unwrap_err();
        assert!(matches!(&error, DownloadError::Failed(m) if m.contains("speech model")), "{error:?}");
        let kept = fs::metadata(dir.path().join("model.bin.part")).unwrap().len();
        assert_eq!(kept, 300_000);
        assert!(!dir.path().join("model.bin").exists());

        let server = serve(data.clone(), Behaviour::Ranges);
        let path = ensure(&spec_for(&server, &data, &sha), dir.path(), &mut |_, _| {}, &never).unwrap();
        assert_eq!(fs::read(&path).unwrap(), *data);
        assert_eq!(*server.ranges.lock().unwrap(), [Some("bytes=300000-".to_string())]);
    }

    #[test]
    fn a_server_without_ranges_restarts_from_zero() {
        let data = content(500_000);
        let server = serve(data.clone(), Behaviour::IgnoreRanges);
        let sha = hex(&data);
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("model.bin.part"), &data[..123_456]).unwrap();
        let path = ensure(&spec_for(&server, &data, &sha), dir.path(), &mut |_, _| {}, &never).unwrap();
        assert_eq!(fs::read(&path).unwrap(), *data);
    }

    #[test]
    fn a_checksum_mismatch_discards_the_download() {
        let data = content(200_000);
        let server = serve(data.clone(), Behaviour::Ranges);
        let wrong = hex(b"something else");
        let dir = tempfile::tempdir().unwrap();
        let error = ensure(&spec_for(&server, &data, &wrong), dir.path(), &mut |_, _| {}, &never).unwrap_err();
        assert!(matches!(&error, DownloadError::Failed(m) if m.contains("checksum")), "{error:?}");
        assert!(!dir.path().join("model.bin.part").exists());
        assert!(!dir.path().join("model.bin").exists());
    }

    #[test]
    fn a_complete_but_unverified_part_is_verified_without_a_body() {
        let data = content(200_000);
        let server = serve(data.clone(), Behaviour::Ranges);
        let sha = hex(&data);
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("model.bin.part"), &*data).unwrap();
        let path = ensure(&spec_for(&server, &data, &sha), dir.path(), &mut |_, _| {}, &never).unwrap();
        assert_eq!(fs::read(&path).unwrap(), *data);
        assert!(server.ranges.lock().unwrap().is_empty());
    }

    #[test]
    fn concurrent_calls_download_once() {
        let data = content(2 * 1024 * 1024);
        let server = serve(data.clone(), Behaviour::Ranges);
        let sha = hex(&data);
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = thread::scope(|scope| {
            let calls: Vec<_> = (0..3)
                .map(|_| scope.spawn(|| ensure(&spec_for(&server, &data, &sha), dir.path(), &mut |_, _| {}, &never)))
                .collect();
            calls.into_iter().map(|call| call.join().unwrap().unwrap()).collect()
        });
        for path in &paths {
            assert_eq!(fs::read(path).unwrap(), *data);
        }
        assert_eq!(*server.ranges.lock().unwrap(), [None], "one request, not one each");
    }

    #[test]
    fn waiting_for_the_lock_can_be_cancelled() {
        let data = content(1000);
        let server = serve(data.clone(), Behaviour::Ranges);
        let sha = hex(&data);
        let dir = tempfile::tempdir().unwrap();
        let spec = spec_for(&server, &data, &sha);
        let held = lock(&spec, &dir.path().join("model.bin.lock"), &never).unwrap();
        let polls = AtomicUsize::new(0);
        let error = ensure(&spec, dir.path(), &mut |_, _| {}, &|| polls.fetch_add(1, Ordering::SeqCst) >= 2);
        assert_eq!(error, Err(DownloadError::Cancelled));
        assert!(server.ranges.lock().unwrap().is_empty());
        drop(held);
        assert!(ensure(&spec, dir.path(), &mut |_, _| {}, &never).is_ok());
    }

    #[test]
    fn cancelling_stops_and_keeps_the_part() {
        let data = content(4 * 1024 * 1024);
        let server = serve(data.clone(), Behaviour::Ranges);
        let sha = hex(&data);
        let dir = tempfile::tempdir().unwrap();
        // Cancel after a few reads, mid-transfer.
        let polls = AtomicUsize::new(0);
        let error = ensure(&spec_for(&server, &data, &sha), dir.path(), &mut |_, _| {}, &|| {
            polls.fetch_add(1, Ordering::SeqCst) >= 3
        });
        assert_eq!(error, Err(DownloadError::Cancelled));
        let kept = fs::metadata(dir.path().join("model.bin.part")).unwrap().len();
        assert!(kept > 0 && kept < data.len() as u64, "{kept}");
        assert!(!dir.path().join("model.bin").exists());
    }
}

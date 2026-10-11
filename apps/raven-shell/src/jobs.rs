//! Background decode jobs — the amane rule: slow work never runs on the main
//! thread. A worker thread decodes, then pings the event loop over a unix
//! socketpair so the result is applied between wayland events. The shell's
//! IPC replies stay instant no matter how big the image is.

use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use raven_decode::DecodedImage;
use raven_ui::{IconSource, ImageKind};

/// Longest thumbnail side — matches the picker card art.
pub const THUMB_MAX: u32 = 640;

/// Longest icon side — drawn at ~64 logical px, 128 covers hidpi.
pub const ICON_MAX: u32 = 128;

/// One piece of slow work handed to a worker.
pub enum Job {
    Wallpaper {
        seq: u64,
        path: PathBuf,
        mode: Option<u32>,
        origin: Option<[f32; 2]>,
    },
    /// Decode pixels for a panel's image store: card art or a theme icon,
    /// whichever the store asked for. The source is echoed back so the
    /// right panel's store receives it.
    Image {
        source: IconSource,
        path: PathBuf,
        kind: ImageKind,
    },
    /// Bake the on-disk thumbnail cache at startup; the pixels are dropped,
    /// the cache file is the point — the picker then opens on cache hits.
    Warmup {
        path: PathBuf,
    },
    /// Album art for the media card: a local path, a `file://` URL, or an
    /// http(s) URL fetched into a small on-disk cache. `key` is the shell's
    /// art-url hash, echoed back in [`Done::Art`] for stale-result drops.
    Art {
        key: u64,
        url: String,
    },
}

/// A finished job, delivered through the wake socket.
pub enum Done {
    Wallpaper {
        seq: u64,
        path: PathBuf,
        mode: Option<u32>,
        origin: Option<[f32; 2]>,
        result: Result<DecodedImage, String>,
    },
    Image {
        source: IconSource,
        result: Result<DecodedImage, String>,
    },
    /// One bake finished — just releases its budget slot.
    Warmup,
    Art {
        key: u64,
        result: Result<DecodedImage, String>,
    },
}

pub struct Workers {
    done: Arc<Sender<Done>>,
    results: Receiver<Done>,
    wake: Arc<std::os::unix::net::UnixStream>,
}

impl Workers {
    /// Spawn the job plumbing and return `(workers, wake_read_half)`. Register
    /// the read half as a calloop source; on readable, drain bytes until
    /// `WouldBlock`, then call [`Workers::drain`].
    pub fn new() -> (Self, std::os::unix::net::UnixStream) {
        let (tx, rx) = channel::<Done>();
        let (wake_r, wake_w) = std::os::unix::net::UnixStream::pair().expect("wake socketpair");
        let _ = wake_r.set_nonblocking(true);
        let _ = wake_w.set_nonblocking(true);
        let workers = Self {
            done: Arc::new(tx),
            results: rx,
            wake: Arc::new(wake_w),
        };
        (workers, wake_r)
    }

    /// Decode `job` on a fresh worker thread (decodes are short-lived; a pool
    /// would only add queue bookkeeping). Concurrency is capped by the caller
    /// — a few thumbnails at a time and a guarded wallpaper chain.
    pub fn submit(&self, job: Job) {
        let done = Arc::clone(&self.done);
        let wake = Arc::clone(&self.wake);
        std::thread::spawn(move || {
            let msg = match job {
                Job::Wallpaper {
                    seq,
                    path,
                    mode,
                    origin,
                } => {
                    let t = std::time::Instant::now();
                    let result = raven_decode::decode_path(&path).map_err(|e| e.to_string());
                    match &result {
                        Ok(img) => log::info!(
                            "decoded wallpaper {} ({}x{}) in {}ms",
                            path.display(),
                            img.width,
                            img.height,
                            t.elapsed().as_millis()
                        ),
                        Err(e) => log::error!("decode {}: {e}", path.display()),
                    }
                    Done::Wallpaper {
                        seq,
                        path,
                        mode,
                        origin,
                        result,
                    }
                }
                Job::Image {
                    source,
                    path,
                    kind,
                } => {
                    let t = std::time::Instant::now();
                    let result = match kind {
                        ImageKind::Card => {
                            raven_decode::thumbnail_path(&path, THUMB_MAX).map_err(|e| e.to_string())
                        }
                        ImageKind::Icon => {
                            raven_decode::decode_icon(&path, ICON_MAX).map_err(|e| e.to_string())
                        }
                    };
                    match &result {
                        Ok(img) => log::debug!(
                            "decoded {kind:?} {} ({}x{}) in {}ms",
                            path.display(),
                            img.width,
                            img.height,
                            t.elapsed().as_millis()
                        ),
                        Err(e) => log::warn!("{kind:?} {}: {e}", path.display()),
                    }
                    Done::Image { source, result }
                }
                Job::Warmup { path } => {
                    let t = std::time::Instant::now();
                    if let Err(e) = raven_decode::thumbnail_path(&path, THUMB_MAX) {
                        log::debug!("warmup {}: {e}", path.display());
                    } else {
                        log::debug!(
                            "warmup {} in {}ms",
                            path.display(),
                            t.elapsed().as_millis()
                        );
                    }
                    Done::Warmup
                }
                Job::Art { key, url } => {
                    let t = std::time::Instant::now();
                    let result = art_image(&url);
                    match &result {
                        Ok(img) => log::debug!(
                            "media art {} ({}x{}) in {}ms",
                            url,
                            img.width,
                            img.height,
                            t.elapsed().as_millis()
                        ),
                        Err(e) => log::debug!("media art {url}: {e}"),
                    }
                    Done::Art { key, result }
                }
            };
            let _ = done.send(msg);
            let mut waker = &*wake;
            let _ = waker.write_all(&[1]);
        });
    }

    /// Every finished job since the last call (non-blocking).
    pub fn drain(&self) -> Vec<Done> {
        self.results.try_iter().collect()
    }
}

/// Longest art side — the card shows it at ~192 logical px, so 512 covers
/// hidpi without shipping megabytes of album scan.
const ART_MAX: u32 = 512;

/// Resolve an `mpris:artUrl` to decoded pixels: local path (or `file://`)
/// straight through, `data:` URLs decoded from base64, http(s) fetched once
/// into the art cache first.
fn art_image(url: &str) -> Result<DecodedImage, String> {
    let path = if let Some(rest) = url.strip_prefix("file://") {
        // players percent-encode spaces in file URLs; that's the common case
        PathBuf::from(rest.replace("%20", " "))
    } else if let Some(rest) = url.strip_prefix("data:") {
        data_url_file(rest)?
    } else if url.starts_with("http://") || url.starts_with("https://") {
        fetch_http(url)?
    } else {
        PathBuf::from(url)
    };
    raven_decode::thumbnail_path(&path, ART_MAX).map_err(|e| e.to_string())
}

/// One cached fetch per URL: `~/.cache/raven/art/<hash>.img`, downloaded
/// with curl into a `.part` and renamed, so a failed download never poisons
/// the cache. `-f` refuses HTTP errors — several CDNs answer 404 with a
/// real image body (ytimg's placeholder JPEG), which would otherwise be
/// cached and shown as the track's cover. The `v2-` salt skips entries
/// written by builds that fetched without `-f`.
fn fetch_http(url: &str) -> Result<PathBuf, String> {
    let dir = art_cache_dir()?;
    let file = dir.join(format!("{:x}.img", hash(&format!("v2-{url}"))));
    if file.is_file() {
        return Ok(file);
    }
    let tmp = dir.join(format!("{:x}.part", hash(&format!("v2-{url}"))));
    let status = std::process::Command::new("curl")
        .args(["-sfL", "--max-time", "8", "-A", "raven/0.1", "-o"])
        .arg(&tmp)
        .arg(url)
        .status()
        .map_err(|e| format!("curl: {e}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("curl exit {status}"));
    }
    std::fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
    Ok(file)
}

/// `data:[<mime>][;base64],<payload>` (as browsers hand out for embedded
/// art) → the same cache, then decoded like any other file.
fn data_url_file(rest: &str) -> Result<PathBuf, String> {
    let (meta, payload) = rest.split_once(',').ok_or("malformed data url")?;
    if !meta.ends_with(";base64") {
        return Err("unsupported non-base64 data url".into());
    }
    let bytes = base64_decode(payload).ok_or("bad base64 payload")?;
    if bytes.is_empty() {
        return Err("empty data url".into());
    }
    let dir = art_cache_dir()?;
    let file = dir.join(format!("{:x}.img", hash(rest)));
    if file.is_file() {
        return Ok(file);
    }
    let tmp = dir.join(format!("{:x}.part", hash(rest)));
    std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
    Ok(file)
}

fn art_cache_dir() -> Result<PathBuf, String> {
    let dir = dirs::cache_dir()
        .ok_or("no cache dir")?
        .join("raven")
        .join("art");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Minimal standard base64 (data URLs never wrap lines; padding optional).
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for c in s.chars() {
        if c.is_whitespace() {
            continue;
        }
        if c == '=' {
            break;
        }
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' => 62,
            '/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn hash(s: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

//! Background decode jobs — the amane rule: slow work never runs on the main
//! thread. A worker thread decodes, then pings the event loop over a unix
//! socketpair so the result is applied between wayland events. The shell's
//! IPC replies stay instant no matter how big the image is.

use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use raven_decode::DecodedImage;

/// Longest thumbnail side — matches the picker card art.
pub const THUMB_MAX: u32 = 640;

/// One piece of slow work handed to a worker.
pub enum Job {
    Wallpaper {
        seq: u64,
        path: PathBuf,
        mode: Option<u32>,
        origin: Option<[f32; 2]>,
    },
    Thumbnail {
        gen: u32,
        idx: usize,
        path: PathBuf,
    },
    /// Bake the on-disk thumbnail cache at startup; the pixels are dropped,
    /// the cache file is the point — the picker then opens on cache hits.
    Warmup {
        path: PathBuf,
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
    Thumbnail {
        gen: u32,
        idx: usize,
        result: Result<DecodedImage, String>,
    },
    /// One bake finished — just releases its budget slot.
    Warmup,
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
                Job::Thumbnail { gen, idx, path } => {
                    let result =
                        raven_decode::thumbnail_path(&path, THUMB_MAX).map_err(|e| e.to_string());
                    if let Err(e) = &result {
                        log::warn!("thumb {}: {e}", path.display());
                    }
                    Done::Thumbnail { gen, idx, result }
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

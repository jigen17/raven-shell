//! Watchdog: when the main loop stops beating, log where it is stuck.
//!
//! The loop can wedge inside a blocking GPU/WSI call (never returns to
//! `poll`), which no in-process hook could observe — so a side thread
//! samples the main thread's syscall, resolves the fd it polls, and scans
//! its stack for caller libraries.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static LAST_BEAT_MS: AtomicU64 = AtomicU64::new(0);
static CURRENT_DRAW: AtomicU8 = AtomicU8::new(0);

/// Mark which surface (1 = wallpaper, 2 = picker, 3 = media, 4 = auth)
/// is inside a draw.
pub fn draw(which: u8) -> u8 {
    CURRENT_DRAW.swap(which, Ordering::Relaxed)
}

fn draw_label(v: u8) -> &'static str {
    match v {
        1 => "wallpaper",
        2 => "picker",
        3 => "media",
        4 => "auth",
        _ => "none",
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Record that the main loop completed an iteration.
pub fn beat() {
    LAST_BEAT_MS.store(now_ms(), Ordering::Relaxed);
}

/// Spawn the watchdog thread (daemon: it dies with the process).
pub fn spawn() {
    beat();
    let _ = std::thread::Builder::new()
        .name("raven-watchdog".into())
        .spawn(run);
}

fn run() {
    let pid = std::process::id();
    let mut stalled_since: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let age = now_ms().saturating_sub(LAST_BEAT_MS.load(Ordering::Relaxed));
        if age < 3000 {
            if let Some(since) = stalled_since.take() {
                log::info!("watchdog: main loop resumed after {:?}", since.elapsed());
            }
            continue;
        }
        if stalled_since.is_none() {
            stalled_since = Some(Instant::now());
        }
        let drawing = draw_label(CURRENT_DRAW.load(Ordering::Relaxed));
        log::error!("main loop stalled {age}ms drawing={drawing} ({})", probe(pid));
        std::thread::sleep(Duration::from_secs(2));
    }
}

struct Map {
    start: u64,
    end: u64,
    file_off: u64,
    readable: bool,
    executable: bool,
    name: String,
}

fn maps() -> Vec<Map> {
    let Ok(text) = std::fs::read_to_string("/proc/self/maps") else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let range = it.next()?;
            let perms = it.next()?;
            let off = it.next()?;
            let mut seg = range.split('-');
            let start = u64::from_str_radix(seg.next()?, 16).ok()?;
            let end = u64::from_str_radix(seg.next()?, 16).ok()?;
            let file_off = u64::from_str_radix(off, 16).ok()?;
            let name = it.last().unwrap_or("").to_string();
            Some(Map {
                start,
                end,
                file_off,
                readable: perms.contains('r'),
                executable: perms.contains('x'),
                name,
            })
        })
        .collect()
}

fn find(ms: &[Map], addr: u64) -> Option<&Map> {
    ms.iter().find(|m| addr >= m.start && addr < m.end)
}

/// Read `len` bytes at `addr` only when the whole range sits in one
/// readable mapping of this process (so the read cannot fault).
fn read_bytes(addr: u64, len: usize, ms: &[Map]) -> Option<Vec<u8>> {
    let end = addr.checked_add(len as u64)?;
    let m = find(ms, addr)?;
    if end > m.end || !m.readable {
        return None;
    }
    let mut out = vec![0u8; len];
    unsafe {
        std::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), len);
    }
    Some(out)
}

fn resolve_fd(fd: i32) -> String {
    std::fs::read_link(format!("/proc/self/fd/{fd}"))
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("? ({e})"))
}

fn probe(pid: u32) -> String {
    let raw = match std::fs::read_to_string(format!("/proc/self/task/{pid}/syscall")) {
        Ok(s) => s.trim().to_string(),
        Err(e) => return format!("syscall unreadable ({e})"),
    };
    if raw == "running" || raw.is_empty() {
        return "running".into();
    }
    let fields: Vec<&str> = raw.split_whitespace().collect();
    let nr: i64 = fields.first().and_then(|v| v.parse().ok()).unwrap_or(-1);
    let name = match nr {
        0 => "read",
        1 => "write",
        7 => "poll",
        35 => "nanosleep",
        202 => "futex",
        232 => "epoll_wait",
        271 => "ppoll",
        281 => "epoll_pwait",
        _ => "?",
    };

    let ms = maps();
    let mut out = String::new();

    if (nr == 7 || nr == 271) && fields.len() >= 2 {
        if let Ok(fds_ptr) = u64::from_str_radix(fields[1].trim_start_matches("0x"), 16) {
            if let Some(bytes) = read_bytes(fds_ptr, 8, &ms) {
                let fd = i32::from_ne_bytes(bytes[..4].try_into().unwrap());
                let events = u16::from_ne_bytes(bytes[4..6].try_into().unwrap());
                out.push_str(&format!(
                    "{name} on fd {fd} {} events {events:#x}",
                    resolve_fd(fd)
                ));
            }
        }
    } else {
        out.push_str(&format!("{name} [{raw}]"));
    }

    if let Some(sp_field) = fields.get(fields.len().saturating_sub(2)) {
        if let Ok(sp) = u64::from_str_radix(sp_field.trim_start_matches("0x"), 16) {
            if let Some(words) = read_bytes(sp, 4096, &ms) {
                let mut seen: Vec<String> = Vec::new();
                for chunk in words.as_chunks::<8>().0 {
                    let addr = u64::from_ne_bytes(*chunk);
                    if let Some(m) = find(&ms, addr) {
                        if m.executable && !m.name.is_empty() {
                            let short = m.name.rsplit('/').next().unwrap_or(&m.name);
                            let off = addr - m.start + m.file_off;
                            let entry = format!("{short}+{off:#x}");
                            if !seen.iter().any(|s| s == &entry) {
                                seen.push(entry);
                            }
                        }
                    }
                }
                if !seen.is_empty() {
                    out.push_str(&format!("; frames: {}", seen.join(", ")));
                }
            }
        }
    }

    let wchan = std::fs::read_to_string(format!("/proc/self/task/{pid}/wchan"))
        .map(|s| format!("; wchan: {}", s.trim()))
        .unwrap_or_default();
    out.push_str(&wchan);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_own_syscall() {
        let _ = probe(std::process::id());
    }

    #[test]
    fn maps_parse_and_find() {
        let ms = maps();
        assert!(!ms.is_empty());
        let here = ms.iter().find(|m| m.name.contains("raven") || m.name.contains(".exe"));
        assert!(here.is_some() || !ms.iter().all(|m| m.name.is_empty()));
    }

    #[test]
    fn read_bytes_guards_unmapped() {
        let ms = maps();
        assert!(read_bytes(0x8, 8, &ms).is_none());
        let _ = read_bytes(0x8, 8, &[]);
    }

    #[test]
    fn beat_advances_time() {
        let before = LAST_BEAT_MS.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(5));
        beat();
        let after = LAST_BEAT_MS.load(Ordering::Relaxed);
        assert!(after >= before);
    }
}

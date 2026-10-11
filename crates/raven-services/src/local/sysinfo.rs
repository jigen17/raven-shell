use std::path::{Path, PathBuf};
use std::time::Duration;

const CPU_INTERVAL: Duration = Duration::from_secs(1);
const DISK_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SysInfo {
    pub ram_fraction: f32,
    pub ram_used: u64,
    pub ram_total: u64,
    pub cpu_fraction: f32,
    pub disk_fraction: f32,
    pub disk_used: u64,
    pub disk_total: u64,
}

pub struct SysInfoService {
    prev_cpu: Option<CpuTimes>,
    cpu_accum: Duration,
    disk_accum: Duration,
    root: PathBuf,
    state: SysInfo,
}

impl SysInfoService {
    pub fn new() -> Self {
        Self::with_root("/")
    }

    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self {
            prev_cpu: None,
            cpu_accum: CPU_INTERVAL,
            disk_accum: DISK_INTERVAL,
            root: root.into(),
            state: SysInfo::default(),
        }
    }

    pub fn tick(&mut self, dt: Duration) {
        self.read_ram();
        self.cpu_accum += dt;
        if self.cpu_accum >= CPU_INTERVAL {
            self.cpu_accum = Duration::ZERO;
            self.read_cpu();
        }
        self.disk_accum += dt;
        if self.disk_accum >= DISK_INTERVAL {
            self.disk_accum = Duration::ZERO;
            self.read_disk();
        }
    }

    pub fn state(&self) -> &SysInfo {
        &self.state
    }

    fn read_ram(&mut self) {
        let Some(mem) = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| parse_meminfo(&s))
        else {
            return;
        };
        self.state.ram_total = mem.total;
        self.state.ram_used = mem.total.saturating_sub(mem.available);
        self.state.ram_fraction = fraction(self.state.ram_used, mem.total);
    }

    fn read_cpu(&mut self) {
        let Some(now) = std::fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| parse_cpu_line(&s))
        else {
            return;
        };
        if let Some(prev) = self.prev_cpu {
            self.state.cpu_fraction = cpu_fraction(&prev, &now);
        }
        self.prev_cpu = Some(now);
    }

    fn read_disk(&mut self) {
        let Some((used, total)) = disk_usage(&self.root) else {
            return;
        };
        self.state.disk_used = used;
        self.state.disk_total = total;
        self.state.disk_fraction = fraction(used, total);
    }
}

impl Default for SysInfoService {
    fn default() -> Self {
        Self::new()
    }
}

struct MemTimes {
    total: u64,
    available: u64,
}

#[derive(Clone, Copy)]
struct CpuTimes {
    total: u64,
    idle: u64,
}

fn fraction(used: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    ((used as f64 / total as f64) as f32).clamp(0.0, 1.0)
}

fn cpu_fraction(prev: &CpuTimes, now: &CpuTimes) -> f32 {
    let total = now.total.saturating_sub(prev.total);
    if total == 0 {
        return 0.0;
    }
    let idle = now.idle.saturating_sub(prev.idle);
    fraction(total.saturating_sub(idle), total)
}

fn parse_meminfo(s: &str) -> Option<MemTimes> {
    let mut total = None;
    let mut available = None;
    for line in s.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(kib) = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<u64>().ok())
        else {
            continue;
        };
        let bytes = kib * 1024;
        match key {
            "MemTotal" => total = Some(bytes),
            "MemAvailable" => available = Some(bytes),
            _ => {}
        }
    }
    Some(MemTimes {
        total: total?,
        available: available?,
    })
}

fn parse_cpu_line(s: &str) -> Option<CpuTimes> {
    let line = s.lines().find(|l| l.starts_with("cpu "))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|f| f.parse().ok())
        .collect();
    let idle = fields.get(3).copied().unwrap_or(0) + fields.get(4).copied().unwrap_or(0);
    let total = fields.iter().sum();
    Some(CpuTimes { total, idle })
}

fn disk_usage(path: &Path) -> Option<(u64, u64)> {
    use std::ffi::CString;
    let c = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut stat) != 0 {
            return None;
        }
        let frsize = stat.f_frsize as u64;
        let total = stat.f_blocks as u64 * frsize;
        let free = stat.f_bfree as u64 * frsize;
        Some((total.saturating_sub(free), total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMINFO: &str = "\
MemTotal:       16320904 kB
MemFree:         1234567 kB
MemAvailable:    8123456 kB
Buffers:          234567 kB
";

    #[test]
    fn meminfo_reads_total_and_available_in_bytes() {
        let mem = parse_meminfo(MEMINFO).unwrap();
        assert_eq!(mem.total, 16320904 * 1024);
        assert_eq!(mem.available, 8123456 * 1024);
    }

    #[test]
    fn meminfo_missing_a_field_is_none() {
        assert!(parse_meminfo("MemFree: 1 kB\n").is_none());
    }

    #[test]
    fn cpu_line_sums_fields_and_sums_idle_with_iowait() {
        let times = parse_cpu_line("cpu  100 0 100 800 20 0 0 0\ncpu0 1 2 3\n").unwrap();
        assert_eq!(times.total, 1020);
        assert_eq!(times.idle, 820);
    }

    #[test]
    fn cpu_fraction_is_busy_share_between_samples() {
        let prev = CpuTimes { total: 1000, idle: 800 };
        let now = CpuTimes { total: 2000, idle: 1300 };
        assert_eq!(cpu_fraction(&prev, &now), 0.5);
    }

    #[test]
    fn fraction_is_zero_for_an_empty_total() {
        assert_eq!(fraction(0, 0), 0.0);
        assert_eq!(fraction(50, 100), 0.5);
    }
}

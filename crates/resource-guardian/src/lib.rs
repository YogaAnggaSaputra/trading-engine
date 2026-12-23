use chrono::{DateTime, Utc};
use domain::{PriorityLevel, ResourceBudgetSection, StorageSection};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use sysinfo::{Disks, System};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResourcePressure {
    Normal,
    Elevated,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThrottleDecision {
    Run,
    Throttle { factor_pct: u8 },
    Pause,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ResourceSnapshot {
    pub cpu_usage_pct: f64,
    pub total_ram_mb: u64,
    pub used_ram_mb: u64,
    pub process_ram_mb: u64,
    pub ram_usage_pct: f64,
    pub disk_free_gb: f64,
    pub disk_used_gb: f64,
    pub pressure: ResourcePressure,
    pub storage_critical: bool,
    pub captured_at: DateTime<Utc>,
}

/// VPS Resource Guardian enforcing P0-P7 operational priorities (PRD Doc 02 Sec 5.2 & 6).
pub struct ResourceGuardian {
    budget: ResourceBudgetSection,
    storage: StorageSection,
    sys: System,
    disks: Disks,
    override_snapshot: Option<ResourceSnapshot>,
}

impl ResourceGuardian {
    pub fn new(budget: ResourceBudgetSection, storage: StorageSection) -> Self {
        let mut sys = System::new();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let disks = Disks::new_with_refreshed_list();
        Self {
            budget,
            storage,
            sys,
            disks,
            override_snapshot: None,
        }
    }

    /// Injects a synthetic resource telemetry snapshot for deterministic crisis testing (Scenario #11).
    pub fn set_synthetic_snapshot(&mut self, snapshot: Option<ResourceSnapshot>) {
        self.override_snapshot = snapshot;
    }

    pub fn sample(&mut self) -> ResourceSnapshot {
        if let Some(ref forced) = self.override_snapshot {
            return forced.clone();
        }
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.disks.refresh(true);

        let cpu_usage_pct = self.sys.global_cpu_usage() as f64;
        let total_ram_mb = (self.sys.total_memory() / (1024 * 1024)).max(1);
        let used_ram_mb = self.sys.used_memory() / (1024 * 1024);
        let ram_usage_pct = (used_ram_mb as f64 / total_ram_mb as f64) * 100.0;

        let pid = sysinfo::get_current_pid().ok();
        let process_ram_mb = pid
            .and_then(|p| {
                self.sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[p]), true);
                self.sys.process(p).map(|proc_info| proc_info.memory() / (1024 * 1024))
            })
            .unwrap_or(64);

        // Measure the filesystem that actually holds engine storage.
        // Picking the first enumerated disk (or a small root overlay /
        // tmpfs) reports storage_critical on hosts where the data disk
        // has ample space, pausing P3 scans forever.
        let storage_path = PathBuf::from(&self.storage.sqlite_path);
        let storage_target = if storage_path.is_absolute() {
            storage_path
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("/"))
                .join(storage_path)
        };
        let candidates: Vec<(PathBuf, u64)> = self
            .disks
            .list()
            .iter()
            .map(|d| (d.mount_point().to_path_buf(), d.total_space()))
            .collect();
        let (disk_free_gb, disk_used_gb) = pick_disk_idx(&candidates, &storage_target)
            .and_then(|i| self.disks.list().get(i))
            .map(|d| {
                let total = d.total_space() as f64 / 1e9;
                let avail = d.available_space() as f64 / 1e9;
                (avail, (total - avail).max(0.0))
            })
            .unwrap_or((30.0, 15.0));

        let storage_critical = disk_free_gb < self.storage.min_free_storage_gb;
        let pressure = self.classify_pressure(cpu_usage_pct, ram_usage_pct, process_ram_mb, storage_critical);

        ResourceSnapshot {
            cpu_usage_pct,
            total_ram_mb,
            used_ram_mb,
            process_ram_mb,
            ram_usage_pct,
            disk_free_gb,
            disk_used_gb,
            pressure,
            storage_critical,
            captured_at: Utc::now(),
        }
    }

    pub fn classify_pressure(
        &self,
        cpu_pct: f64,
        ram_pct: f64,
        process_ram_mb: u64,
        storage_critical: bool,
    ) -> ResourcePressure {
        let app_ram_exceeded = process_ram_mb > self.budget.app_ram_budget_mb;
        if cpu_pct >= self.budget.cpu_critical_threshold_pct
            || ram_pct >= self.budget.ram_critical_threshold_pct
            || app_ram_exceeded
            || storage_critical
        {
            ResourcePressure::Critical
        } else if cpu_pct >= self.budget.cpu_throttle_threshold_pct
            || ram_pct >= self.budget.ram_throttle_threshold_pct
        {
            ResourcePressure::Elevated
        } else {
            ResourcePressure::Normal
        }
    }

    /// Evaluates P0-P7 scheduling policy.
    /// INVARIANT: P0 (Hard SL & Exchange Protection) ALWAYS returns ThrottleDecision::Run!
    pub fn evaluate_priority(pressure: ResourcePressure, priority: PriorityLevel) -> ThrottleDecision {
        match priority {
            PriorityLevel::P0 => ThrottleDecision::Run,
            PriorityLevel::P1 => ThrottleDecision::Run,
            PriorityLevel::P2 => ThrottleDecision::Run,
            PriorityLevel::P3 => match pressure {
                ResourcePressure::Normal => ThrottleDecision::Run,
                ResourcePressure::Elevated => ThrottleDecision::Throttle { factor_pct: 50 },
                ResourcePressure::Critical => ThrottleDecision::Pause,
            },
            PriorityLevel::P4 => match pressure {
                ResourcePressure::Normal => ThrottleDecision::Run,
                ResourcePressure::Elevated => ThrottleDecision::Throttle { factor_pct: 35 },
                ResourcePressure::Critical => ThrottleDecision::Pause,
            },
            PriorityLevel::P5 => match pressure {
                ResourcePressure::Normal => ThrottleDecision::Run,
                ResourcePressure::Elevated => ThrottleDecision::Pause,
                ResourcePressure::Critical => ThrottleDecision::Pause,
            },
            PriorityLevel::P6 | PriorityLevel::P7 => match pressure {
                ResourcePressure::Normal => ThrottleDecision::Run,
                ResourcePressure::Elevated | ResourcePressure::Critical => ThrottleDecision::Pause,
            },
        }
    }
}

/// Index of the disk whose mount point is the longest prefix of
/// `target` (the filesystem actually holding `target`); ties and the
/// no-prefix case fall back to the largest disk. Never blindly the
/// first enumerated disk, which may be a tiny tmpfs/root overlay.
fn pick_disk_idx(candidates: &[(PathBuf, u64)], target: &Path) -> Option<usize> {
    let mut best: Option<(usize, usize, u64)> = None; // (idx, mount_len, total)
    for (i, (mount, total)) in candidates.iter().enumerate() {
        if target.starts_with(mount) {
            let len = mount.as_os_str().len();
            let better = match best {
                None => true,
                Some((_, bl, bt)) => len > bl || (len == bl && *total > bt),
            };
            if better {
                best = Some((i, len, *total));
            }
        }
    }
    if let Some((i, _, _)) = best {
        return Some(i);
    }
    candidates
        .iter()
        .enumerate()
        .max_by_key(|(_, (_, total))| *total)
        .map(|(i, _)| i)
}

#[cfg(test)]
mod disk_pick_tests {
    use super::*;

    #[test]
    fn picks_disk_holding_storage_not_first_or_root_overlay() {
        // Tiny root overlay + tmpfs enumerated before the data disk.
        let cands = vec![
            (PathBuf::from("/"), 7_500_000_000),
            (PathBuf::from("/tmp"), 512_000_000),
            (PathBuf::from("/home/hatch"), 150_000_000_000),
        ];
        let target = Path::new("/home/hatch/workspace/engine/data/engine.db");
        assert_eq!(pick_disk_idx(&cands, target), Some(2));
        // Storage genuinely on the root disk still measures root.
        assert_eq!(pick_disk_idx(&cands, Path::new("/data/engine.db")), Some(0));
        // No prefix match (relative target): largest disk, not first.
        assert_eq!(pick_disk_idx(&cands, Path::new("data/engine.db")), Some(2));
        assert_eq!(pick_disk_idx(&[], target), None);
    }
}

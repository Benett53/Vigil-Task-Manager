//! Rolling history for the performance graphs and accumulated per-app usage ("App history").

use crate::model::{ProcKind, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Debug, Default)]
pub struct Series {
    data: VecDeque<f32>,
}

impl Series {
    pub fn push(&mut self, v: f32, cap: usize) {
        self.data.push_back(if v.is_finite() { v } else { 0.0 });
        while self.data.len() > cap {
            self.data.pop_front();
        }
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = f32> + '_ {
        self.data.iter().copied()
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn max(&self) -> f32 {
        self.data.iter().copied().fold(0.0, f32::max)
    }
}

#[derive(Default)]
pub struct DeviceHistory {
    pub a: Series,
    pub b: Series,
    pub c: Series,
    /// Temperature in °C (empty if the device has no sensor).
    pub temp: Series,
}

impl DeviceHistory {
    fn push_temp(&mut self, t: Option<f32>, cap: usize) {
        if let Some(t) = t {
            self.temp.push(t, cap);
        }
    }
}

/// CPU and memory history of the process selected on the Processes page.
#[derive(Default)]
pub struct ProcessHistory {
    pub key: Option<crate::ui::processes::Sel>,
    pub cpu: Series,
    pub mem: Series,
    pub disk: Series,
}

#[derive(Default)]
pub struct History {
    pub cpu: Series,
    pub cpu_kernel: Series,
    pub cores: Vec<Series>,
    pub cpu_temp: Series,
    pub mem: Series,
    pub mem_temp: Series,
    pub swap: Series,
    /// Per disk: active %, read B/s, write B/s.
    pub disks: HashMap<String, DeviceHistory>,
    /// Per adapter: receive B/s, send B/s.
    pub nets: HashMap<String, DeviceHistory>,
    /// Per GPU: utilisation %, memory %, power W.
    pub gpus: HashMap<String, DeviceHistory>,
    /// Per battery: charge %, power W.
    pub batteries: HashMap<String, DeviceHistory>,
}

impl History {
    pub fn record(&mut self, s: &Snapshot, cap: usize) {
        self.cpu.push(s.cpu.total, cap);
        self.cpu_kernel.push(s.cpu.kernel, cap);
        if self.cores.len() != s.cpu.per_core.len() {
            self.cores
                .resize_with(s.cpu.per_core.len(), Series::default);
        }
        for (series, v) in self.cores.iter_mut().zip(&s.cpu.per_core) {
            series.push(*v, cap);
        }
        let pct = |a: u64, b: u64| {
            if b == 0 {
                0.0
            } else {
                (a as f64 / b as f64 * 100.0) as f32
            }
        };
        if let Some(t) = s.cpu.temperature {
            self.cpu_temp.push(t, cap);
        }
        if let Some(t) = s.mem.temperature {
            self.mem_temp.push(t, cap);
        }
        self.mem.push(pct(s.mem.used, s.mem.total), cap);
        self.swap.push(pct(s.mem.swap_used, s.mem.swap_total), cap);

        self.disks.retain(|k, _| s.disks.iter().any(|d| &d.id == k));
        for d in &s.disks {
            let h = self.disks.entry(d.id.clone()).or_default();
            h.a.push(d.active.unwrap_or(0.0), cap);
            h.b.push(d.read_bps as f32, cap);
            h.c.push(d.write_bps as f32, cap);
            h.push_temp(d.temperature, cap);
        }
        self.nets.retain(|k, _| s.nets.iter().any(|n| &n.id == k));
        for n in &s.nets {
            let h = self.nets.entry(n.id.clone()).or_default();
            h.a.push(n.rx_bps as f32, cap);
            h.b.push(n.tx_bps as f32, cap);
            h.push_temp(n.temperature, cap);
        }
        self.gpus.retain(|k, _| s.gpus.iter().any(|g| &g.id == k));
        for g in &s.gpus {
            let h = self.gpus.entry(g.id.clone()).or_default();
            h.a.push(g.util.unwrap_or(0.0), cap);
            let mem = match (g.mem_used, g.mem_total) {
                (Some(u), Some(t)) => pct(u, t),
                _ => 0.0,
            };
            h.b.push(mem, cap);
            h.c.push(g.power_w.unwrap_or(0.0), cap);
            h.push_temp(g.temperature, cap);
        }
        self.batteries
            .retain(|k, _| s.batteries.iter().any(|b| &b.id == k));
        for b in &s.batteries {
            let h = self.batteries.entry(b.id.clone()).or_default();
            h.a.push(b.percent, cap);
            h.b.push(b.power_w.unwrap_or(0.0), cap);
            h.push_temp(b.temperature, cap);
        }
    }
}

/// Accumulated resource usage of one application (persisted across sessions).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppUsage {
    pub name: String,
    pub is_app: bool,
    pub cpu_secs: f64,
    pub disk_read: u64,
    pub disk_write: u64,
    pub gpu_secs: f64,
    pub last_seen: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppHistory {
    pub since: u64,
    pub apps: HashMap<String, AppUsage>,
}

impl AppHistory {
    pub fn new() -> AppHistory {
        AppHistory {
            since: crate::util::now_unix(),
            apps: HashMap::new(),
        }
    }

    pub fn record(&mut self, s: &Snapshot) {
        if self.since == 0 {
            self.since = crate::util::now_unix();
        }
        let now = crate::util::now_unix();
        for p in s.procs.iter() {
            if p.kernel_thread {
                continue;
            }
            let active = p.cpu_delta > 0.0
                || p.disk_read_delta > 0
                || p.disk_write_delta > 0
                || p.gpu_delta > 0.0;
            let (key, name, is_app) = match (&p.app_id, &p.app_name) {
                (Some(id), Some(name)) => (&**id, &**name, true),
                _ => (&*p.name, &*p.name, false),
            };
            if !active {
                continue;
            }
            let u = self.apps.entry(key.to_owned()).or_insert_with(|| AppUsage {
                name: name.to_owned(),
                is_app: is_app && p.kind == ProcKind::App,
                ..Default::default()
            });
            u.cpu_secs += p.cpu_delta;
            u.disk_read += p.disk_read_delta;
            u.disk_write += p.disk_write_delta;
            u.gpu_secs += p.gpu_delta;
            u.last_seen = now;
        }
        // Keep the persisted state bounded.
        if self.apps.len() > 4000 {
            let mut v: Vec<(String, f64)> = self
                .apps
                .iter()
                .map(|(k, u)| (k.clone(), u.cpu_secs))
                .collect();
            v.sort_by(|a, b| a.1.total_cmp(&b.1));
            for (k, _) in v.into_iter().take(1000) {
                self.apps.remove(&k);
            }
        }
    }

    pub fn reset(&mut self) {
        *self = AppHistory::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_process_keeps_last_activity() {
        let mut history = AppHistory::new();
        let mut snap = Snapshot::empty(Default::default());
        let mut p = crate::platform::common::tests::proc(1, 0, Some("demo"), ProcKind::App);
        p.cpu_delta = 1.0;
        snap.procs = vec![p].into();
        history.record(&snap);
        history.apps.get_mut("demo").unwrap().last_seen = 1;
        let p = &mut std::sync::Arc::make_mut(&mut snap.procs)[0];
        p.cpu_delta = 0.0;
        history.record(&snap);
        assert_eq!(history.apps["demo"].last_seen, 1);
        std::sync::Arc::make_mut(&mut snap.procs)[0].disk_read_delta = 12;
        history.record(&snap);
        assert!(history.apps["demo"].last_seen > 1);
    }

    #[test]
    fn series_is_bounded() {
        let mut s = Series::default();
        for i in 0..100 {
            s.push(i as f32, 10);
        }
        assert_eq!(s.len(), 10);
        assert_eq!(s.max(), 99.0);
        s.push(f32::NAN, 10);
        assert_eq!(s.iter().last(), Some(0.0));
    }
}

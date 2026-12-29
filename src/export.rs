//! Process exports and performance recordings.

use crate::model::{Process, SensorKind, Snapshot};
use std::fs::File;
use std::io;
use std::io::Write;
use std::path::PathBuf;

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

pub fn to_csv(procs: &[Process]) -> String {
    let mut out = String::from(
        "name,pid,parent_pid,user,status,cpu_percent,memory_bytes,working_set_bytes,virtual_bytes,threads,nice,disk_read_bps,disk_write_bps,gpu_percent,started,executable,command_line\n",
    );
    for p in procs {
        let row = [
            csv_field(&p.name),
            p.pid.to_string(),
            p.ppid.to_string(),
            csv_field(&p.user),
            p.state.label().to_owned(),
            format!("{:.2}", p.cpu),
            p.mem.to_string(),
            p.rss.to_string(),
            p.virt.to_string(),
            p.threads.to_string(),
            p.nice.to_string(),
            p.disk_read.map(|v| format!("{v:.0}")).unwrap_or_default(),
            p.disk_write.map(|v| format!("{v:.0}")).unwrap_or_default(),
            p.gpu.map(|v| format!("{v:.2}")).unwrap_or_default(),
            crate::util::fmt_unix_time(p.start_time),
            csv_field(&p.exe),
            csv_field(&p.cmdline),
        ];
        out.push_str(&row.join(","));
        out.push('\n');
    }
    out
}

/// Downloads folder if it exists, otherwise the home directory.
fn target_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(target_os = "linux")]
    if let Some(dir) = xdg_download_dir(&home) {
        return dir;
    }
    let downloads = home.join("Downloads");
    if downloads.is_dir() { downloads } else { home }
}

/// Reads `XDG_DOWNLOAD_DIR` from `user-dirs.dirs` (localized folder names).
#[cfg(target_os = "linux")]
fn xdg_download_dir(home: &std::path::Path) -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let content = std::fs::read_to_string(config.join("user-dirs.dirs")).ok()?;
    let value = content
        .lines()
        .find_map(|l| l.strip_prefix("XDG_DOWNLOAD_DIR="))?
        .trim_matches('"')
        .replace("$HOME", &home.to_string_lossy());
    let dir = PathBuf::from(value);
    dir.is_dir().then_some(dir)
}

fn new_csv(dir: &std::path::Path, prefix: &str) -> io::Result<(PathBuf, File)> {
    let stamp: String = crate::util::fmt_unix_time(crate::util::now_unix())
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    create_unique(dir, &format!("vigil-{prefix}-{stamp}"))
}

fn create_unique(dir: &std::path::Path, stem: &str) -> io::Result<(PathBuf, File)> {
    let mut path = dir.join(format!("{stem}.csv"));
    for n in 1u64.. {
        match File::create_new(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                path = dir.join(format!("{stem}-{n}.csv"))
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

pub fn write_csv(procs: &[Process]) -> io::Result<PathBuf> {
    let (path, mut f) = new_csv(&target_dir(), "processes")?;
    f.write_all(to_csv(procs).as_bytes())?;
    Ok(path)
}

pub struct Recording {
    pub path: PathBuf,
    file: File,
}

impl Recording {
    pub fn start() -> io::Result<Self> {
        Self::in_dir(&target_dir())
    }

    fn in_dir(dir: &std::path::Path) -> io::Result<Self> {
        let (path, mut file) = new_csv(dir, "performance")?;
        file.write_all(b"unix_ms,kind,device,usage_percent,used_bytes,total_bytes,read_bps,write_bps,rx_bps,tx_bps,temperature_c\n")?;
        Ok(Self { path, file })
    }

    pub fn record(&mut self, s: &Snapshot) -> io::Result<()> {
        use std::fmt::Write as _;
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let mut rows = String::new();
        let mut row = |kind: &str, id: &str, v: Metrics| {
            writeln!(
                rows,
                "{ms},{kind},{},{},{},{},{},{},{},{},{}",
                csv_field(id),
                optional(v.usage),
                optional(v.used),
                optional(v.total),
                optional(v.read),
                optional(v.write),
                optional(v.rx),
                optional(v.tx),
                optional(v.temperature)
            )
            .unwrap();
        };
        row(
            "cpu",
            "",
            Metrics {
                usage: Some(s.cpu.total),
                temperature: s.cpu.temperature,
                ..Default::default()
            },
        );
        row(
            "memory",
            "",
            Metrics {
                used: Some(s.mem.used),
                total: Some(s.mem.total),
                temperature: s.mem.temperature,
                ..Default::default()
            },
        );
        for d in &s.disks {
            row(
                "disk",
                &d.id,
                Metrics {
                    usage: d.active,
                    read: Some(d.read_bps),
                    write: Some(d.write_bps),
                    temperature: d.temperature,
                    ..Default::default()
                },
            );
        }
        for n in &s.nets {
            row(
                "network",
                &n.id,
                Metrics {
                    rx: Some(n.rx_bps),
                    tx: Some(n.tx_bps),
                    temperature: n.temperature,
                    ..Default::default()
                },
            );
        }
        for g in &s.gpus {
            row(
                "gpu",
                &g.id,
                Metrics {
                    usage: g.util,
                    used: g.mem_used,
                    total: g.mem_total,
                    temperature: g.temperature,
                    ..Default::default()
                },
            );
        }
        for t in s
            .sensors
            .iter()
            .filter(|t| t.kind == SensorKind::Temperature)
        {
            row(
                "sensor",
                &format!("{} {}", t.chip, t.label),
                Metrics {
                    temperature: Some(t.value),
                    ..Default::default()
                },
            );
        }
        self.file.write_all(rows.as_bytes())
    }
}

#[derive(Default)]
struct Metrics {
    usage: Option<f32>,
    used: Option<u64>,
    total: Option<u64>,
    read: Option<f64>,
    write: Option<f64>,
    rx: Option<f64>,
    tx: Option<f64>,
    temperature: Option<f32>,
}

fn optional(v: Option<impl ToString>) -> String {
    v.map(|value| value.to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn collisions_preserve_existing_files() {
        let dir = crate::update::private_temp_dir("vigil-csv-").unwrap();
        let (first, mut file) = create_unique(&dir, "sample").unwrap();
        file.write_all(b"original").unwrap();
        drop(file);
        for i in 1..=2 {
            assert_eq!(
                create_unique(&dir, "sample").unwrap().0,
                dir.join(format!("sample-{i}.csv"))
            );
        }
        assert_eq!(fs::read(first).unwrap(), b"original");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recording_tracks_devices_across_samples() {
        use crate::model::{DiskSample, GpuSample, NetSample, SensorReading};
        let dir = crate::update::private_temp_dir("vigil-record-").unwrap();
        let mut csv = Recording::in_dir(&dir).unwrap();
        let mut s = Snapshot::empty(Default::default());
        s.cpu.total = 12.5;
        s.mem.used = 8;
        s.mem.total = 16;
        s.disks.push(DiskSample {
            id: "disk".into(),
            read_bps: 20.,
            write_bps: 30.,
            ..Default::default()
        });
        s.nets.push(NetSample {
            id: "eth".into(),
            rx_bps: 40.,
            tx_bps: 50.,
            ..Default::default()
        });
        s.gpus.push(GpuSample {
            id: "gpu".into(),
            temperature: Some(60.),
            ..Default::default()
        });
        s.sensors.push(SensorReading {
            chip: "chip".into(),
            label: "core".into(),
            kind: SensorKind::Temperature,
            value: 45.,
            high: None,
            crit: None,
        });
        csv.record(&s).unwrap();
        s.disks.clear();
        csv.record(&s).unwrap();
        let data = fs::read_to_string(&csv.path).unwrap();
        drop(csv);
        fs::remove_dir_all(dir).unwrap();
        let rows: Vec<_> = data
            .lines()
            .skip(1)
            .map(|line| {
                assert_eq!(line.split(',').count(), 11);
                let (time, rest) = line.split_once(',').unwrap();
                assert!(time.parse::<u128>().unwrap() > 0);
                rest
            })
            .collect();
        assert_eq!(rows.len(), 11);
        assert_eq!(
            &rows[..6],
            &[
                "cpu,,12.5,,,,,,,",
                "memory,,,8,16,,,,,",
                "disk,disk,,,,20,30,,,",
                "network,eth,,,,,,40,50,",
                "gpu,gpu,,,,,,,,60",
                "sensor,chip core,,,,,,,,45"
            ]
        );
        assert!(!rows[6..].iter().any(|r| r.starts_with("disk,")));
    }

    #[test]
    fn escaping() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }
}

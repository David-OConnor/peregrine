//! Applications reported by the OS's GUI. For the *Applications* pane.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    thread,
    time::Instant,
};

use egui::ColorImage;

use crate::system_status::{
    self, ProcessId, ProcessReader,
    processes::{CpuSince, Reading},
};

#[cfg(target_os = "linux")]
#[path = "applications/linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "applications/macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "applications/windows.rs"]
mod platform;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use platform::Target;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
type Target = ();

pub const ICON_PIXELS: u32 = 32;

pub struct Application {
    pub name: String,
    pub icon: Option<ColorImage>,
}

/// What an app's processes are using, with those they started.
#[derive(Clone, Copy)]
pub struct Usage {
    /// Percent of the whole machine's CPU, since the last sample. None at the
    /// first.
    pub cpu: Option<f32>,
    /// Bytes, as [system_status::PROCESS_MEMORY].
    pub memory: u64,
}

#[derive(Default)]
pub struct Snapshot {
    pub apps: HashMap<String, Arc<Application>>,
    /// By the same keys. Missing where an app's processes can't be read.
    pub usage: HashMap<String, Usage>,
    /// By the same keys: what [activate] brings forward. Frontmost first, where
    /// known.
    targets: HashMap<String, Vec<Target>>,
    /// By the same keys: the processes its usage counts.
    processes: HashMap<String, Vec<ProcessId>>,
    pub notice: Option<&'static str>,
}

impl Snapshot {
    /// How many processes [terminate] ends for app `id`.
    pub fn process_count(&self, id: &str) -> usize {
        self.processes.get(id).map_or(0, Vec::len)
    }
}

/// Reads processes, for the CPU time they use between samples.
#[derive(Default)]
pub struct Meter {
    reader: ProcessReader,
    cpu: CpuSince,
    last: Option<Instant>,
}

pub fn sample(previous: &Snapshot, meter: &mut Meter) -> Result<Snapshot, String> {
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    {
        let mut apps = RunningApps {
            previous: &previous.apps,
            current: HashMap::new(),
            owners: HashMap::new(),
            targets: HashMap::new(),
            shell: None,
        };
        let notice = platform::collect(&mut apps)?;
        let (usage, processes) = meter.measure(&apps.owners, apps.shell);

        Ok(Snapshot {
            apps: apps.current,
            usage,
            targets: apps.targets,
            processes,
            notice,
        })
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (previous, meter);
        Err("Running applications are unavailable on this platform.".into())
    }
}

/// Brings app `id` to the front, unminimizing it.
pub fn activate(snapshot: &Snapshot, id: &str) -> Result<(), String> {
    let Some(targets) = snapshot.targets.get(id).filter(|t| !t.is_empty()) else {
        return Err("The application has closed.".into());
    };

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    {
        platform::activate(targets)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = targets;
        Err("Applications can't be activated on this platform.".into())
    }
}

/// Ends app `id`'s processes, and those they started.
pub fn terminate(snapshot: &Snapshot, id: &str) -> Result<(), String> {
    let Some(processes) = snapshot.processes.get(id).filter(|p| !p.is_empty()) else {
        return Err("The application has closed.".into());
    };

    system_status::terminate(processes)
}

/// How to find an app's processes.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[derive(PartialEq)]
enum Owner {
    /// One with a window of the app's.
    Pid(u32),
    /// Where the desktop doesn't say: each of this name, ignoring case.
    #[cfg(target_os = "linux")]
    Name(String),
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
struct RunningApps<'a> {
    previous: &'a HashMap<String, Arc<Application>>,
    current: HashMap<String, Arc<Application>>,
    owners: HashMap<String, Vec<Owner>>,
    targets: HashMap<String, Vec<Target>>,
    /// The desktop shell's process. What it starts is the user's, not its.
    shell: Option<u32>,
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl RunningApps<'_> {
    /// Several windows can belong to the same app. Reuse its native
    /// metadata while it remains in the list. Add frontmost first.
    fn add(
        &mut self,
        id: String,
        owner: Option<Owner>,
        target: Target,
        load: impl FnOnce() -> Application,
    ) {
        if let Some(owner) = owner {
            let owners = self.owners.entry(id.clone()).or_default();

            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }

        self.targets.entry(id.clone()).or_default().push(target);

        self.current.entry(id).or_insert_with_key(|id| {
            self.previous
                .get(id)
                .cloned()
                .unwrap_or_else(|| Arc::new(load()))
        });
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl Meter {
    /// Each app's use: its `owners`', and that of the processes they started.
    /// A process counts for the nearest app it descends from, so an app
    /// started by another counts as itself. With each app's processes counted.
    fn measure(
        &mut self,
        owners: &HashMap<String, Vec<Owner>>,
        shell: Option<u32>,
    ) -> (HashMap<String, Usage>, HashMap<String, Vec<ProcessId>>) {
        let Some(readings) = self.reader.read() else {
            return Default::default();
        };

        let now = Instant::now();
        let seconds = self
            .last
            .and_then(|last| system_status::recording_seconds(last, now));
        self.last = Some(now);

        let mut roots = HashMap::with_capacity(owners.len());

        for (id, owners) in owners {
            let mut pids = Vec::new();

            for owner in owners {
                match owner {
                    Owner::Pid(pid) => pids.push(*pid),
                    #[cfg(target_os = "linux")]
                    Owner::Name(name) => pids.extend(
                        readings
                            .iter()
                            .filter(|reading| reading.name.eq_ignore_ascii_case(name))
                            .map(|reading| reading.pid),
                    ),
                }
            }

            pids.sort_unstable();
            pids.dedup();
            roots.insert(id, pids);
        }

        let is_root: HashSet<u32> = roots.values().flatten().copied().collect();
        let by_pid: HashMap<u32, &Reading> = readings.iter().map(|r| (r.pid, r)).collect();
        // Each root's CPU nanoseconds and bytes, with those of what it started.
        let mut totals: HashMap<u32, (u64, u64)> = HashMap::new();
        let mut counted: HashMap<u32, Vec<ProcessId>> = HashMap::new();

        for reading in &readings {
            let used = self.cpu.add(reading);

            let Some(root) = root(reading, &is_root, &by_pid) else {
                continue;
            };

            if shell == Some(root) && reading.pid != root {
                continue;
            }

            let total = totals.entry(root).or_default();
            total.0 = total.0.saturating_add(used);
            total.1 = total.1.saturating_add(reading.memory);
            counted
                .entry(root)
                .or_default()
                .push((reading.pid, reading.started));
        }

        self.cpu.finish();

        let cpus = thread::available_parallelism().map_or(1, |cpus| cpus.get());

        let processes = roots
            .iter()
            .map(|(&id, pids)| {
                let processes = pids
                    .iter()
                    .filter_map(|pid| counted.get(pid))
                    .flatten()
                    .copied()
                    .collect();

                (id.clone(), processes)
            })
            .collect();

        let usage = roots
            .into_iter()
            .filter_map(|(id, pids)| {
                let (cpu_ns, memory) = pids
                    .iter()
                    .filter_map(|pid| totals.get(pid).copied())
                    .reduce(|a, b| (a.0.saturating_add(b.0), a.1.saturating_add(b.1)))?;
                let cpu = seconds.map(|seconds| {
                    (100. * cpu_ns as f64 / 1e9 / (seconds * cpus as f64)).min(100.) as f32
                });

                Some((id.clone(), Usage { cpu, memory }))
            })
            .collect();

        (usage, processes)
    }
}

/// The nearest of `roots` that `reading` is, or descends from.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn root(reading: &Reading, roots: &HashSet<u32>, by_pid: &HashMap<u32, &Reading>) -> Option<u32> {
    let mut process = reading;

    // Bounded, should reused ids ever make a loop.
    for _ in 0..64 {
        if roots.contains(&process.pid) {
            return Some(process.pid);
        }

        process = by_pid
            .get(&process.parent)
            .copied()
            .filter(|parent| parent.pid != process.pid && parent.started <= process.started)?;
    }

    None
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn raster_icon(image: image::DynamicImage) -> ColorImage {
    let image = image.thumbnail(ICON_PIXELS, ICON_PIXELS).into_rgba8();
    ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    )
}

//! Application shell: navigation, header, status bar, settings application and the
//! execution of user actions (in background threads so the UI never blocks).

use crate::history::{AppHistory, History, ProcessHistory};
use crate::model::{ProcSignal, ProcessDetails, Service, Snapshot, StartupEntry, StaticInfo};
use crate::platform::{self, ActionError, ActionResult};
use crate::sampler::{Command, Event, Sampler};
use crate::settings::{Page, ProcessColumns, Settings, ThemeChoice, UpdateSpeed};
use crate::ui::dialogs::{
    AffinityDialog, Confirm, Dialogs, Outcome, PropertiesWindow, Retry, RunTask,
};
use crate::ui::widgets::colors;
use crate::ui::{self, Action, View, theme};
use egui::{Align, Key, Layout, Modifiers, RichText, Ui, ViewportCommand};
use egui_phosphor::regular as icon;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const SETTINGS_KEY: &str = "vigil.settings";
const APP_HISTORY_KEY: &str = "vigil.app_history";
/// Where eframe keeps the window geometry (written before `App::save`).
const WINDOW_KEY: &str = "window";

enum Refresh {
    None,
    Processes,
    Startup,
    Services,
}

enum JobResult {
    Done {
        what: String,
        result: ActionResult,
        retry: Option<Retry>,
        refresh: Refresh,
    },
    Startup(Vec<StartupEntry>, Option<String>),
    Services(bool, Result<Vec<Service>, String>),
    Details(u32, ProcessDetails),
    Affinity(u32, Result<Vec<bool>, ActionError>),
}

#[derive(PartialEq)]
struct Applied {
    theme: ThemeChoice,
    zoom: f32,
    on_top: bool,
    speed: UpdateSpeed,
}

/// Header toolbar buttons as (icon, label).
const VIEW_BUTTON: (&str, &str) = (icon::SLIDERS_HORIZONTAL, "View");
const EFFICIENCY_BUTTON: (&str, &str) = (icon::LEAF, "Efficiency mode");
const END_BUTTON: (&str, &str) = (icon::X_CIRCLE, "End task");
const RUN_BUTTON: (&str, &str) = (icon::PLUS, "Run new task");

const SEARCH_MIN_WIDTH: f32 = 120.0;
const SEARCH_MAX_WIDTH: f32 = 320.0;
/// Width the search field needs around the text: margins, magnifier and clear button.
const SEARCH_CHROME: f32 = 80.0;

fn toolbar_label((icon, label): (&str, &str), icons_only: bool) -> String {
    if icons_only {
        icon.to_owned()
    } else {
        format!("{icon} {label}")
    }
}

/// Width of the page's buttons on the right of the header, including the "more" menu.
fn toolbar_width(ui: &Ui, page: Page, icons_only: bool) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let spacing = ui.spacing();
    let button = |text: String, font: egui::FontId| {
        let galley = ui
            .painter()
            .layout_no_wrap(text, font, egui::Color32::PLACEHOLDER);
        (galley.size().x + 2.0 * spacing.button_padding.x).max(spacing.interact_size.x)
    };
    let buttons: &[(&str, &str)] = match page {
        Page::Processes | Page::Details => {
            &[VIEW_BUTTON, EFFICIENCY_BUTTON, END_BUTTON, RUN_BUTTON]
        }
        Page::Settings => &[],
        _ => &[RUN_BUTTON],
    };
    let more = button(
        icon::DOTS_THREE_OUTLINE.to_owned(),
        egui::FontId::proportional(16.0),
    );
    buttons.iter().fold(more, |width, &b| {
        width + spacing.item_spacing.x + button(toolbar_label(b, icons_only), font.clone())
    })
}

#[derive(Debug, PartialEq)]
struct HeaderFit {
    icons_only: bool,
    search_inline: bool,
}

/// Decides how the header fits into `room`, the width right of the page title: first the
/// buttons lose their labels, then the search field gets its own row.
fn header_fit(room: f32, labelled: f32, icons: f32) -> HeaderFit {
    // The gap between the search field and the buttons.
    let search = SEARCH_MIN_WIDTH + SEARCH_CHROME + 8.0;
    if room >= labelled + search {
        HeaderFit {
            icons_only: false,
            search_inline: true,
        }
    } else if room >= icons + search {
        HeaderFit {
            icons_only: true,
            search_inline: true,
        }
    } else {
        HeaderFit {
            icons_only: room < labelled,
            search_inline: false,
        }
    }
}

/// Compact window requested on the command line.
#[derive(Clone, Copy)]
pub enum StartCompact {
    Summary,
    Graph(ui::performance::DeviceKind),
}

impl StartCompact {
    pub fn mode(self) -> ui::performance::Compact {
        match self {
            StartCompact::Summary => ui::performance::Compact::Summary,
            StartCompact::Graph(_) => ui::performance::Compact::Graph,
        }
    }

    pub fn window_size(self) -> [f32; 2] {
        match self {
            StartCompact::Summary => [280.0, 560.0],
            StartCompact::Graph(_) => ui::performance::GRAPH_WINDOW_SIZE,
        }
    }
}

pub struct VigilApp {
    settings: Settings,
    updater: crate::update::Updater,
    applied: Option<Applied>,
    page: Page,
    sampler: Sampler,
    recording: Option<std::path::PathBuf>,
    snap: Arc<Snapshot>,
    has_data: bool,
    history: History,
    app_history: AppHistory,
    proc_history: ProcessHistory,
    icons: ui::icons::Icons,
    search: String,
    search_lower: String,
    focus_search: bool,
    processes: ui::processes::State,
    performance: ui::performance::State,
    app_hist: ui::app_history::State,
    startup: ui::startup::State,
    users: ui::users::State,
    details: ui::details::State,
    services: ui::services::State,
    dialogs: Dialogs,
    jobs_tx: Sender<JobResult>,
    jobs_rx: Receiver<JobResult>,
    status: Option<(String, Instant, bool)>,
    ctx: egui::Context,
    can_elevate: bool,
    running_jobs: usize,
    process_every: u32,
    /// Performance page shown alone in a small window.
    compact: Option<ui::performance::Compact>,
    /// Requested from a menu, applied after the frame's UI.
    compact_request: Option<Option<ui::performance::Compact>>,
    /// Window size and maximized state to return to from the compact window.
    restore: Option<(Option<egui::Vec2>, bool)>,
    /// eframe's stored geometry of the full window, written back while compact so the
    /// next start does not open at the small size.
    full_window: Option<String>,
    /// Started compact: size the window once the devices are known (eframe restores the
    /// stored geometry of the full window at startup).
    size_compact_on_data: bool,
}

impl VigilApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        start_page: Option<Page>,
        start_compact: Option<StartCompact>,
    ) -> VigilApp {
        theme::install(&cc.egui_ctx);
        let mut settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, SETTINGS_KEY))
            .unwrap_or_default();
        settings.sanitize();
        let app_history: AppHistory = cc
            .storage
            .and_then(|s| eframe::get_value(s, APP_HISTORY_KEY))
            .unwrap_or_default();
        let full_window = cc.storage.and_then(|s| s.get_string(WINDOW_KEY));
        let ctx = cc.egui_ctx.clone();
        let wake_ctx = ctx.clone();
        let sampler = Sampler::spawn(
            settings.update_speed.interval(),
            settings.update_speed == UpdateSpeed::Paused,
            move || wake_ctx.request_repaint(),
        );
        let (jobs_tx, jobs_rx) = mpsc::channel();
        let updater = {
            let wake = ctx.clone();
            let state = eframe::storage_dir(crate::APP_ID)
                .unwrap_or_else(std::env::temp_dir)
                .join("last-update-check");
            crate::update::Updater::new(settings.check_updates, state, move || {
                wake.request_repaint()
            })
        };
        let mut performance = ui::performance::State::default();
        let compact = start_compact.map(|c| match c {
            StartCompact::Summary => ui::performance::Compact::Summary,
            StartCompact::Graph(kind) => {
                performance.pending_kind = Some(kind);
                ui::performance::Compact::Graph
            }
        });
        VigilApp {
            updater,
            page: if compact.is_some() {
                Page::Performance
            } else {
                start_page.unwrap_or(settings.start_page)
            },
            settings,
            applied: None,
            sampler,
            recording: None,
            snap: Arc::new(Snapshot::empty(Arc::new(StaticInfo::default()))),
            has_data: false,
            history: History::default(),
            app_history,
            proc_history: ProcessHistory::default(),
            icons: Default::default(),
            search: String::new(),
            search_lower: String::new(),
            focus_search: false,
            processes: Default::default(),
            performance,
            app_hist: Default::default(),
            startup: Default::default(),
            users: Default::default(),
            details: Default::default(),
            services: Default::default(),
            dialogs: Dialogs::default(),
            jobs_tx,
            jobs_rx,
            status: None,
            ctx,
            can_elevate: platform::can_elevate(),
            running_jobs: 0,
            process_every: 1,
            compact,
            compact_request: None,
            // Started compact: "Full view" opens the usual window size.
            restore: compact.map(|_| (Some(crate::FULL_WINDOW_SIZE.into()), false)),
            full_window,
            size_compact_on_data: compact.is_some(),
        }
    }

    fn spawn_job(&mut self, f: impl FnOnce() -> JobResult + Send + 'static) {
        let tx = self.jobs_tx.clone();
        let ctx = self.ctx.clone();
        self.running_jobs += 1;
        let spawned = std::thread::Builder::new()
            .name("vigil-job".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
                    .unwrap_or_else(|_| JobResult::Done {
                        what: "Operation".into(),
                        result: Err(ActionError::Other("internal error".into())),
                        retry: None,
                        refresh: Refresh::None,
                    });
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.running_jobs -= 1;
            self.set_status("Could not start a background task".into(), true);
        }
    }

    fn set_status(&mut self, msg: String, error: bool) {
        self.status = Some((msg, Instant::now(), error));
    }

    /// Pulls new snapshots and job results. Runs even while the window is hidden.
    fn pump(&mut self) {
        for event in self.sampler.drain() {
            let snap = match event {
                Event::Sample(snap) => snap,
                Event::RecordingStarted(path) => {
                    self.recording = Some(path);
                    continue;
                }
                Event::RecordingStopped(path) => {
                    self.recording = None;
                    self.set_status(format!("Recording saved to {}", path.display()), false);
                    continue;
                }
                Event::RecordingFailed(e) => {
                    self.recording = None;
                    self.set_status(format!("Recording failed: {e}"), true);
                    continue;
                }
            };
            self.history.record(&snap, self.settings.graph_points);
            // Process lists are reused between throttled scans; count each scan once.
            if snap.procs_seq != self.snap.procs_seq {
                self.app_history.record(&snap);
                self.record_selection(&snap);
            }
            self.snap = snap;
            self.has_data = true;
        }
        while let Ok(job) = self.jobs_rx.try_recv() {
            self.running_jobs = self.running_jobs.saturating_sub(1);
            self.handle_job(job);
        }
    }

    /// Tracks CPU/memory/disk of the selected process for the detail pane graphs.
    fn record_selection(&mut self, snap: &Snapshot) {
        let sel = self.processes.selected.clone();
        if self.proc_history.key != sel {
            self.proc_history = ProcessHistory {
                key: sel.clone(),
                ..Default::default()
            };
        }
        if let Some(sel) = sel
            && let Some((cpu, mem, disk)) = ui::processes::selection_values(&sel, &snap.procs)
        {
            let cap = self.settings.graph_points;
            self.proc_history.cpu.push(cpu, cap);
            self.proc_history.mem.push(mem as f32, cap);
            self.proc_history.disk.push(disk as f32, cap);
        }
    }

    fn handle_job(&mut self, job: JobResult) {
        match job {
            JobResult::Done {
                what,
                result,
                retry,
                refresh,
            } => {
                match result {
                    Ok(()) => self.set_status(format!("{what}: done"), false),
                    Err(ActionError::PermissionDenied(e)) if retry.is_some() => {
                        self.dialogs.elevate = Some((what, e, retry.expect("checked")));
                    }
                    Err(e) => {
                        self.set_status(format!("{what} failed: {e}"), true);
                        self.dialogs.message = Some((format!("{what} failed"), e.to_string()));
                    }
                }
                match refresh {
                    Refresh::None => {}
                    Refresh::Processes => self.sampler.send(Command::RefreshNow),
                    Refresh::Startup => self.handle_action(Action::RefreshStartup),
                    Refresh::Services => self.handle_action(Action::RefreshServices),
                }
            }
            JobResult::Startup(list, boot) => {
                self.startup.list = Some(list);
                if boot.is_some() {
                    self.startup.boot_summary = boot;
                }
                self.startup.loading = false;
            }
            JobResult::Services(user, list) => {
                self.services.list = Some(list);
                self.services.loaded_for_user = user;
                self.services.loading = false;
                self.services.last_loaded = Some(Instant::now());
            }
            JobResult::Details(pid, details) => {
                if let Some(w) = self.dialogs.properties.iter_mut().find(|w| w.pid == pid) {
                    w.details = Some(details);
                }
            }
            JobResult::Affinity(pid, mask) => {
                if let Some(d) = self.dialogs.affinity.as_mut().filter(|d| d.pid == pid) {
                    d.mask = Some(mask.map_err(|e| e.to_string()));
                }
            }
        }
    }

    fn handle_action(&mut self, action: Action) {
        match action {
            Action::Signal { pids, sig, target } => {
                let needs_confirm = self.settings.confirm_end_task
                    && matches!(sig, ProcSignal::Terminate | ProcSignal::Kill);
                if needs_confirm {
                    self.dialogs.confirm = Some(Confirm {
                        action: Action::Signal { pids, sig, target },
                        dont_ask: false,
                    });
                } else {
                    self.do_signal(pids, sig, target, false);
                }
            }
            Action::SetPriority(pid, prio) => self.spawn_job(move || JobResult::Done {
                what: format!("Set priority of PID {pid}"),
                result: platform::set_priority(pid, prio, false),
                retry: Some(Retry::Priority(pid, prio)),
                refresh: Refresh::Processes,
            }),
            Action::SetEfficiency(pids, on) => self.spawn_job(move || {
                let mut result = Ok(());
                for pid in &pids {
                    if let Err(e) = platform::set_efficiency(*pid, on) {
                        result = Err(e);
                    }
                }
                JobResult::Done {
                    what: if on {
                        "Enable efficiency mode"
                    } else {
                        "Disable efficiency mode"
                    }
                    .into(),
                    result,
                    retry: None,
                    refresh: Refresh::Processes,
                }
            }),
            Action::OpenAffinity(pid, name) => {
                self.dialogs.affinity = Some(AffinityDialog {
                    pid,
                    name,
                    mask: None,
                });
                self.spawn_job(move || JobResult::Affinity(pid, platform::get_affinity(pid)));
            }
            Action::OpenProperties(pid, name) => {
                if !self.dialogs.properties.iter().any(|w| w.pid == pid) {
                    self.dialogs.properties.push(PropertiesWindow {
                        pid,
                        name,
                        details: None,
                        open: true,
                        tab: Default::default(),
                        filter: String::new(),
                    });
                }
                self.spawn_job(move || JobResult::Details(pid, platform::process_details(pid)));
            }
            Action::OpenLocation(path) => {
                if let Err(e) = platform::open_location(&path) {
                    self.set_status(format!("Open file location failed: {e}"), true);
                }
            }
            Action::SearchOnline(query) => {
                let url = format!(
                    "https://duckduckgo.com/?q={}",
                    crate::util::url_encode(&query)
                );
                if let Err(e) = platform::open_url(&url) {
                    self.set_status(format!("Could not open the browser: {e}"), true);
                }
            }
            Action::Copy(text) => {
                self.ctx.copy_text(text);
                self.set_status("Copied to clipboard".into(), false);
            }
            Action::GoToDetails(pid) => {
                self.page = Page::Details;
                self.details.selected = Some(pid);
                self.details.scroll_to = Some(pid);
                self.clear_search();
            }
            Action::GoToService(name) => {
                self.page = Page::Services;
                self.services.selected = Some(name.clone());
                self.services.scroll_to = Some(name);
                self.clear_search();
            }
            Action::RunTaskDialog => {
                self.dialogs.run_task = Some(RunTask {
                    command: String::new(),
                    elevated: false,
                    focus: true,
                });
            }
            Action::ServiceControl { name, user, action } => {
                self.spawn_job(move || JobResult::Done {
                    what: format!("{} {name}", action.label()),
                    result: platform::service_control(&name, user, action),
                    retry: None,
                    refresh: Refresh::Services,
                })
            }
            Action::RefreshServices => {
                if !self.services.loading {
                    self.services.loading = true;
                    let user = self.settings.show_user_services;
                    self.spawn_job(move || {
                        JobResult::Services(user, platform::services_list(user))
                    });
                }
            }
            Action::RefreshStartup => {
                if !self.startup.loading {
                    self.startup.loading = true;
                    let want_boot = self.startup.boot_summary.is_none();
                    self.spawn_job(move || {
                        let boot = if want_boot {
                            platform::last_boot_summary()
                        } else {
                            None
                        };
                        JobResult::Startup(platform::startup_list(), boot)
                    });
                }
            }
            Action::StartupSetEnabled(entry, enabled) => self.spawn_job(move || JobResult::Done {
                what: format!(
                    "{} {}",
                    if enabled { "Enable" } else { "Disable" },
                    entry.name
                ),
                result: platform::startup_set_enabled(&entry, enabled),
                retry: None,
                refresh: Refresh::Startup,
            }),
            Action::StartupRemove(entry) => self.spawn_job(move || JobResult::Done {
                what: format!("Remove {}", entry.name),
                result: platform::startup_remove(&entry),
                retry: None,
                refresh: Refresh::Startup,
            }),
            Action::StartupAddDialog => {
                self.dialogs.add_startup = Some((String::new(), String::new()))
            }
            Action::ResetAppHistory => {
                self.app_history.reset();
                self.set_status("Usage history deleted".into(), false);
            }
            Action::RefreshNow => self.sampler.send(Command::RefreshNow),
            Action::ExportCsv => {
                let procs = self.snap.procs.clone();
                self.spawn_job(move || {
                    let result = crate::export::write_csv(&procs);
                    JobResult::Done {
                        what: match &result {
                            Ok(path) => {
                                format!("Exported {} processes to {}", procs.len(), path.display())
                            }
                            Err(_) => "Export process list".into(),
                        },
                        result: result
                            .map(|_| ())
                            .map_err(|e| ActionError::Other(e.to_string())),
                        retry: None,
                        refresh: Refresh::None,
                    }
                });
            }
        }
    }

    fn do_signal(&mut self, pids: Vec<u32>, sig: ProcSignal, target: String, elevated: bool) {
        self.spawn_job(move || {
            let mut denied = Vec::new();
            let mut other: Option<ActionError> = None;
            for pid in &pids {
                match platform::send_signal(*pid, sig, elevated) {
                    Ok(()) => {}
                    Err(ActionError::PermissionDenied(_)) => denied.push(*pid),
                    Err(e) => other = Some(e),
                }
            }
            let what = format!("{} {target}", sig.label());
            let result = if !denied.is_empty() {
                Err(ActionError::PermissionDenied(format!(
                    "you are not allowed to signal {} process(es)",
                    denied.len()
                )))
            } else if let Some(e) = other.filter(|_| pids.len() == 1) {
                Err(e)
            } else {
                Ok(())
            };
            JobResult::Done {
                what,
                result,
                retry: (!denied.is_empty() && !elevated).then_some(Retry::Signal(denied, sig)),
                refresh: Refresh::Processes,
            }
        });
    }

    fn handle_outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Confirmed(action, dont_ask) => {
                if dont_ask {
                    self.settings.confirm_end_task = false;
                }
                if let Action::Signal { pids, sig, target } = action {
                    self.do_signal(pids, sig, target, false);
                }
            }
            Outcome::Elevate(retry) => match retry {
                Retry::Signal(pids, sig) => {
                    self.do_signal(pids, sig, "(as administrator)".into(), true)
                }
                Retry::Priority(pid, prio) => self.spawn_job(move || JobResult::Done {
                    what: format!("Set priority of PID {pid}"),
                    result: platform::set_priority(pid, prio, true),
                    retry: None,
                    refresh: Refresh::Processes,
                }),
                Retry::Affinity(pid, mask) => self.spawn_job(move || JobResult::Done {
                    what: format!("Set affinity of PID {pid}"),
                    result: platform::set_affinity(pid, &mask, true),
                    retry: None,
                    refresh: Refresh::None,
                }),
            },
            Outcome::RunTask(cmd, elevated) => {
                if self.settings.minimize_on_use {
                    self.ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
                self.spawn_job(move || JobResult::Done {
                    what: format!("Run \"{cmd}\""),
                    result: platform::run_task(&cmd, elevated),
                    retry: None,
                    refresh: Refresh::Processes,
                });
            }
            Outcome::AddStartup(name, cmd) => self.spawn_job(move || JobResult::Done {
                what: format!("Add {name}"),
                result: platform::startup_add(&name, &cmd),
                retry: None,
                refresh: Refresh::Startup,
            }),
            Outcome::SetAffinity(pid, mask) => self.spawn_job(move || {
                let result = platform::set_affinity(pid, &mask, false);
                JobResult::Done {
                    what: format!("Set affinity of PID {pid}"),
                    retry: Some(Retry::Affinity(pid, mask)),
                    result,
                    refresh: Refresh::None,
                }
            }),
        }
    }

    fn clear_search(&mut self) {
        self.search.clear();
        self.search_lower.clear();
    }

    fn apply_settings(&mut self, ctx: &egui::Context) {
        // Keep the zoom setting in sync with egui's built-in Ctrl +/- zoom.
        if let Some(a) = &self.applied {
            let z = ctx.zoom_factor();
            if (z - a.zoom).abs() > 0.001 && (self.settings.zoom - a.zoom).abs() < 0.001 {
                self.settings.zoom = z.clamp(0.6, 2.5);
            }
        }
        let want = Applied {
            theme: self.settings.theme,
            zoom: self.settings.zoom,
            on_top: self.settings.always_on_top
                || (self.compact.is_some() && self.settings.compact_on_top),
            speed: self.settings.update_speed,
        };
        let first = self.applied.is_none();
        let prev = self.applied.take();
        if first || prev.as_ref().is_some_and(|p| p.theme != want.theme) {
            ctx.set_theme(match want.theme {
                ThemeChoice::System => egui::ThemePreference::System,
                ThemeChoice::Light => egui::ThemePreference::Light,
                ThemeChoice::Dark => egui::ThemePreference::Dark,
            });
        }
        if first
            || prev
                .as_ref()
                .is_some_and(|p| (p.zoom - want.zoom).abs() > 0.001)
        {
            ctx.set_zoom_factor(want.zoom);
        }
        if (first && want.on_top) || prev.as_ref().is_some_and(|p| p.on_top != want.on_top) {
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if want.on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            }));
            // Wayland has no "always on top" for clients; KWin can do it on request.
            let on = want.on_top;
            let wait = first;
            let _ = std::thread::Builder::new()
                .name("vigil-keep-above".into())
                .spawn(move || {
                    if wait {
                        // Let the compositor map the window first.
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    if let Some(Err(e)) = platform::keep_above_fallback(on) {
                        eprintln!("vigil: could not keep the window on top: {e}");
                    }
                });
        }
        if prev.as_ref().is_some_and(|p| p.speed != want.speed) {
            self.sampler
                .send(Command::SetInterval(want.speed.interval()));
            self.sampler
                .send(Command::SetPaused(want.speed == UpdateSpeed::Paused));
        }
        self.applied = Some(want);
    }

    /// Switches between the full window and a compact Performance window.
    fn set_compact(&mut self, ctx: &egui::Context, mode: Option<ui::performance::Compact>) {
        if mode == self.compact {
            return;
        }
        match mode {
            Some(m) => {
                if self.compact.is_none() {
                    self.restore = Some(ctx.input(|i| {
                        let v = i.viewport();
                        (v.inner_rect.map(|r| r.size()), v.maximized == Some(true))
                    }));
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
                    ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(
                        crate::COMPACT_MIN_SIZE.into(),
                    ));
                }
                self.page = Page::Performance;
                let size = ui::performance::compact_size(m, &self.view());
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
                ctx.send_viewport_cmd(ViewportCommand::Title(m.window_title().into()));
            }
            None => {
                ctx.send_viewport_cmd(ViewportCommand::Title(crate::WINDOW_TITLE.into()));
                ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(crate::MIN_WINDOW_SIZE.into()));
                if let Some((size, maximized)) = self.restore.take() {
                    if let Some(size) = size {
                        ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
                    }
                    if maximized {
                        ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
                    }
                }
            }
        }
        self.compact = mode;
    }

    fn handle_perf_request(&mut self, ctx: &egui::Context, req: ui::performance::Request) {
        use ui::performance::Request;
        match req {
            Request::Compact(m) => self.set_compact(ctx, Some(m)),
            Request::FullView => self.set_compact(ctx, None),
            Request::ToggleOnTop => self.settings.compact_on_top = !self.settings.compact_on_top,
        }
    }

    fn view(&self) -> View<'_> {
        View {
            snap: &self.snap,
            history: &self.history,
            app_history: &self.app_history,
            proc_history: &self.proc_history,
            settings: &self.settings,
            icons: &self.icons,
            search: &self.search_lower,
        }
    }

    fn keyboard(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if self.dialogs.any_modal_open() {
            return;
        }
        let typing = ctx.text_edit_focused();
        let (cmd_f, esc, del, shift_del, up, down, run, f5, quit, settings, page_key) = ctx
            .input_mut(|i| {
                let mut page = None;
                for (n, key) in [
                    Key::Num1,
                    Key::Num2,
                    Key::Num3,
                    Key::Num4,
                    Key::Num5,
                    Key::Num6,
                    Key::Num7,
                ]
                .into_iter()
                .enumerate()
                {
                    if i.consume_key(Modifiers::COMMAND, key) {
                        page = Some(n);
                    }
                }
                (
                    i.consume_key(Modifiers::COMMAND, Key::F),
                    i.key_pressed(Key::Escape),
                    !typing && i.consume_key(Modifiers::NONE, Key::Delete),
                    !typing && i.consume_key(Modifiers::SHIFT, Key::Delete),
                    !typing && i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    !typing && i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(Modifiers::COMMAND, Key::N),
                    i.consume_key(Modifiers::NONE, Key::F5),
                    i.consume_key(Modifiers::COMMAND, Key::Q),
                    i.consume_key(Modifiers::COMMAND, Key::Comma),
                    page,
                )
            });
        if cmd_f {
            self.focus_search = true;
        }
        if esc && !self.search.is_empty() {
            self.clear_search();
        }
        if esc && self.compact.is_some() {
            self.compact_request = Some(None);
        }
        if let Some(n) = page_key {
            self.page = Page::MAIN[n];
        }
        if settings {
            self.page = Page::Settings;
        }
        if run {
            actions.push(Action::RunTaskDialog);
        }
        if f5 {
            actions.push(Action::RefreshNow);
        }
        if quit {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if del || shift_del {
            let view = self.view();
            let action = match self.page {
                Page::Processes => self.processes.end_task_action(&view),
                Page::Details => self.details.end_task_action(&view),
                _ => None,
            };
            if let Some(Action::Signal { pids, target, .. }) = action {
                actions.push(Action::Signal {
                    pids,
                    sig: if shift_del {
                        ProcSignal::Kill
                    } else {
                        ProcSignal::Terminate
                    },
                    target,
                });
            }
        }
        if up || down {
            let delta = if up { -1 } else { 1 };
            match self.page {
                Page::Processes => {
                    let snap = self.snap.clone();
                    let view = View {
                        snap: &snap,
                        history: &self.history,
                        app_history: &self.app_history,
                        proc_history: &self.proc_history,
                        settings: &self.settings,
                        icons: &self.icons,
                        search: &self.search_lower,
                    };
                    self.processes.move_selection(&view, delta);
                }
                Page::Details => self.details.move_selection(delta),
                _ => {}
            }
        }
    }

    fn nav_rail(&mut self, ui: &mut Ui) {
        let collapsed = self.settings.nav_collapsed;
        let width = if collapsed { 52.0 } else { 184.0 };
        let dark = ui.visuals().dark_mode;
        egui::Panel::left("nav")
            .resizable(false)
            .exact_size(width)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::nav_fill(dark))
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 8,
                        top: 12,
                        bottom: 10,
                    }),
            )
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let (rect, resp) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 32.0),
                    egui::Sense::click(),
                );
                if resp.hovered() {
                    ui.painter()
                        .rect_filled(rect, 6.0, ui.visuals().widgets.hovered.weak_bg_fill);
                }
                ui.painter().text(
                    rect.left_center()
                        + egui::vec2(if collapsed { rect.width() / 2.0 } else { 16.0 }, 0.0),
                    egui::Align2::CENTER_CENTER,
                    icon::SIDEBAR_SIMPLE,
                    egui::FontId::proportional(16.0),
                    ui.visuals().weak_text_color(),
                );
                if !collapsed {
                    ui.painter().text(
                        rect.left_center() + egui::vec2(34.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        "Vigil",
                        theme::semibold(14.0),
                        ui.visuals().strong_text_color(),
                    );
                }
                if resp
                    .on_hover_text(if collapsed {
                        "Expand navigation"
                    } else {
                        "Collapse navigation"
                    })
                    .clicked()
                {
                    self.settings.nav_collapsed = !collapsed;
                }
                ui.add_space(14.0);
                for (i, page) in Page::MAIN.into_iter().enumerate() {
                    self.nav_button(ui, page, collapsed, Some(i + 1));
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    self.nav_button(ui, Page::Settings, collapsed, None);
                });
            });
    }

    fn nav_button(&mut self, ui: &mut Ui, page: Page, collapsed: bool, shortcut: Option<usize>) {
        let selected = self.page == page;
        let size = egui::vec2(ui.available_width(), 34.0);
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
        let visuals = ui.visuals();
        let fill = if selected {
            visuals.widgets.active.weak_bg_fill
        } else if resp.hovered() {
            visuals.widgets.hovered.weak_bg_fill
        } else {
            egui::Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, 6.0, fill);
        if selected {
            let bar = egui::Rect::from_min_size(
                rect.left_center() - egui::vec2(0.0, 7.0),
                egui::vec2(3.0, 14.0),
            );
            ui.painter().rect_filled(bar, 1.5, colors::ACCENT);
        }
        let fg = if selected {
            visuals.strong_text_color()
        } else {
            visuals.text_color().gamma_multiply(0.85)
        };
        let icon_pos =
            rect.left_center() + egui::vec2(if collapsed { size.x / 2.0 } else { 16.0 }, 0.0);
        ui.painter().text(
            icon_pos,
            egui::Align2::CENTER_CENTER,
            page.icon(),
            egui::FontId::proportional(16.0),
            if selected { colors::ACCENT } else { fg },
        );
        // A small dot instead of a pop-up when a new version is out.
        let update_ready = page == Page::Settings && self.updater.available().is_some();
        if update_ready {
            ui.painter()
                .circle_filled(icon_pos + egui::vec2(7.0, -7.0), 3.5, colors::ACCENT);
        }
        if !collapsed {
            ui.painter().text(
                rect.left_center() + egui::vec2(34.0, 0.0),
                egui::Align2::LEFT_CENTER,
                page.title(),
                if selected {
                    theme::semibold(13.0)
                } else {
                    egui::FontId::proportional(13.0)
                },
                fg,
            );
        }
        let hint = match shortcut {
            Some(n) => format!("{}  (Ctrl+{n})", page.title()),
            None if update_ready => {
                format!("{}  (Ctrl+,) - a new version is available", page.title())
            }
            None => format!("{}  (Ctrl+,)", page.title()),
        };
        let resp = resp
            .on_hover_text(hint)
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() {
            self.page = page;
            if page == Page::Startup && self.startup.list.is_none() {
                self.handle_action(Action::RefreshStartup);
            }
        }
    }

    fn header(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        egui::Panel::top("header")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(egui::Margin {
                        left: 20,
                        right: 14,
                        top: 14,
                        bottom: 10,
                    }),
            )
            .show(ui, |ui| {
                let row = ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.page.title())
                            .font(theme::semibold(20.0))
                            .color(ui.visuals().strong_text_color()),
                    );
                    ui.add_space(16.0);
                    let fit = header_fit(
                        ui.available_width(),
                        toolbar_width(ui, self.page, false),
                        toolbar_width(ui, self.page, true),
                    );
                    if self.page != Page::Settings && fit.search_inline {
                        let room = ui.available_width()
                            - toolbar_width(ui, self.page, fit.icons_only)
                            - ui.spacing().item_spacing.x;
                        self.search_box(ui, room);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.more_menu(ui, actions);
                        self.page_actions(ui, actions, fit.icons_only);
                    });
                    fit
                });
                // Too narrow for one row: the search field moves below the title.
                if self.page != Page::Settings && !row.inner.search_inline {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| self.search_box(ui, ui.available_width()));
                }
            });
    }

    /// The search field, at most `room` wide including its frame.
    fn search_box(&mut self, ui: &mut Ui, room: f32) {
        let dark = ui.visuals().dark_mode;
        let width = (room - SEARCH_CHROME).clamp(SEARCH_MIN_WIDTH, SEARCH_MAX_WIDTH);
        egui::Frame::new()
            .fill(if dark {
                ui.visuals().extreme_bg_color
            } else {
                ui.visuals().widgets.inactive.weak_bg_fill
            })
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(icon::MAGNIFYING_GLASS).weak());
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .hint_text("Search  (Ctrl+F)")
                            .frame(egui::Frame::NONE)
                            .margin(egui::Margin::ZERO)
                            .desired_width(width),
                    );
                    if self.focus_search {
                        edit.request_focus();
                        self.focus_search = false;
                    }
                    if edit.changed() {
                        self.search_lower = self.search.trim().to_lowercase();
                    }
                    if !self.search.is_empty()
                        && ui
                            .add(egui::Button::new(icon::X).frame(false).small())
                            .on_hover_text("Clear search")
                            .clicked()
                    {
                        self.clear_search();
                    }
                });
            });
    }

    fn page_actions(&mut self, ui: &mut Ui, actions: &mut Vec<Action>, icons_only: bool) {
        let view = View {
            snap: &self.snap,
            history: &self.history,
            app_history: &self.app_history,
            proc_history: &self.proc_history,
            settings: &self.settings,
            icons: &self.icons,
            search: &self.search_lower,
        };
        match self.page {
            Page::Processes | Page::Details => {
                let details = self.page == Page::Details;
                let end = if details {
                    self.details.end_task_action(&view)
                } else {
                    self.processes.end_task_action(&view)
                };
                let selection = if details {
                    self.details
                        .selected
                        .and_then(|pid| view.snap.procs.iter().find(|p| p.pid == pid))
                        .map(|p| (vec![p.pid], p.efficiency))
                } else {
                    self.processes.selection_pids(&view)
                };
                let mut group = self.settings.group_by_type;
                let mut kernel = self.settings.show_kernel_threads;
                let mut heat = self.settings.heatmap;
                let mut detail_pane = self.settings.show_process_details;
                let mut tree = self.settings.details_tree;
                let mut expand_all = None;
                let mut cols = if details {
                    self.settings.details_columns.clone()
                } else {
                    self.settings.processes_columns.clone()
                };
                let view_menu = ui.menu_button(toolbar_label(VIEW_BUTTON, icons_only), |ui| {
                    if details {
                        ui.checkbox(&mut tree, "Show as process tree");
                    } else {
                        ui.checkbox(&mut group, "Group by type");
                        ui.checkbox(&mut detail_pane, "Show details of the selection");
                        ui.checkbox(&mut heat, "Heat map colors");
                    }
                    ui.checkbox(&mut kernel, "Show kernel threads");
                    ui.separator();
                    ui.menu_button(format!("{} Columns", icon::COLUMNS), |ui| {
                        for (label, flag) in cols.toggles() {
                            ui.checkbox(flag, label);
                        }
                        ui.separator();
                        if ui.button("Reset columns").clicked() {
                            cols = if details {
                                ProcessColumns::details_default()
                            } else {
                                ProcessColumns::default()
                            };
                        }
                    });
                    if !details {
                        ui.separator();
                        if ui
                            .button(format!("{} Expand all", icon::ARROWS_OUT_SIMPLE))
                            .clicked()
                        {
                            expand_all = Some(true);
                            ui.close();
                        }
                        if ui
                            .button(format!("{} Collapse all", icon::ARROWS_IN_SIMPLE))
                            .clicked()
                        {
                            expand_all = Some(false);
                            ui.close();
                        }
                    }
                });
                if icons_only {
                    view_menu.response.on_hover_text("View");
                }
                let eff_on = matches!(&selection, Some((_, true)));
                if ui
                    .add_enabled(
                        selection.is_some(),
                        egui::Button::new(toolbar_label(EFFICIENCY_BUTTON, icons_only)).selected(eff_on),
                    )
                    .on_hover_text(if icons_only {
                        "Efficiency mode: lower the priority of the selection"
                    } else {
                        "Lower the priority of the selection to save energy and keep other apps responsive"
                    })
                    .clicked()
                    && let Some((pids, on)) = selection
                {
                    actions.push(Action::SetEfficiency(pids, !on));
                }
                if ui
                    .add_enabled(
                        end.is_some(),
                        egui::Button::new(toolbar_label(END_BUTTON, icons_only)),
                    )
                    .on_hover_text("End the selected task (Delete)")
                    .clicked()
                {
                    actions.extend(end);
                }
                if let Some(e) = expand_all {
                    self.processes.set_all_expanded(&view, e);
                }
                self.settings.group_by_type = group;
                self.settings.show_kernel_threads = kernel;
                self.settings.heatmap = heat;
                self.settings.show_process_details = detail_pane;
                self.settings.details_tree = tree;
                if details {
                    self.settings.details_columns = cols;
                } else {
                    self.settings.processes_columns = cols;
                }
            }
            _ => {}
        }
        if self.page != Page::Settings
            && ui
                .button(toolbar_label(RUN_BUTTON, icons_only))
                .on_hover_text(if icons_only {
                    "Run new task (Ctrl+N)"
                } else {
                    "Start a program (Ctrl+N)"
                })
                .clicked()
        {
            actions.push(Action::RunTaskDialog);
        }
    }

    fn more_menu(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.menu_button(RichText::new(icon::DOTS_THREE_OUTLINE).size(16.0), |ui| {
            if ui
                .button(format!("{} Refresh now  (F5)", icon::ARROWS_CLOCKWISE))
                .clicked()
            {
                actions.push(Action::RefreshNow);
                ui.close();
            }
            ui.menu_button(format!("{} Update speed", icon::TIMER), |ui| {
                for s in UpdateSpeed::ALL {
                    if ui
                        .radio(self.settings.update_speed == s, s.label())
                        .clicked()
                    {
                        self.settings.update_speed = s;
                        ui.close();
                    }
                }
            });
            ui.checkbox(&mut self.settings.always_on_top, "Always on top");
            if self.page == Page::Performance || self.recording.is_some() {
                ui.separator();
                let active = self.recording.is_some();
                let label = if active {
                    "Stop recording"
                } else {
                    "Record performance (CSV)"
                };
                if ui
                    .button(format!("{} {label}", icon::FILE_CSV))
                    .on_hover_text(
                        "Save performance samples to Downloads at the selected update speed",
                    )
                    .clicked()
                {
                    self.sampler.send(Command::SetRecording(!active));
                    ui.close();
                }
            }
            if self.page == Page::Performance {
                ui.separator();
                if ui
                    .button(format!("{} Summary view", icon::CORNERS_IN))
                    .on_hover_text("Only the device list, in a small window")
                    .clicked()
                {
                    self.compact_request = Some(Some(ui::performance::Compact::Summary));
                    ui.close();
                }
                if ui
                    .button(format!("{} Mini view", icon::PICTURE_IN_PICTURE))
                    .on_hover_text("Only the graph of the selected device, in a small window")
                    .clicked()
                {
                    self.compact_request = Some(Some(ui::performance::Compact::Graph));
                    ui.close();
                }
            }
            ui.separator();
            if ui
                .button(format!("{} Export process list (CSV)", icon::FILE_CSV))
                .clicked()
            {
                actions.push(Action::ExportCsv);
                ui.close();
            }
            ui.separator();
            if ui
                .button(format!("{} Keyboard shortcuts", icon::KEYBOARD))
                .clicked()
            {
                self.dialogs.shortcuts = true;
                ui.close();
            }
            if ui.button(format!("{} About Vigil", icon::INFO)).clicked() {
                self.dialogs.about = true;
                ui.close();
            }
            ui.separator();
            if ui
                .button(format!("{} Quit  (Ctrl+Q)", icon::POWER))
                .clicked()
            {
                ui.ctx().send_viewport_cmd(ViewportCommand::Close);
            }
        });
    }

    /// Thin bar at the bottom, only shown while there is something to report.
    fn status_bar(&mut self, ui: &mut Ui) {
        let message = self
            .status
            .as_ref()
            .filter(|(_, at, _)| at.elapsed() < Duration::from_secs(8));
        let paused = self.settings.update_speed == UpdateSpeed::Paused;
        if message.is_none() && !paused && self.running_jobs == 0 && self.recording.is_none() {
            return;
        }
        egui::Panel::bottom("status")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(egui::Margin::symmetric(20, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if paused {
                        ui.label(
                            RichText::new(format!("{} Updates paused", icon::PAUSE))
                                .small()
                                .color(colors::WARN),
                        );
                    }
                    if let Some(path) = &self.recording {
                        ui.label(
                            RichText::new(format!("{} Recording", icon::RECORD))
                                .small()
                                .color(colors::DANGER),
                        )
                        .on_hover_text(path.display().to_string());
                        if ui.small_button("Stop").clicked() {
                            self.sampler.send(Command::SetRecording(false));
                        }
                    }
                    if self.running_jobs > 0 {
                        ui.spinner();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some((msg, at, err)) = &self.status {
                            let age = at.elapsed();
                            if age < Duration::from_secs(8) {
                                let (ic, color) = if *err {
                                    (icon::WARNING, colors::DANGER)
                                } else {
                                    (icon::CHECK_CIRCLE, colors::GOOD)
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("{ic} {msg}")).small().color(color),
                                    )
                                    .truncate(),
                                );
                                ui.ctx().request_repaint_after(Duration::from_secs(8) - age);
                            }
                        }
                    });
                });
            });
    }
}

impl eframe::App for VigilApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump();
        self.updater.set_automatic(self.settings.check_updates);
        // The new version is being installed and takes over from here.
        if self.updater.wants_exit() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        // Only pages that show per-process data need a full process scan every refresh.
        // Elsewhere (and while the window is hidden) processes are rescanned every 5th
        // refresh, which keeps App history accurate at a fraction of the cost.
        let hidden = ctx.input(|i| {
            let v = i.viewport();
            v.minimized == Some(true) || v.occluded == Some(true)
        });
        let wants_processes = matches!(self.page, Page::Processes | Page::Details | Page::Users);
        let every = if wants_processes && !hidden { 1 } else { 5 };
        if every != self.process_every {
            self.process_every = every;
            self.sampler.send(Command::SetProcessEvery(every));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.icons.pump(&ctx);
        self.apply_settings(&ctx);
        let mut actions = Vec::new();
        self.keyboard(&ctx, &mut actions);

        // Lazy loading of slow pages.
        if self.page == Page::Startup && self.startup.list.is_none() && !self.startup.loading {
            actions.push(Action::RefreshStartup);
        }
        if self.page == Page::Services
            && self
                .services
                .needs_refresh(self.settings.show_user_services)
        {
            actions.push(Action::RefreshServices);
        }
        if self.page == Page::Services {
            // Periodic refresh while visible.
            ctx.request_repaint_after(Duration::from_secs(10));
        }

        // Leaving the Performance page (e.g. with Ctrl+1) ends the compact window.
        if self.compact.is_some() && self.page != Page::Performance {
            self.compact_request = Some(None);
        }
        if let Some(mode) = self.compact
            && self.compact_request.is_none()
        {
            let snap = self.snap.clone();
            let view = View {
                snap: &snap,
                history: &self.history,
                app_history: &self.app_history,
                proc_history: &self.proc_history,
                settings: &self.settings,
                icons: &self.icons,
                search: &self.search_lower,
            };
            if self.size_compact_on_data && self.has_data {
                self.size_compact_on_data = false;
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(ui::performance::compact_size(
                    mode, &view,
                )));
            }
            let on_top = self.settings.compact_on_top;
            let req = egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(ui.visuals().panel_fill)
                        .inner_margin(egui::Margin::same(8)),
                )
                .show(ui, |ui| {
                    ui::performance::show_compact(ui, &mut self.performance, &view, mode, on_top)
                })
                .inner;
            if let Some(req) = req {
                self.handle_perf_request(&ctx, req);
            }
            for outcome in self.dialogs.show(&ctx, self.can_elevate) {
                self.handle_outcome(outcome);
            }
            for action in actions {
                self.handle_action(action);
            }
            return;
        }
        if let Some(mode) = self.compact_request.take() {
            self.set_compact(&ctx, mode);
            ctx.request_repaint();
        }

        self.nav_rail(ui);
        self.header(ui, &mut actions);
        self.status_bar(ui);
        let mut perf_request = None;

        egui::CentralPanel::default_margins().show(ui, |ui| {
            if !self.has_data && self.page != Page::Settings {
                ui.centered_and_justified(|ui| {
                    ui.spinner();
                });
                return;
            }
            let snap = self.snap.clone();
            let view = View {
                snap: &snap,
                history: &self.history,
                app_history: &self.app_history,
                proc_history: &self.proc_history,
                settings: &self.settings,
                icons: &self.icons,
                search: &self.search_lower,
            };
            match self.page {
                Page::Processes => {
                    ui::processes::show(ui, &mut self.processes, &view, &mut actions)
                }
                Page::Performance => {
                    let mut logical = self.settings.cpu_logical_view;
                    let mut kernel = self.settings.cpu_show_kernel;
                    perf_request = ui::performance::show(
                        ui,
                        &mut self.performance,
                        &view,
                        &mut logical,
                        &mut kernel,
                    );
                    self.settings.cpu_logical_view = logical;
                    self.settings.cpu_show_kernel = kernel;
                }
                Page::AppHistory => {
                    let mut all = self.settings.history_all_processes;
                    ui::app_history::show(ui, &mut self.app_hist, &view, &mut all, &mut actions);
                    self.settings.history_all_processes = all;
                }
                Page::Startup => ui::startup::show(ui, &mut self.startup, &view, &mut actions),
                Page::Users => ui::users::show(ui, &mut self.users, &view, &mut actions),
                Page::Details => ui::details::show(ui, &mut self.details, &view, &mut actions),
                Page::Services => {
                    let mut user = self.settings.show_user_services;
                    ui::services::show(ui, &mut self.services, &view, &mut user, &mut actions);
                    self.settings.show_user_services = user;
                }
                Page::Settings => {
                    if ui::settings_page::show(ui, &mut self.settings, &self.updater) {
                        self.settings = Settings::default();
                    }
                }
            }
        });

        if let Some(req) = perf_request {
            self.handle_perf_request(&ctx, req);
        }
        for outcome in self.dialogs.show(&ctx, self.can_elevate) {
            self.handle_outcome(outcome);
        }
        for action in actions {
            self.handle_action(action);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.compact.is_some() {
            if let Some(w) = &self.full_window {
                storage.set_string(WINDOW_KEY, w.clone());
            }
        } else {
            self.full_window = storage.get_string(WINDOW_KEY);
        }
        eframe::set_value(storage, SETTINGS_KEY, &self.settings);
        eframe::set_value(storage, APP_HISTORY_KEY, &self.app_history);
    }

    fn auto_save_interval(&self) -> Duration {
        Duration::from_secs(60)
    }
}

#[cfg(test)]
mod tests {
    use super::{HeaderFit, header_fit};

    #[test]
    fn header_shrinks_buttons_before_wrapping_the_search_field() {
        let fit = |room| header_fit(room, 500.0, 220.0);
        let expect = |icons_only, search_inline| HeaderFit {
            icons_only,
            search_inline,
        };
        assert_eq!(fit(800.0), expect(false, true));
        assert_eq!(fit(600.0), expect(true, true));
        assert_eq!(fit(520.0), expect(true, true));
        assert_eq!(fit(400.0), expect(true, false));
    }
}

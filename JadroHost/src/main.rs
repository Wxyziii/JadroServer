//! Jadro Host: one window to run ARK maps for a friend's Jadro server.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine;
mod invite;

use eframe::egui::{self, Color32, RichText};
use engine::{Engine, Event, STEPS, State, Status};
use std::{
    process::Child,
    sync::mpsc::{Receiver, channel},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ACCENT: Color32 = Color32::from_rgb(10, 104, 214);
const GOOD: Color32 = Color32::from_rgb(52, 199, 89);
const BAD: Color32 = Color32::from_rgb(255, 105, 97);

enum Page {
    Invite,
    Setup,
    /// A PC that is set up, before it hosts.
    Checking,
    Restart,
    Hosting,
    Paused,
    Removing,
    Removed,
}

/// Work off the window's thread that ends in one answer.
type Later<T> = Option<Receiver<T>>;

struct App {
    page: Page,
    state: State,
    text: String,
    most_gb: u64,
    step: usize,
    part: Option<f32>,
    log: Vec<String>,
    problem: Option<String>,
    events: Later<Event>,
    linux: Option<Child>,
    status: Option<Status>,
    look: Later<Option<Status>>,
    looked: Instant,
    pausing: Later<Result<(), String>>,
    autostart: bool,
    typed: String,
    /// Everything that needs no invite is there.
    prepared: bool,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The PC's memory in GB.
fn memory() -> u64 {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    system.total_memory().div_ceil(1 << 30)
}

fn later<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Later<T> {
    let (tell, hear) = channel();
    std::thread::spawn(move || tell.send(work()));
    Some(hear)
}

impl App {
    fn new() -> Self {
        let mut state = State::load();
        // Windows and the friend's own game keep at least 6 GB.
        let most_gb = memory().saturating_sub(6).clamp(8, 128);
        if state.memory_gb == 0 {
            state.memory_gb = (memory() / 2).clamp(8, most_gb);
        }
        let mut app = Self {
            page: Page::Invite,
            text: String::new(),
            most_gb,
            step: 0,
            part: None,
            log: Vec::new(),
            problem: None,
            events: None,
            linux: None,
            status: None,
            look: None,
            looked: Instant::now(),
            pausing: None,
            autostart: false,
            typed: String::new(),
            prepared: false,
            state,
        };
        if app.state.done {
            app.autostart = engine::starts_with_windows();
            if engine::paused() {
                app.page = Page::Paused;
            } else {
                app.mend();
            }
        } else {
            // With an invite it came back after a restart.
            if app.state.invite.is_some() {
                app.page = Page::Setup;
            }
            app.prepare();
        }
        app
    }

    fn work(&mut self, from: usize, work: impl FnOnce(Engine) + Send + 'static) {
        let (tell, hear) = channel();
        std::thread::spawn(move || work(Engine { tell }));
        self.events = Some(hear);
        (self.step, self.part, self.problem) = (from, None, None);
    }

    /// Checks this PC and gets what is missing, as soon as the app opens.
    fn prepare(&mut self) {
        self.log.clear();
        self.prepared = false;
        self.work(0, |engine| engine.prepare());
    }

    fn join(&mut self) {
        let state = self.state.clone();
        self.work(engine::PREPARED, move |engine| engine.join(state));
    }

    fn mend(&mut self) {
        self.log.clear();
        self.page = Page::Checking;
        let state = self.state.clone();
        self.work(1, move |engine| engine.mend(state));
    }

    fn try_again(&mut self) {
        if self.prepared {
            self.join();
        } else {
            self.prepare();
        }
    }

    fn host(&mut self) {
        match engine::host() {
            Ok(linux) => {
                self.linux = Some(linux);
                self.page = Page::Hosting;
            }
            Err(problem) => {
                self.problem = Some(problem);
                self.page = Page::Paused;
            }
        }
        self.status = None;
    }

    fn hear(&mut self) {
        let heard: Vec<Event> = self.events.iter().flat_map(|e| e.try_iter()).collect();
        for event in heard {
            match event {
                // A repeated step of the preparation doesn't take the list back.
                Event::Step(step) if step < self.step => {}
                Event::Step(step) => (self.step, self.part) = (step, None),
                Event::Part(part) => self.part = Some(part),
                Event::Line(line) => self.log.push(line),
                Event::Restart => self.page = Page::Restart,
                Event::Failed(problem) => self.problem = Some(problem),
                Event::Prepared => {
                    self.prepared = true;
                    self.step = engine::PREPARED;
                    if self.state.invite.is_some() {
                        self.join();
                    }
                }
                Event::Ready => {
                    let first = !matches!(self.page, Page::Checking);
                    self.state = State::load();
                    engine::unpause();
                    if first {
                        engine::start_with_windows(true);
                        self.autostart = true;
                    }
                    self.host();
                }
            }
        }
        if let Some(done) = self.pausing.as_ref().and_then(|p| p.try_recv().ok()) {
            self.pausing = None;
            self.linux = None;
            self.problem = done.err();
            self.page = Page::Paused;
        }
        if let Some(status) = self.look.as_ref().and_then(|l| l.try_recv().ok()) {
            self.look = None;
            self.status = status;
        }
        let hosting = matches!(self.page, Page::Hosting) && self.pausing.is_none();
        if hosting && self.look.is_none() && self.looked.elapsed() > Duration::from_secs(5) {
            self.looked = Instant::now();
            self.look = later(engine::status);
        }
    }

    fn pause(&mut self) {
        self.pausing = later(engine::pause);
    }

    fn invite_page(&mut self, ui: &mut egui::Ui) {
        ui.label("Paste the invite you got. This PC gets ready meanwhile.");
        ui.add_space(10.0);
        ui.add(
            egui::TextEdit::multiline(&mut self.text)
                .hint_text("JADRO1.…")
                .desired_rows(4)
                .desired_width(f32::INFINITY),
        );
        let read = invite::read(&self.text, now());
        if !self.text.trim().is_empty() {
            match &read {
                Ok(invite) => {
                    ui.colored_label(GOOD, format!("This PC will be called “{}”.", invite.name))
                }
                Err(problem) => ui.colored_label(BAD, *problem),
            };
        }
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.label("Memory for maps");
            ui.add(egui::Slider::new(&mut self.state.memory_gb, 8..=self.most_gb).suffix(" GB"));
        });
        weak(
            ui,
            "One map takes 6 to 9 GB. It is only used while maps run.",
        );
        ui.add_space(14.0);
        ui.add_enabled_ui(read.is_ok(), |ui| {
            if big_button(ui, "Host").clicked()
                && let Ok(invite) = read
            {
                self.state.invite = Some(invite);
                self.text.clear();
                // Kept in case Windows has to restart before it is used.
                self.problem = self.state.save().err().or(self.problem.take());
                self.page = Page::Setup;
                if self.prepared {
                    self.join();
                }
            }
        });
        ui.add_space(8.0);
        weak(
            ui,
            "Windows may ask for permission once, and may need to restart. Players of this server can see this PC's internet address, but nothing on your router is opened, and the maps can't see your files.",
        );
        ui.add_space(14.0);
        ui.strong(if self.prepared {
            "This PC has everything it needs"
        } else {
            "Getting this PC ready"
        });
        self.steps(ui, engine::PREPARED);
        self.trouble(ui);
        self.details(ui);
    }

    fn steps(&self, ui: &mut egui::Ui, count: usize) {
        for (at, name) in STEPS.iter().take(count).enumerate() {
            ui.horizontal(|ui| {
                if at < self.step {
                    ui.colored_label(GOOD, "✔");
                    ui.label(*name);
                } else if at == self.step && self.problem.is_none() {
                    ui.spinner();
                    ui.strong(*name);
                    if let Some(part) = self.part {
                        weak(ui, format!("{:.0} %", part * 100.0));
                    }
                } else if at == self.step {
                    ui.colored_label(BAD, "✖");
                    ui.strong(*name);
                } else {
                    weak(ui, "○");
                    weak(ui, *name);
                }
            });
        }
    }

    fn trouble(&mut self, ui: &mut egui::Ui) {
        if let Some(problem) = self.problem.clone() {
            ui.add_space(6.0);
            ui.colored_label(BAD, problem);
            if ui.button("Try Again").clicked() {
                self.try_again();
            }
        }
    }

    fn setup_page(&mut self, ui: &mut egui::Ui) {
        self.steps(ui, STEPS.len());
        ui.add_space(12.0);
        if let Some(problem) = self.problem.clone() {
            ui.colored_label(BAD, problem);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if big_button(ui, "Try Again").clicked() {
                    self.try_again();
                }
                if ui.button("Use Another Invite").clicked() {
                    self.state.invite = None;
                    self.problem = self.state.save().err();
                    self.page = Page::Invite;
                    if !self.prepared {
                        self.prepare();
                    }
                }
            });
        } else {
            weak(ui, "This can take a while. You can use the PC meanwhile.");
        }
        self.details(ui);
    }

    fn details(&self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        egui::CollapsingHeader::new("Details").show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(140.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &self.log {
                        ui.monospace(line);
                    }
                });
            if ui.button("Copy").clicked() {
                ui.ctx().copy_text(self.log.join("\n"));
            }
        });
    }

    fn checking_page(&mut self, ui: &mut egui::Ui) {
        if let Some(problem) = self.problem.clone() {
            ui.colored_label(BAD, problem);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if big_button(ui, "Try Again").clicked() {
                    self.mend();
                }
                if ui.button("Use Another Invite").clicked() {
                    self.state.done = false;
                    self.state.invite = None;
                    self.problem = None;
                    self.page = Page::Invite;
                    self.prepare();
                }
            });
        } else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.strong("Checking this PC");
            });
            weak(ui, "Anything missing is downloaded and repaired by itself.");
        }
        self.details(ui);
    }

    fn hosting_page(&mut self, ui: &mut egui::Ui) {
        let paused = matches!(self.page, Page::Paused);
        let (color, title, about) = match (self.pausing.is_some(), paused, self.status) {
            (true, ..) => (
                Color32::GRAY,
                "Pausing…".to_owned(),
                "Saving the maps. This can take a few minutes.",
            ),
            (_, true, _) => (
                Color32::GRAY,
                "Paused".to_owned(),
                "No maps run on this PC.",
            ),
            (_, _, None) => (Color32::GRAY, "Starting…".to_owned(), "Waking up Linux."),
            (_, _, Some(Status { agent: false, .. })) => (
                BAD,
                "Not connected".to_owned(),
                "Trying to reach the Jadro server. It may be off.",
            ),
            (_, _, Some(Status { maps: 0, .. })) => (
                GOOD,
                "Ready".to_owned(),
                "No map runs right now. Your friend starts them, or a player does from the chat.",
            ),
            (_, _, Some(Status { maps, .. })) => (
                GOOD,
                format!("{maps} {} running", if maps == 1 { "map" } else { "maps" }),
                "Players can join. Pause before you turn the PC off.",
            ),
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("⏺").color(color).size(20.0));
            ui.label(RichText::new(title).size(20.0).strong());
        });
        ui.label(about);
        weak(
            ui,
            format!(
                "This PC is “{}” in Jadro, with {} GB for maps.",
                self.state.name, self.state.memory_gb
            ),
        );
        if let Some(problem) = &self.problem {
            ui.colored_label(BAD, problem);
        }
        ui.add_space(14.0);
        ui.add_enabled_ui(self.pausing.is_none(), |ui| {
            if paused {
                if big_button(ui, "Host").clicked() {
                    self.mend();
                }
            } else if big_button(ui, "Pause").clicked() {
                self.pause();
            }
        });
        ui.add_space(14.0);
        if ui
            .checkbox(&mut self.autostart, "Host whenever I sign in to Windows")
            .changed()
        {
            engine::start_with_windows(self.autostart);
        }
        weak(
            ui,
            "Hosting goes on when you close this window, as long as the box above is ticked.",
        );
        ui.add_space(20.0);
        if paused && ui.link("Remove Jadro Host from this PC…").clicked() {
            self.typed.clear();
            self.page = Page::Removing;
        }
    }

    fn removing_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Remove Jadro Host?");
        ui.label("This deletes the maps on this PC with their worlds. Your friend's server keeps its backups of them. It can't be undone.");
        ui.add_space(8.0);
        ui.label("Type REMOVE to confirm:");
        ui.text_edit_singleline(&mut self.typed);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                self.page = Page::Paused;
            }
            let sure = self.typed.trim() == "REMOVE";
            if ui
                .add_enabled(sure, egui::Button::new(RichText::new("Remove").color(BAD)))
                .clicked()
            {
                match engine::remove() {
                    Ok(()) => {
                        self.state = State {
                            memory_gb: self.state.memory_gb,
                            ..State::default()
                        };
                        self.problem = None;
                        self.page = Page::Removed;
                    }
                    Err(problem) => {
                        self.problem = Some(problem);
                        self.page = Page::Paused;
                    }
                }
            }
        });
    }
}

fn weak(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.colored_label(Color32::from_gray(165), text.into());
}

fn big_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let label = RichText::new(text).size(16.0).color(Color32::WHITE);
    ui.add_sized([130.0, 34.0], egui::Button::new(label).fill(ACCENT))
}

/// Text that reads well on the dark window: at least 4.5 to 1, also the quieter lines.
fn dress_window(ctx: &egui::Context) {
    let mut look = egui::Visuals::dark();
    look.override_text_color = Some(Color32::from_gray(232));
    ctx.set_visuals(look);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing.y = 6.0;
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
    });
}

/// Debug builds only: `--shot PAGE FILE.bmp` shows a page with made-up data and saves a picture.
#[cfg(debug_assertions)]
mod shot {
    use super::*;

    pub fn asked() -> Option<(String, String)> {
        let args: Vec<String> = std::env::args().collect();
        let at = args.iter().position(|a| a == "--shot")?;
        Some((args.get(at + 1)?.clone(), args.get(at + 2)?.clone()))
    }
    pub fn dress(app: &mut App, page: &str) {
        app.events = None;
        app.problem = None;
        app.state = State {
            memory_gb: 16,
            name: "Ola PC".into(),
            ..State::default()
        };
        app.most_gb = 58;
        match page {
            "setup" => (app.page, app.step, app.part) = (Page::Setup, 2, Some(0.43)),
            "failed" => {
                (app.page, app.step) = (Page::Setup, 0);
                app.problem = engine::check("22631 64 False False 200", false).err();
            }
            "hosting" => {
                app.page = Page::Hosting;
                app.status = Some(Status {
                    agent: true,
                    maps: 2,
                });
                app.autostart = true;
                app.looked = Instant::now() + Duration::from_secs(3600);
            }
            "checking" => app.page = Page::Checking,
            "ready" => {
                app.text = "JADRO1.abc".into();
                (app.prepared, app.step) = (true, engine::PREPARED);
            }
            _ => {
                app.text = "JADRO1.abc".into();
                (app.step, app.part) = (2, Some(0.43));
            }
        }
    }
    /// Takes the picture on the first frames; true once it is saved.
    pub fn take(ctx: &egui::Context, file: &str) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        let Some(image) = image else { return };
        let [w, h] = image.size;
        let mut data = b"BM".to_vec();
        for n in [
            54 + (w * h * 4) as u32,
            0,
            54,
            40,
            w as u32,
            h as u32,
            1 | (32 << 16),
            0,
            0,
            0,
            0,
            0,
            0,
        ] {
            data.extend(n.to_le_bytes());
        }
        for row in image.pixels.chunks(w).rev() {
            data.extend(row.iter().flat_map(|p| [p.b(), p.g(), p.r(), 255]));
        }
        let _ = std::fs::write(file, data);
        std::process::exit(0);
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(debug_assertions)]
        if let Some((_, file)) = shot::asked() {
            shot::take(ctx, &file);
        }
        self.hear();
        ctx.request_repaint_after(Duration::from_millis(300));
        let frame = egui::Frame::central_panel(&ctx.style()).inner_margin(22.0);
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            ui.label(RichText::new("Jadro Host").size(24.0).strong());
            ui.add_space(12.0);
            egui::ScrollArea::vertical().show(ui, |ui| match self.page {
                Page::Invite => self.invite_page(ui),
                Page::Setup => self.setup_page(ui),
                Page::Checking => self.checking_page(ui),
                Page::Restart => {
                    ui.label("Windows has to restart once. Jadro Host opens again by itself and goes on.");
                    ui.add_space(12.0);
                    if big_button(ui, "Restart Now").clicked() {
                        engine::restart_windows();
                    }
                }
                Page::Hosting | Page::Paused => self.hosting_page(ui),
                Page::Removing => self.removing_page(ui),
                Page::Removed => {
                    ui.label("Jadro Host's Linux and its maps are gone from this PC. You can close this window and delete the app.");
                    ui.add_space(12.0);
                    if ui.button("Set Up Again").clicked() {
                        self.page = Page::Invite;
                        self.prepare();
                    }
                }
            });
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let hosting = self.linux.take();
        // Also when the window is closed while the PC is still being checked.
        let starting = matches!(self.page, Page::Checking) && self.problem.is_none();
        if (hosting.is_some() || starting) && self.autostart {
            // Goes on without a window.
            if let Ok(program) = std::env::current_exe() {
                let _ = std::process::Command::new(program)
                    .arg("--background")
                    .spawn();
            }
        } else if hosting.is_some() {
            let _ = engine::pause();
            // Closing the window isn't a wish to stay paused.
            engine::unpause();
        }
    }
}

/// Hosts without a window until Linux ends or this process does.
fn background() {
    if !State::load().done || engine::paused() {
        return;
    }
    // Repairs what broke since; a problem shows in the window the next time it opens.
    let (tell, _hear) = channel();
    Engine { tell }.mend(State::load());
    while let Ok(mut linux) = engine::host() {
        let _ = linux.wait();
        if engine::paused() {
            return;
        }
        std::thread::sleep(Duration::from_secs(30));
        if !State::load().done || !engine::starts_with_windows() {
            return;
        }
    }
}

fn main() -> eframe::Result {
    if std::env::args().any(|a| a == "--background") {
        background();
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([520.0, 680.0])
            .with_min_inner_size([440.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Jadro Host",
        options,
        Box::new(|cc| {
            dress_window(&cc.egui_ctx);
            #[allow(unused_mut)]
            let mut app = App::new();
            #[cfg(debug_assertions)]
            if let Some((page, _)) = shot::asked() {
                shot::dress(&mut app, &page);
            }
            Ok(Box::new(app))
        }),
    )
}

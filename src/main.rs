#![cfg_attr(windows, windows_subsystem = "windows")]

mod mkv;

use eframe::egui;
use mkv::{BatchEvent, MediaFile, TrackKind, TrackSelections};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Solenia Batch MKV Multiplexer",
        options,
        Box::new(|_| Ok(Box::<SoleniaApp>::default())),
    )
}

struct SoleniaApp {
    mkvmerge_path: Option<PathBuf>,
    input_folder: Option<PathBuf>,
    output_folder: Option<PathBuf>,
    files: Vec<MediaFile>,
    selections: TrackSelections,
    probe_receiver: Option<Receiver<BatchEvent>>,
    batch_receiver: Option<Receiver<BatchEvent>>,
    cancel_batch: Option<Arc<AtomicBool>>,
    probing: bool,
    processing: bool,
    active_file: Option<usize>,
    completed_files: usize,
    status: Option<StatusMessage>,
    log: Vec<String>,
    command_preview: String,
    remove_first_count: usize,
    remove_last_count: usize,
    replace_rules: Vec<ReplaceRule>,
    insert_rules: Vec<InsertRule>,
    title_case: bool,
    repeat_states: HashMap<String, RepeatState>,
}

impl Default for SoleniaApp {
    fn default() -> Self {
        Self {
            mkvmerge_path: mkv::find_mkvmerge(),
            input_folder: None,
            output_folder: None,
            files: Vec::new(),
            selections: TrackSelections::default(),
            probe_receiver: None,
            batch_receiver: None,
            cancel_batch: None,
            probing: false,
            processing: false,
            active_file: None,
            completed_files: 0,
            status: None,
            log: Vec::new(),
            command_preview: String::new(),
            remove_first_count: 0,
            remove_last_count: 0,
            replace_rules: vec![ReplaceRule::default()],
            insert_rules: vec![InsertRule::default()],
            title_case: false,
            repeat_states: HashMap::new(),
        }
    }
}

#[derive(Clone, Default)]
struct ReplaceRule {
    from: String,
    to: String,
}

#[derive(Clone)]
struct InsertRule {
    text: String,
    position: usize,
}

struct RepeatState {
    pressed_at: f64,
    last_step: f64,
    initial_applied: bool,
}

impl Default for InsertRule {
    fn default() -> Self {
        Self {
            text: String::new(),
            position: 1,
        }
    }
}

#[derive(Clone)]
struct StatusMessage {
    text: String,
    error: bool,
}

impl SoleniaApp {
    fn reset_filename_options(&mut self) {
        self.remove_first_count = 0;
        self.remove_last_count = 0;
        self.replace_rules = vec![ReplaceRule::default()];
        self.insert_rules = vec![InsertRule::default()];
        self.title_case = false;
        self.repeat_states.clear();
        self.apply_filename_rules();
        for file in &mut self.files {
            file.filename_width = None;
        }
    }

    fn apply_filename_rules(&mut self) {
        for file in &mut self.files {
            let original = file
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let mut output = original;
            for _ in 0..self.remove_first_count {
                output = mkv::remove_filename_character(&output, mkv::FilenameEdge::Beginning);
            }
            for _ in 0..self.remove_last_count {
                output = mkv::remove_filename_character(&output, mkv::FilenameEdge::End);
            }
            for rule in &self.replace_rules {
                if !rule.from.is_empty() {
                    output = mkv::replace_filename_character(&output, &rule.from, &rule.to);
                }
            }
            for rule in &self.insert_rules {
                if !rule.text.is_empty() {
                    output = mkv::insert_into_filename(
                        &output,
                        &rule.text,
                        rule.position.saturating_sub(1),
                    );
                }
            }
            if self.title_case {
                output = mkv::title_case_filename(&output);
            }
            file.output_name = output;
        }
    }

    fn select_input_folder(&mut self) {
        let Some(folder) = rfd::FileDialog::new()
            .set_title("Select a folder containing MKV files")
            .pick_folder()
        else {
            return;
        };

        self.input_folder = Some(folder.clone());
        self.files.clear();
        self.selections = TrackSelections::default();
        self.status = None;
        self.log.clear();
        self.start_probing(folder);
    }

    fn start_probing(&mut self, folder: PathBuf) {
        let mkvmerge_path = self.mkvmerge_path.clone().or_else(mkv::find_mkvmerge);
        self.mkvmerge_path = mkvmerge_path.clone();

        let Some(mkvmerge_path) = mkvmerge_path else {
            self.status = Some(StatusMessage {
                text: "mkvmerge was not found. Select its executable manually.".to_owned(),
                error: true,
            });
            return;
        };

        let (sender, receiver) = mpsc::channel();
        self.probe_receiver = Some(receiver);
        self.probing = true;

        thread::spawn(move || {
            let paths = match mkv::find_mkv_files(&folder) {
                Ok(paths) => paths,
                Err(error) => {
                    let _ = sender.send(BatchEvent::ProbeFailed(format!(
                        "Could not read {}: {error}",
                        folder.display()
                    )));
                    let _ = sender.send(BatchEvent::ProbingFinished);
                    return;
                }
            };
            let _ = sender.send(BatchEvent::ProbeStarted(paths.len()));
            for path in paths {
                let result = mkv::probe_file(&mkvmerge_path, &path);
                if sender.send(BatchEvent::FileProbed(result)).is_err() {
                    return;
                }
            }
            let _ = sender.send(BatchEvent::ProbingFinished);
        });
    }

    fn choose_mkvmerge(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Select the mkvmerge executable")
            .pick_file()
        {
            match mkv::validate_mkvmerge(&path) {
                Ok(()) => {
                    self.mkvmerge_path = Some(path);
                    self.status = Some(StatusMessage {
                        text: "mkvmerge selected successfully.".to_owned(),
                        error: false,
                    });
                    if let Some(folder) = self.input_folder.clone() {
                        self.start_probing(folder);
                    }
                }
                Err(error) => {
                    self.status = Some(StatusMessage {
                        text: error.to_string(),
                        error: true,
                    });
                }
            }
        }
    }

    fn poll_workers(&mut self) {
        while let Some(receiver) = &self.probe_receiver {
            match receiver.try_recv() {
                Ok(BatchEvent::ProbeStarted(count)) => {
                    self.log.push(format!("Found {count} MKV file(s)."));
                }
                Ok(BatchEvent::ProbeFailed(message)) => {
                    self.log.push(message);
                }
                Ok(BatchEvent::FileProbed(Ok(file))) => {
                    self.files.push(file);
                }
                Ok(BatchEvent::FileProbed(Err((path, message)))) => {
                    self.log
                        .push(format!("Could not inspect {}: {message}", path.display()));
                }
                Ok(BatchEvent::ProbingFinished) => {
                    self.files.sort_by(|left, right| left.path.cmp(&right.path));
                    self.selections = TrackSelections::from_files(&self.files, true);
                    self.apply_filename_rules();
                    self.probing = false;
                    self.status = Some(StatusMessage {
                        text: format!("Inspected {} MKV file(s).", self.files.len()),
                        error: self.log.iter().any(|line| line.starts_with("Could not ")),
                    });
                    self.probe_receiver = None;
                    break;
                }
                Ok(event) => self.log.push(format!("Unexpected probe event: {event:?}")),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.probing = false;
                    self.probe_receiver = None;
                    break;
                }
            }
        }

        while let Some(receiver) = &self.batch_receiver {
            match receiver.try_recv() {
                Ok(BatchEvent::MuxStarted(index)) => {
                    self.active_file = Some(index);
                    self.log.push(format!(
                        "Processing {}",
                        self.files[index]
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    ));
                }
                Ok(BatchEvent::FileMuxed(index, result)) => {
                    self.completed_files += 1;
                    self.active_file = None;
                    match result {
                        Ok(output) => self.log.push(format!("Created {}", output.display())),
                        Err(message) => self.log.push(format!(
                            "Failed {}: {message}",
                            self.files[index].path.display()
                        )),
                    }
                }
                Ok(BatchEvent::MuxCancelled) => self.log.push("Batch cancelled.".to_owned()),
                Ok(BatchEvent::MuxFinished) => {
                    self.processing = false;
                    self.batch_receiver = None;
                    self.cancel_batch = None;
                    self.status = Some(StatusMessage {
                        text: format!(
                            "Finished {} file(s). Check the log for errors.",
                            self.completed_files
                        ),
                        error: self.log.iter().any(|line| {
                            line.starts_with("Failed ") || line.starts_with("Skipped ")
                        }),
                    });
                    break;
                }
                Ok(event) => self.log.push(format!("Unexpected batch event: {event:?}")),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.processing = false;
                    self.batch_receiver = None;
                    self.cancel_batch = None;
                    break;
                }
            }
        }
    }

    fn start_batch(&mut self) {
        let Some(mkvmerge_path) = self.mkvmerge_path.clone() else {
            self.status = Some(StatusMessage {
                text: "Select the mkvmerge executable before processing.".to_owned(),
                error: true,
            });
            return;
        };
        let Some(output_folder) = self.output_folder.clone() else {
            self.status = Some(StatusMessage {
                text: "Select an output folder before processing.".to_owned(),
                error: true,
            });
            return;
        };

        let enabled_files: Vec<_> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| file.enabled)
            .map(|(index, file)| (index, file.clone()))
            .collect();
        if enabled_files.is_empty() {
            self.status = Some(StatusMessage {
                text: "No input files are enabled.".to_owned(),
                error: true,
            });
            return;
        }

        let mut output_paths = std::collections::HashSet::new();
        let mut jobs = Vec::with_capacity(enabled_files.len());
        for (index, file) in &enabled_files {
            if !mkv::has_selected_tracks(file, &self.selections) {
                self.status = Some(StatusMessage {
                    text: format!("No selected tracks exist in {}.", file.path.display()),
                    error: true,
                });
                return;
            }
            match mkv::output_path(&output_folder, &file.output_name) {
                Ok(output) if output_paths.insert(mkv::path_key(&output)) => {
                    if mkv::path_key(&output) == mkv::path_key(&file.path) {
                        self.status = Some(StatusMessage {
                            text: format!(
                                "The output for {} would overwrite the input.",
                                file.path.display()
                            ),
                            error: true,
                        });
                        return;
                    }
                    if output.exists() {
                        self.status = Some(StatusMessage {
                            text: format!("The output already exists: {}.", output.display()),
                            error: true,
                        });
                        return;
                    }
                    jobs.push((*index, file.clone(), output));
                }
                Ok(output) => {
                    self.status = Some(StatusMessage {
                        text: format!(
                            "More than one file would be written to {}.",
                            output.display()
                        ),
                        error: true,
                    });
                    return;
                }
                Err(error) => {
                    self.status = Some(StatusMessage {
                        text: error.to_string(),
                        error: true,
                    });
                    return;
                }
            }
        }

        let selections = self.selections.clone();
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        self.batch_receiver = Some(receiver);
        self.cancel_batch = Some(cancel);
        self.processing = true;
        self.completed_files = 0;
        self.active_file = None;
        self.log.clear();

        thread::spawn(move || {
            for (index, file, output) in jobs {
                if worker_cancel.load(Ordering::Relaxed) {
                    let _ = sender.send(BatchEvent::MuxCancelled);
                    break;
                }
                let _ = sender.send(BatchEvent::MuxStarted(index));
                let result = mkv::mux_file(&mkvmerge_path, &file, &output, &selections);
                if sender.send(BatchEvent::FileMuxed(index, result)).is_err() {
                    return;
                }
            }
            let _ = sender.send(BatchEvent::MuxFinished);
        });
    }

    fn draw_track_section(&mut self, ui: &mut egui::Ui, kind: TrackKind) {
        let count = self.selections.len(kind);
        ui.horizontal(|ui| {
            ui.heading(kind.display_name());
            if ui.small_button("All").clicked() {
                self.selections.set_all(kind, true);
            }
            if ui.small_button("None").clicked() {
                self.selections.set_all(kind, false);
            }
        });

        if count == 0 {
            ui.label("No tracks of this type were found.");
        } else {
            for ordinal in 0..count {
                ui.horizontal(|ui| {
                    ui.checkbox(
                        self.selections.get_mut(kind, ordinal),
                        format!("{} {}", kind.singular_name(), ordinal + 1),
                    );
                    let summary = mkv::track_slot_summary(&self.files, kind, ordinal);
                    ui.label(summary);
                    let available = self
                        .files
                        .iter()
                        .filter(|file| file.track(kind, ordinal).is_some())
                        .count();
                    ui.label(format!("({available}/{} files)", self.files.len()))
                        .on_hover_text("Files without this ordinal track will skip it.");
                });
            }
        }
        ui.add_space(6.0);
    }

    fn update_preview(&mut self) {
        let Some(mkvmerge_path) = &self.mkvmerge_path else {
            self.command_preview = "Select mkvmerge to preview a command.".to_owned();
            return;
        };
        let Some(output_folder) = &self.output_folder else {
            self.command_preview = "Select an output folder to preview a command.".to_owned();
            return;
        };
        let Some(file) = self.files.iter().find(|file| file.enabled) else {
            self.command_preview = "Enable an input file to preview a command.".to_owned();
            return;
        };
        let output = output_folder.join(mkv::normalized_output_name(&file.output_name));
        self.command_preview = mkv::command_preview(mkvmerge_path, file, &output, &self.selections);
    }
}

fn number_stepper(
    ui: &mut egui::Ui,
    value: &mut usize,
    minimum: usize,
    maximum: usize,
    id: &str,
    repeat_states: &mut HashMap<String, RepeatState>,
) -> bool {
    let now = ui.input(|input| input.time);
    let mut changed = false;

    let decrement = ui.small_button("−");
    let decrement_key = format!("{id}-decrement");
    if decrement.is_pointer_button_down_on() && !repeat_states.contains_key(&decrement_key) {
        repeat_states.insert(
            decrement_key.clone(),
            RepeatState {
                pressed_at: now,
                last_step: now,
                initial_applied: false,
            },
        );
    }
    if repeat_states.contains_key(&decrement_key) && ui.input(|input| input.pointer.primary_down())
    {
        let state = repeat_states
            .entry(decrement_key.clone())
            .or_insert(RepeatState {
                pressed_at: now,
                last_step: now,
                initial_applied: true,
            });
        let repeat_interval = if now - state.pressed_at < 0.5 {
            0.5
        } else {
            0.05
        };
        if !state.initial_applied || now - state.last_step >= repeat_interval {
            let old = *value;
            *value = value.saturating_sub(1).max(minimum);
            state.last_step = now;
            state.initial_applied = true;
            changed |= *value != old;
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(16));
    } else if !ui.input(|input| input.pointer.primary_down()) {
        repeat_states.remove(&decrement_key);
    }

    changed |= ui
        .add_sized(
            [56.0, ui.spacing().interact_size.y],
            egui::DragValue::new(value)
                .range(minimum..=maximum)
                .speed(1),
        )
        .changed();

    let increment = ui.small_button("+");
    let increment_key = format!("{id}-increment");
    if increment.is_pointer_button_down_on() && !repeat_states.contains_key(&increment_key) {
        repeat_states.insert(
            increment_key.clone(),
            RepeatState {
                pressed_at: now,
                last_step: now,
                initial_applied: false,
            },
        );
    }
    if repeat_states.contains_key(&increment_key) && ui.input(|input| input.pointer.primary_down())
    {
        let state = repeat_states
            .entry(increment_key.clone())
            .or_insert(RepeatState {
                pressed_at: now,
                last_step: now,
                initial_applied: true,
            });
        let repeat_interval = if now - state.pressed_at < 0.5 {
            0.5
        } else {
            0.05
        };
        if !state.initial_applied || now - state.last_step >= repeat_interval {
            let old = *value;
            *value = value.saturating_add(1).min(maximum);
            state.last_step = now;
            state.initial_applied = true;
            changed |= *value != old;
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(16));
    } else if !ui.input(|input| input.pointer.primary_down()) {
        repeat_states.remove(&increment_key);
    }

    changed
}

impl eframe::App for SoleniaApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_workers();

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Batch MKV Multiplexer");
                ui.separator();
                if ui
                    .add_enabled(
                        !self.probing && !self.processing,
                        egui::Button::new("Input folder…"),
                    )
                    .clicked()
                {
                    self.select_input_folder();
                }
                if ui
                    .add_enabled(!self.processing, egui::Button::new("mkvmerge…"))
                    .clicked()
                {
                    self.choose_mkvmerge();
                }
                if ui
                    .add_enabled(
                        !self.probing && !self.processing,
                        egui::Button::new("Output folder…"),
                    )
                    .clicked()
                    && let Some(folder) = rfd::FileDialog::new()
                        .set_title("Select the output folder")
                        .pick_folder()
                {
                    self.output_folder = Some(folder);
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("mkvmerge:");
                ui.label(path_label(self.mkvmerge_path.as_deref(), "not found"));
                ui.separator();
                ui.label("Input:");
                ui.label(path_label(self.input_folder.as_deref(), "none"));
                ui.separator();
                ui.label("Output:");
                ui.label(path_label(self.output_folder.as_deref(), "none"));
            });
        });

        egui::SidePanel::left("tracks")
            .resizable(true)
            .default_width(360.0)
            .show(ctx, |ui| {
                ui.heading("Tracks to keep");
                ui.label("Selections apply by order within each track type. Missing tracks are skipped per file.");
                ui.separator();
                if self.probing {
                    ui.spinner();
                    ui.label("Inspecting MKV files…");
                } else if self.files.is_empty() {
                    ui.label("Choose an input folder to enumerate its tracks.");
                } else {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        self.draw_track_section(ui, TrackKind::Video);
                        self.draw_track_section(ui, TrackKind::Audio);
                        self.draw_track_section(ui, TrackKind::Subtitles);
                    });
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Input files and output names");
            ui.label("Filename previews update automatically from the rules below. The .mkv extension is added when needed.");
            ui.label("Source chapters are retained automatically when they exist.");
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.processing, egui::Button::new("Reset"))
                    .clicked()
                {
                    self.reset_filename_options();
                }
            });

            let mut rename_changed = false;
            ui.add_enabled_ui(!self.processing, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Remove");
                    rename_changed |= number_stepper(
                        ui,
                        &mut self.remove_first_count,
                        0,
                        usize::MAX,
                        "remove-first",
                        &mut self.repeat_states,
                    );
                    ui.label("first characters");
                    ui.separator();
                    ui.label("Remove");
                    rename_changed |= number_stepper(
                        ui,
                        &mut self.remove_last_count,
                        0,
                        usize::MAX,
                        "remove-last",
                        &mut self.repeat_states,
                    );
                    ui.label("last characters");
                    ui.separator();
                    rename_changed |= ui.checkbox(&mut self.title_case, "Title Case").changed();
                });

                ui.collapsing("Replace character rules", |ui| {
                    let mut remove_rule = None;
                    for (index, rule) in self.replace_rules.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("{}.", index + 1));
                            rename_changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut rule.from)
                                        .desired_width(24.0)
                                        .char_limit(1),
                                )
                                .changed();
                            ui.label("with");
                            rename_changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut rule.to)
                                        .desired_width(24.0)
                                        .char_limit(1),
                                )
                                .changed();
                            if ui.small_button("×").clicked() {
                                remove_rule = Some(index);
                            }
                        });
                    }
                    if let Some(index) = remove_rule {
                        self.replace_rules.remove(index);
                        if self.replace_rules.is_empty() {
                            self.replace_rules.push(ReplaceRule::default());
                        }
                        rename_changed = true;
                    }
                    if ui.small_button("+ Add replacement rule").clicked() {
                        self.replace_rules.push(ReplaceRule::default());
                    }
                });

                ui.collapsing("Insert string rules", |ui| {
                    let mut remove_rule = None;
                    for (index, rule) in self.insert_rules.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("{}.", index + 1));
                            rename_changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut rule.text)
                                        .desired_width(140.0),
                                )
                                .changed();
                            ui.label("at character");
                            rename_changed |= number_stepper(
                                ui,
                                &mut rule.position,
                                1,
                                usize::MAX,
                                &format!("insert-position-{index}"),
                                &mut self.repeat_states,
                            );
                            if ui.small_button("×").clicked() {
                                remove_rule = Some(index);
                            }
                        });
                    }
                    if let Some(index) = remove_rule {
                        self.insert_rules.remove(index);
                        if self.insert_rules.is_empty() {
                            self.insert_rules.push(InsertRule::default());
                        }
                        rename_changed = true;
                    }
                    if ui.small_button("+ Add insertion rule").clicked() {
                        self.insert_rules.push(InsertRule::default());
                    }
                });
            });
            if rename_changed {
                self.apply_filename_rules();
            }
            ui.separator();

            egui::ScrollArea::both()
                .id_salt("files")
                .max_height(430.0)
                .show(ui, |ui| {
                    if self.files.is_empty() {
                        ui.label("No inspected files.");
                    } else {
                        let font = egui::TextStyle::Body.resolve(ui.style());
                        egui::Grid::new("file-grid")
                            .striped(true)
                            .num_columns(7)
                            .min_col_width(18.0)
                            .spacing([4.0, 2.0])
                            .show(ui, |ui| {
                                ui.strong("");
                                ui.strong("V").on_hover_text("Video Tracks");
                                ui.strong("A").on_hover_text("Audio Tracks");
                                ui.strong("S").on_hover_text("Subtitle Tracks");
                                ui.strong("C").on_hover_text("Chapters");
                                ui.strong("Filename");
                                ui.label("");
                                ui.end_row();

                                for file in &mut self.files {
                                    ui.checkbox(&mut file.enabled, "");
                                    for count in file.track_counts() {
                                        ui.label(count.to_string());
                                    }

                                    let natural_width = ui.fonts_mut(|fonts| {
                                        fonts
                                            .layout_no_wrap(
                                                file.output_name.clone(),
                                                font.clone(),
                                                egui::Color32::PLACEHOLDER,
                                            )
                                            .rect
                                            .width()
                                    });
                                    let natural_width = natural_width.max(80.0) + 18.0;
                                    let filename_width =
                                        file.filename_width.unwrap_or(natural_width);
                                    ui.add_sized(
                                        [filename_width, ui.spacing().interact_size.y],
                                        egui::TextEdit::singleline(&mut file.output_name)
                                            .interactive(false),
                                    )
                                    .on_hover_text(format!("Source: {}", file.path.display()));

                                    let resize = ui.allocate_response(
                                        egui::vec2(10.0, ui.spacing().interact_size.y),
                                        egui::Sense::drag(),
                                    );
                                    if resize.hovered() {
                                        ui.ctx()
                                            .set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                                    }
                                    if resize.double_clicked() {
                                        file.filename_width = None;
                                    } else if resize.dragged() {
                                        file.filename_width = Some(
                                            (filename_width + resize.drag_delta().x)
                                                .clamp(60.0, 2000.0),
                                        );
                                    }
                                    ui.painter().line_segment(
                                        [resize.rect.center_top(), resize.rect.center_bottom()],
                                        ui.visuals().widgets.inactive.bg_stroke,
                                    );
                                    ui.end_row();
                                }
                            });
                    }
                });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can_process = !self.probing && !self.processing && !self.files.is_empty();
                if ui
                    .add_enabled(can_process, egui::Button::new("Start batch"))
                    .clicked()
                {
                    self.start_batch();
                }
                if self.processing
                    && ui.button("Cancel remaining files").clicked()
                    && let Some(cancel) = &self.cancel_batch
                {
                    cancel.store(true, Ordering::Relaxed);
                }
                if self.processing {
                    ui.spinner();
                    ui.label(format!(
                        "Processing {} of {}",
                        self.completed_files + usize::from(self.active_file.is_some()),
                        self.files.iter().filter(|file| file.enabled).count()
                    ));
                }
            });

            self.update_preview();
            egui::CollapsingHeader::new("Command preview")
                .default_open(false)
                .show(ui, |ui| {
                    egui::TextEdit::multiline(&mut self.command_preview)
                        .desired_rows(2)
                        .interactive(false)
                        .show(ui);
                });

            if let Some(status) = &self.status {
                let color = if status.error {
                    egui::Color32::LIGHT_RED
                } else {
                    egui::Color32::LIGHT_GREEN
                };
                ui.colored_label(color, &status.text);
            }

            ui.separator();
            ui.horizontal(|ui| {
                ui.strong("Log");
                if ui.small_button("Clear").clicked() {
                    self.log.clear();
                }
            });
            egui::ScrollArea::vertical()
                .id_salt("log")
                .stick_to_bottom(true)
                .max_height(140.0)
                .show(ui, |ui| {
                    for line in &self.log {
                        ui.label(line);
                    }
                });
        });

        if self.probing || self.processing {
            ctx.request_repaint();
        }
    }
}

fn path_label(path: Option<&Path>, fallback: &str) -> String {
    path.map(|path| path.display().to_string())
        .unwrap_or_else(|| fallback.to_owned())
}

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod mkv;

use eframe::egui;
use mkv::{BatchEvent, MediaFile, TrackKind, TrackSelections};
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
        }
    }
}

#[derive(Clone)]
struct StatusMessage {
    text: String,
    error: bool,
}

impl SoleniaApp {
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
        for (_, file) in &enabled_files {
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
            for (index, file) in enabled_files {
                if worker_cancel.load(Ordering::Relaxed) {
                    let _ = sender.send(BatchEvent::MuxCancelled);
                    break;
                }
                let _ = sender.send(BatchEvent::MuxStarted(index));
                let output = output_folder.join(mkv::normalized_output_name(&file.output_name));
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
            ui.label(format!(
                "({count} ordered track{} maximum)",
                if count == 1 { "" } else { "s" }
            ));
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
            ui.label("Output names are filenames only. The .mkv extension is added when needed.");
            ui.separator();

            egui::ScrollArea::vertical()
                .id_salt("files")
                .max_height(430.0)
                .show(ui, |ui| {
                    if self.files.is_empty() {
                        ui.label("No inspected files.");
                    } else {
                        egui::Grid::new("file-grid")
                            .striped(true)
                            .num_columns(4)
                            .show(ui, |ui| {
                                ui.strong("Use");
                                ui.strong("Source");
                                ui.strong("Tracks");
                                ui.strong("Output filename");
                                ui.end_row();
                                for file in &mut self.files {
                                    ui.checkbox(&mut file.enabled, "");
                                    ui.label(
                                        file.path.file_name().unwrap_or_default().to_string_lossy(),
                                    )
                                    .on_hover_text(file.path.display().to_string());
                                    ui.label(file.track_counts());
                                    ui.text_edit_singleline(&mut file.output_name);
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

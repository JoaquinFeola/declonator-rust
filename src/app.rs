//! The window: folders to scan, the search, the list of duplicates and the deletion.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use declonator::deletion::{self, DeletionFailure, DeletionPlan};
use declonator::format;
use declonator::scan::{self, Cancelled, DuplicateGroup, FileEntry, Progress, ScanOptions, ScanResult, Stage};
use eframe::egui::{self, Align, Color32, Layout, RichText, Sense};
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

const ROW_HEIGHT: f32 = 22.0;
const CHECK_WIDTH: f32 = 56.0;
const SIZE_WIDTH: f32 = 90.0;
const DATE_WIDTH: f32 = 130.0;
const BYTES_PER_KB: u64 = 1024;
const MAX_LISTED_FAILURES: usize = 10;
const APP_TITLE: &str = "Declonator";
const IDLE_STATUS: &str = "Agregá una o más carpetas y presioná «Buscar duplicados».";

/// One line of the result list: a group's header, or one of its files.
#[derive(Clone, Copy)]
enum Row {
    Header(usize),
    File(usize, usize),
}

enum ScanMessage {
    Progress(Progress),
    Finished(Result<ScanResult, Cancelled>),
}

enum DeleteMessage {
    Progress(usize, usize),
    Finished(Vec<DeletionFailure>),
}

enum Job {
    Scan {
        messages: Receiver<ScanMessage>,
        cancel: Arc<AtomicBool>,
        started: Instant,
    },
    Delete {
        messages: Receiver<DeleteMessage>,
        plan: DeletionPlan,
    },
}

pub struct DeclonatorApp {
    folders: Vec<PathBuf>,
    selected_folder: Option<usize>,
    min_size_kb: String,
    include_hidden: bool,
    scanned_roots: Vec<PathBuf>,
    groups: Vec<DuplicateGroup>,
    marked: Vec<Vec<bool>>,
    rows: Vec<Row>,
    reclaimable: u64,
    extra_copies: usize,
    marked_count: usize,
    marked_bytes: u64,
    job: Option<Job>,
    progress: Option<f32>,
    status: String,
}

impl DeclonatorApp {
    pub fn new(folders: Vec<PathBuf>) -> Self {
        Self {
            folders,
            selected_folder: None,
            min_size_kb: "0".to_owned(),
            include_hidden: false,
            scanned_roots: Vec::new(),
            groups: Vec::new(),
            marked: Vec::new(),
            rows: Vec::new(),
            reclaimable: 0,
            extra_copies: 0,
            marked_count: 0,
            marked_bytes: 0,
            job: None,
            progress: None,
            status: IDLE_STATUS.to_owned(),
        }
    }

    fn is_busy(&self) -> bool {
        self.job.is_some()
    }

    fn add_folders(&mut self, folders: impl IntoIterator<Item = PathBuf>) {
        for folder in folders {
            let listed = self
                .folders
                .iter()
                .any(|existing| existing.as_os_str().eq_ignore_ascii_case(folder.as_os_str()));
            if !listed && folder.is_dir() {
                self.folders.push(folder);
            }
        }
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let Ok(kilobytes) = self.min_size_kb.trim().parse::<u64>() else {
            MessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title(APP_TITLE)
                .set_description("El tamaño mínimo tiene que ser un número entero de KB, 0 o mayor.")
                .show();
            return;
        };

        let options = ScanOptions {
            roots: self.folders.clone(),
            min_size: kilobytes.saturating_mul(BYTES_PER_KB).max(1),
            include_hidden: self.include_hidden,
        };
        self.scanned_roots = self.folders.clone();
        self.load_results(Vec::new());
        self.progress = None;
        self.status = "Buscando archivos…".to_owned();

        let (sender, messages) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_ctx = ctx.clone();
        std::thread::spawn(move || {
            let progress_sender = sender.clone();
            let progress_ctx = worker_ctx.clone();
            let report = move |progress: Progress| {
                let _ = progress_sender.send(ScanMessage::Progress(progress));
                progress_ctx.request_repaint();
            };
            let result = scan::scan(&options, &worker_cancel, &report);
            let _ = sender.send(ScanMessage::Finished(result));
            worker_ctx.request_repaint();
        });

        self.job = Some(Job::Scan {
            messages,
            cancel,
            started: Instant::now(),
        });
    }

    fn start_delete(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let plan = deletion::plan(&self.groups, &self.marked, deletion::is_unchanged_on_disk);
        let skipped = describe_skipped(&plan);

        if plan.to_delete.is_empty() {
            MessageDialog::new()
                .set_level(MessageLevel::Info)
                .set_title(APP_TITLE)
                .set_description(format!("No hay archivos que se puedan eliminar.\n\n{skipped}"))
                .set_parent(frame)
                .show();
            return;
        }

        let mut question = format!(
            "¿Enviar {} archivos ({}) a la Papelera de reciclaje?\n\n\
             De cada grupo queda al menos una copia, y lo que se elimine se puede recuperar desde la Papelera.",
            format::thousands(plan.to_delete.len() as u64),
            format::bytes(plan.bytes_to_free()),
        );
        if !skipped.is_empty() {
            question.push_str("\n\n");
            question.push_str(&skipped);
        }

        let answer = MessageDialog::new()
            .set_level(MessageLevel::Warning)
            .set_title("Confirmar eliminación")
            .set_description(question)
            .set_buttons(MessageButtons::YesNo)
            .set_parent(frame)
            .show();
        if answer != MessageDialogResult::Yes {
            return;
        }

        self.status = format!(
            "Enviando {} archivos a la Papelera…",
            format::thousands(plan.to_delete.len() as u64)
        );
        self.progress = Some(0.0);

        let (sender, messages) = mpsc::channel();
        let files = plan.to_delete.clone();
        let worker_ctx = ctx.clone();
        std::thread::spawn(move || {
            let progress_sender = sender.clone();
            let progress_ctx = worker_ctx.clone();
            let failures = deletion::send_to_trash(&files, |done, total| {
                let _ = progress_sender.send(DeleteMessage::Progress(done, total));
                progress_ctx.request_repaint();
            });
            let _ = sender.send(DeleteMessage::Finished(failures));
            worker_ctx.request_repaint();
        });

        self.job = Some(Job::Delete { messages, plan });
    }

    /// Applies what the background work reported since the last frame.
    fn poll_job(&mut self, frame: &eframe::Frame) {
        let Some(job) = self.job.take() else {
            return;
        };

        match job {
            Job::Scan {
                messages,
                cancel,
                started,
            } => {
                let mut finished = None;
                for message in messages.try_iter() {
                    match message {
                        ScanMessage::Progress(progress) => self.show_scan_progress(progress),
                        ScanMessage::Finished(result) => finished = Some(result),
                    }
                }
                match finished {
                    None => {
                        self.job = Some(Job::Scan {
                            messages,
                            cancel,
                            started,
                        })
                    }
                    Some(Ok(result)) => self.finish_scan(result, started),
                    Some(Err(Cancelled)) => {
                        self.progress = None;
                        self.status = "Búsqueda cancelada.".to_owned();
                    }
                }
            }
            Job::Delete { messages, plan } => {
                let mut finished = None;
                for message in messages.try_iter() {
                    match message {
                        DeleteMessage::Progress(done, total) => {
                            self.progress = Some(done as f32 / total.max(1) as f32);
                        }
                        DeleteMessage::Finished(failures) => finished = Some(failures),
                    }
                }
                match finished {
                    None => self.job = Some(Job::Delete { messages, plan }),
                    Some(failures) => self.finish_delete(&plan, &failures, frame),
                }
            }
        }
    }

    fn show_scan_progress(&mut self, progress: Progress) {
        let done = format::thousands(progress.done as u64);
        let total = format::thousands(progress.total as u64);
        self.progress = (progress.total > 0).then(|| progress.done as f32 / progress.total as f32);
        self.status = match progress.stage {
            Stage::Listing => format!("Buscando archivos… {done} encontrados"),
            Stage::ComparingPrefix => {
                format!("Comparando el comienzo de los archivos del mismo tamaño… {done} de {total}")
            }
            Stage::ComparingContent => format!("Comparando el contenido completo… {done} de {total}"),
        };
    }

    fn finish_scan(&mut self, result: ScanResult, started: Instant) {
        self.progress = None;
        let seconds = started.elapsed().as_secs_f32();
        let mut status = format!(
            "Listo: {} archivos analizados en {} s, {} grupos de duplicados.",
            format::thousands(result.files_scanned as u64),
            format!("{seconds:.1}").replace('.', ","),
            format::thousands(result.groups.len() as u64),
        );
        if !result.unreadable.is_empty() {
            status.push_str(&format!(
                " {} archivos no se pudieron leer.",
                format::thousands(result.unreadable.len() as u64)
            ));
        }
        self.status = status;
        self.load_results(result.groups);
    }

    fn finish_delete(&mut self, plan: &DeletionPlan, failures: &[DeletionFailure], frame: &eframe::Frame) {
        self.progress = None;
        let deleted: Vec<&FileEntry> = plan
            .to_delete
            .iter()
            .filter(|file| failures.iter().all(|failure| failure.path != file.path))
            .collect();
        let freed: u64 = deleted.iter().map(|file| file.size).sum();
        self.remove_files(&deleted);
        self.status = format!(
            "Se enviaron {} archivos ({}) a la Papelera de reciclaje.",
            format::thousands(deleted.len() as u64),
            format::bytes(freed),
        );

        if failures.is_empty() {
            return;
        }
        let mut text = format!(
            "{} archivos no se pudieron enviar a la Papelera y siguen en su lugar:\n\n",
            format::thousands(failures.len() as u64)
        );
        for failure in failures.iter().take(MAX_LISTED_FAILURES) {
            text.push_str(&format!("{}\n    {}\n", failure.path.display(), failure.reason));
        }
        MessageDialog::new()
            .set_level(MessageLevel::Warning)
            .set_title(APP_TITLE)
            .set_description(text)
            .set_parent(frame)
            .show();
    }

    fn remove_files(&mut self, deleted: &[&FileEntry]) {
        let mut groups = Vec::with_capacity(self.groups.len());
        let mut marked = Vec::with_capacity(self.marked.len());
        for (group, marks) in std::mem::take(&mut self.groups).into_iter().zip(std::mem::take(&mut self.marked)) {
            let (files, marks): (Vec<FileEntry>, Vec<bool>) = group
                .files
                .into_iter()
                .zip(marks)
                .filter(|(file, _)| deleted.iter().all(|gone| gone.path != file.path))
                .unzip();
            if files.len() > 1 {
                groups.push(DuplicateGroup { size: group.size, files });
                marked.push(marks);
            }
        }
        self.load_results(groups);
        self.marked = marked;
        self.recount_marks();
    }

    fn load_results(&mut self, groups: Vec<DuplicateGroup>) {
        self.rows = groups
            .iter()
            .enumerate()
            .flat_map(|(index, group)| {
                std::iter::once(Row::Header(index)).chain((0..group.files.len()).map(move |file| Row::File(index, file)))
            })
            .collect();
        self.marked = groups.iter().map(|group| vec![false; group.files.len()]).collect();
        self.reclaimable = groups.iter().map(DuplicateGroup::reclaimable).sum();
        self.extra_copies = groups.iter().map(|group| group.files.len() - 1).sum();
        self.groups = groups;
        self.recount_marks();
    }

    fn recount_marks(&mut self) {
        self.marked_count = 0;
        self.marked_bytes = 0;
        for (group, marks) in self.groups.iter().zip(&self.marked) {
            let count = marks.iter().filter(|&&mark| mark).count();
            self.marked_count += count;
            self.marked_bytes += group.size * count as u64;
        }
    }

    fn mark_all_except(&mut self, keep: impl Fn(&[FileEntry]) -> Option<usize>) {
        for (group, marks) in self.groups.iter().zip(&mut self.marked) {
            let survivor = keep(&group.files);
            for (index, mark) in marks.iter_mut().enumerate() {
                *mark = Some(index) != survivor;
            }
        }
        self.recount_marks();
    }

    fn set_mark(&mut self, group: usize, file: usize, mark: bool) {
        let current = &mut self.marked[group][file];
        if *current == mark {
            return;
        }
        *current = mark;
        let size = self.groups[group].size;
        if mark {
            self.marked_count += 1;
            self.marked_bytes += size;
        } else {
            self.marked_count -= 1;
            self.marked_bytes -= size;
        }
    }

    fn folders_panel(&mut self, ui: &mut egui::Ui) {
        let busy = self.is_busy();
        ui.add_space(10.0);
        ui.label(RichText::new("Carpetas a revisar (también podés arrastrarlas a la ventana)").strong());
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            let buttons_width = 150.0;
            let list_width = (ui.available_width() - buttons_width - 10.0).max(200.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(list_width - 14.0);
                ui.set_min_height(70.0);
                egui::ScrollArea::vertical().max_height(70.0).auto_shrink([false, true]).show(ui, |ui| {
                    if self.folders.is_empty() {
                        ui.weak("Ninguna carpeta todavía.");
                    }
                    for (index, folder) in self.folders.iter().enumerate() {
                        let selected = self.selected_folder == Some(index);
                        if ui.selectable_label(selected, folder.display().to_string()).clicked() {
                            self.selected_folder = Some(index);
                        }
                    }
                });
            });

            ui.vertical(|ui| {
                ui.set_width(buttons_width);
                let add = egui::Button::new("Agregar carpetas…").min_size([buttons_width, 28.0].into());
                if ui.add_enabled(!busy, add).clicked() {
                    let picked = rfd::FileDialog::new()
                        .set_title("Elegí las carpetas donde buscar duplicados")
                        .pick_folders();
                    self.add_folders(picked.unwrap_or_default());
                }
                let remove = egui::Button::new("Quitar").min_size([buttons_width, 28.0].into());
                if ui.add_enabled(!busy && self.selected_folder.is_some(), remove).clicked()
                    && let Some(index) = self.selected_folder.take() {
                        self.folders.remove(index);
                    }
            });
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label("Ignorar archivos menores a");
            ui.add_enabled(
                !busy,
                egui::TextEdit::singleline(&mut self.min_size_kb)
                    .desired_width(60.0)
                    .align(egui::Align2::RIGHT_CENTER),
            );
            ui.label("KB");
            ui.add_space(20.0);
            ui.add_enabled(!busy, egui::Checkbox::new(&mut self.include_hidden, "Incluir archivos ocultos"));

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(Job::Scan { cancel, .. }) = &self.job
                    && ui.button("Cancelar").clicked() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                let search = egui::Button::new(RichText::new("Buscar duplicados").strong()).min_size([150.0, 28.0].into());
                if ui.add_enabled(!busy && !self.folders.is_empty(), search).clicked() {
                    self.start_scan(ui.ctx());
                }
            });
        });

        ui.add_space(8.0);
        if self.is_busy() {
            let bar = match self.progress {
                Some(fraction) => egui::ProgressBar::new(fraction).desired_height(6.0),
                None => egui::ProgressBar::new(0.0).desired_height(6.0).animate(true),
            };
            ui.add(bar);
        }
        ui.label(RichText::new(&self.status).weak());
        ui.add_space(6.0);
    }

    fn actions_panel(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let busy = self.is_busy();
        let has_results = !self.groups.is_empty() && !busy;
        ui.add_space(8.0);

        let headline = if self.groups.is_empty() {
            "Sin duplicados para mostrar".to_owned()
        } else {
            format!("Podés liberar {}", format::bytes(self.reclaimable))
        };
        ui.label(RichText::new(headline).size(20.0).strong());
        if !self.groups.is_empty() {
            ui.label(RichText::new(format!(
                "{} grupos con {} copias de más.  Marcados: {} archivos ({}).",
                format::thousands(self.groups.len() as u64),
                format::thousands(self.extra_copies as u64),
                format::thousands(self.marked_count as u64),
                format::bytes(self.marked_bytes),
            ))
            .weak());
        }

        ui.add_space(8.0);
        // A plain horizontal row: a right-to-left layout here stretched the panel over the list.
        ui.horizontal(|ui| {
            if ui
                .add_enabled(has_results, egui::Button::new("Marcar todas menos la más antigua"))
                .on_hover_text("En cada grupo conserva la copia modificada hace más tiempo")
                .clicked()
            {
                self.mark_all_except(oldest);
            }
            if ui
                .add_enabled(has_results, egui::Button::new("Marcar todas menos la más reciente"))
                .on_hover_text("En cada grupo conserva la copia modificada por última vez")
                .clicked()
            {
                self.mark_all_except(newest);
            }
            if ui
                .add_enabled(!busy && self.marked_count > 0, egui::Button::new("Desmarcar todo"))
                .clicked()
            {
                for marks in &mut self.marked {
                    marks.fill(false);
                }
                self.recount_marks();
            }
            ui.add_space(24.0);
            let delete = egui::Button::new(RichText::new("Enviar marcados a la Papelera…").strong());
            if ui.add_enabled(!busy && self.marked_count > 0, delete).clicked() {
                self.start_delete(ui.ctx(), frame);
            }
        });
        ui.add_space(10.0);
    }

    fn results_list(&mut self, ui: &mut egui::Ui) {
        if self.rows.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(
                        "Los archivos con contenido idéntico aparecen acá, agrupados.\n\
                         Nada se elimina hasta que marques copias y lo confirmes.",
                    )
                    .weak(),
                );
            });
            return;
        }

        let widths = ColumnWidths::for_width(ui.available_width());
        ui.horizontal(|ui| {
            cell(ui, widths.check, Align::Min, egui::Label::new(RichText::new("Borrar").strong()));
            cell(ui, widths.name, Align::Min, egui::Label::new(RichText::new("Nombre").strong()));
            cell(ui, widths.folder, Align::Min, egui::Label::new(RichText::new("Carpeta").strong()));
            cell(ui, SIZE_WIDTH, Align::Max, egui::Label::new(RichText::new("Tamaño").strong()));
            cell(ui, DATE_WIDTH, Align::Max, egui::Label::new(RichText::new("Modificado").strong()));
        });
        ui.separator();

        let busy = self.is_busy();
        let mut changes: Vec<(usize, usize, bool)> = Vec::new();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, ROW_HEIGHT, self.rows.len(), |ui, visible| {
                for row in &self.rows[visible] {
                    match *row {
                        Row::Header(group) => self.header_row(ui, group),
                        Row::File(group, file) => {
                            let mut mark = self.marked[group][file];
                            self.file_row(ui, &widths, group, file, &mut mark, busy);
                            if mark != self.marked[group][file] {
                                changes.push((group, file, mark));
                            }
                        }
                    }
                }
            });

        for (group, file, mark) in changes {
            self.set_mark(group, file, mark);
        }
    }

    fn header_row(&self, ui: &mut egui::Ui, group: usize) {
        let duplicate = &self.groups[group];
        let text = format!(
            "Grupo {}  ·  {} copias de {}  ·  {} recuperables",
            format::thousands(group as u64 + 1),
            duplicate.files.len(),
            format::bytes(duplicate.size),
            format::bytes(duplicate.reclaimable()),
        );
        let width = ui.available_width();
        cell(ui, width, Align::Min, egui::Label::new(RichText::new(text).strong()).truncate());
    }

    fn file_row(&self, ui: &mut egui::Ui, widths: &ColumnWidths, group: usize, file: usize, mark: &mut bool, busy: bool) {
        let entry = &self.groups[group].files[file];
        let name = entry
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let folder = entry.path.parent().unwrap_or(Path::new(""));
        let modified = entry
            .modified
            .map(|time| chrono::DateTime::<chrono::Local>::from(time).format("%d/%m/%Y %H:%M").to_string())
            .unwrap_or_default();

        ui.horizontal(|ui| {
            ui.add_enabled_ui(!busy, |ui| {
                ui.add_sized([widths.check, ROW_HEIGHT], egui::Checkbox::without_text(mark))
                    .on_hover_text("Marcar esta copia para enviarla a la Papelera");
            });

            let name_color = if *mark { Color32::from_rgb(0xC4, 0x3E, 0x1C) } else { ui.visuals().text_color() };
            let name_label = cell(
                ui,
                widths.name,
                Align::Min,
                egui::Label::new(RichText::new(name).color(name_color)).truncate().sense(Sense::click()),
            );
            let folder_label = cell(
                ui,
                widths.folder,
                Align::Min,
                egui::Label::new(format::folder_under_roots(folder, &self.scanned_roots))
                    .truncate()
                    .sense(Sense::click()),
            )
            .on_hover_text(folder.display().to_string());
            cell(ui, SIZE_WIDTH, Align::Max, egui::Label::new(format::bytes(entry.size)));
            cell(ui, DATE_WIDTH, Align::Max, egui::Label::new(modified));

            for label in [&name_label, &folder_label] {
                if label.double_clicked() {
                    open_location(&entry.path);
                }
                label.context_menu(|ui| {
                    if ui.button("Abrir ubicación en el Explorador").clicked() {
                        open_location(&entry.path);
                        ui.close();
                    }
                    let toggle = if *mark { "Desmarcar" } else { "Marcar para eliminar" };
                    if ui.add_enabled(!busy, egui::Button::new(toggle)).clicked() {
                        *mark = !*mark;
                        ui.close();
                    }
                });
            }
        });
    }
}

impl eframe::App for DeclonatorApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.poll_job(frame);

        let dropped: Vec<PathBuf> = ui
            .ctx()
            .input(|input| input.raw.dropped_files.iter().map(|file| file.path().to_path_buf()).collect());
        if !dropped.is_empty() && !self.is_busy() {
            self.add_folders(dropped);
        }

        egui::Panel::top("folders").show(ui, |ui| self.folders_panel(ui));
        egui::Panel::bottom("actions").show(ui, |ui| self.actions_panel(ui, frame));
        egui::CentralPanel::default().show(ui, |ui| self.results_list(ui));
    }
}

/// A fixed-width cell of a row, its content aligned to the start (`Min`) or the end (`Max`).
fn cell(ui: &mut egui::Ui, width: f32, align: Align, widget: impl egui::Widget) -> egui::Response {
    let layout = if align == Align::Max {
        Layout::right_to_left(Align::Center)
    } else {
        Layout::left_to_right(Align::Center)
    };
    ui.allocate_ui_with_layout(egui::vec2(width, ROW_HEIGHT), layout, |ui| {
        ui.set_min_size(egui::vec2(width, ROW_HEIGHT));
        ui.add(widget)
    })
    .inner
}

struct ColumnWidths {
    check: f32,
    name: f32,
    folder: f32,
}

impl ColumnWidths {
    fn for_width(available: f32) -> Self {
        let spacing = 5.0 * 8.0;
        let flexible = (available - CHECK_WIDTH - SIZE_WIDTH - DATE_WIDTH - spacing).max(200.0);
        Self {
            check: CHECK_WIDTH,
            name: flexible * 0.38,
            folder: flexible * 0.62,
        }
    }
}

fn oldest(files: &[FileEntry]) -> Option<usize> {
    files
        .iter()
        .enumerate()
        .min_by_key(|(_, file)| file.modified)
        .map(|(index, _)| index)
}

fn newest(files: &[FileEntry]) -> Option<usize> {
    files
        .iter()
        .enumerate()
        .max_by_key(|(_, file)| file.modified)
        .map(|(index, _)| index)
}

fn describe_skipped(plan: &DeletionPlan) -> String {
    let mut lines = Vec::new();
    if plan.groups_without_survivor > 0 {
        lines.push(format!(
            "• En {} grupos están marcadas todas las copias (o la que quedaba sin marcar ya no existe): de esos grupos no se elimina nada.",
            format::thousands(plan.groups_without_survivor as u64)
        ));
    }
    if !plan.changed.is_empty() {
        lines.push(format!(
            "• {} archivos marcados cambiaron o desaparecieron desde la búsqueda: no se eliminan.",
            format::thousands(plan.changed.len() as u64)
        ));
    }
    lines.join("\n")
}

#[cfg(windows)]
fn open_location(path: &Path) {
    use std::os::windows::process::CommandExt;

    // Explorer parses its own command line: the path goes quoted after the comma.
    let _ = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn();
}

#[cfg(not(windows))]
fn open_location(path: &Path) {
    if let Some(folder) = path.parent() {
        let _ = std::process::Command::new("xdg-open").arg(folder).spawn();
    }
}

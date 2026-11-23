use std::path::PathBuf;
use std::sync::mpsc;

use egui::{Context, Ui};
use odm_tools::rclone::{Client, Entry, Error, Remote, RemotePath};
use tokio::runtime::Handle;

use super::{DownloadPick, Preferences, Task, transfer};
use crate::i18n::{mark, t};
use crate::model::Status;
use crate::selection::{Pick, Selection};

const TITLE: &str = mark("Cloud Browser");

pub enum Action {
    Settings,
    Download {
        config: PathBuf,
        root: PathBuf,
        files: Vec<DownloadPick>,
    },
    Upload {
        config: PathBuf,
        folder: RemotePath,
        paths: Vec<PathBuf>,
    },
    Cancel(u64),
    Retry(u64),
}

pub struct TransferRow {
    pub id: u64,
    pub name: String,
    pub status: Status,
    pub status_text: String,
    pub rate: f64,
    pub bytes: u64,
    pub size: Option<u64>,
}

struct Listing {
    rows: mpsc::Receiver<Entry>,
    task: Option<Task<()>>,
}

enum Work {
    Refresh,
    Link(url::Url),
    Properties(Entry),
    Downloads(PathBuf, PathBuf, Vec<DownloadPick>),
}

#[derive(Clone, Copy)]
enum FileAction {
    Download,
    Rename,
    Delete,
    CopyLink,
    Properties,
}

enum Prompt {
    Mkdir(String),
    Rename(Entry, String),
    Delete(Vec<Entry>),
    Properties(Entry),
}

#[derive(Default)]
pub struct Browser {
    prefs: Option<Preferences>,
    client: Option<Client>,
    remotes: Vec<Remote>,
    connecting: Option<Task<(Client, Vec<Remote>)>>,
    listing: Option<Listing>,
    history: Vec<RemotePath>,
    at: usize,
    entries: Vec<Entry>,
    visible: Vec<u64>,
    dirty: bool,
    selection: Selection,
    search: String,
    sort: (usize, bool),
    work: Option<Task<Work>>,
    prompt: Option<Prompt>,
    error: Option<String>,
    drops: crate::droptarget::Drops,
}

impl Browser {
    pub fn focus(ctx: &Context) {
        crate::dialogs::raise(ctx, viewport());
    }

    pub fn re_detect(&mut self) {
        self.prefs = None;
    }

    pub fn show(
        &mut self,
        ctx: &Context,
        rt: &Handle,
        prefs: &Preferences,
        transfers: &[TransferRow],
    ) -> (bool, Vec<Action>) {
        if self.prefs.as_ref() != Some(prefs) {
            self.connect(prefs, rt, ctx);
        }
        self.poll(rt, ctx);
        let mut actions = Vec::new();
        if let Some(result) = Task::poll(&mut self.work, ctx) {
            match result {
                Ok(Work::Refresh) => self.refresh(rt, ctx),
                Ok(Work::Link(url)) => crate::copy_text(ctx, url.into()),
                Ok(Work::Properties(entry)) => self.prompt = Some(Prompt::Properties(entry)),
                Ok(Work::Downloads(config, root, files)) => {
                    if files.is_empty() {
                        self.error = Some(t("No files in the selection").into());
                    } else {
                        actions.push(Action::Download {
                            config,
                            root,
                            files,
                        });
                    }
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        let title = t(TITLE);
        let builder = crate::quiet(
            egui::ViewportBuilder::default()
                .with_title(title)
                .with_inner_size([850.0, 540.0])
                .with_min_inner_size([590.0, 360.0])
                .with_icon(crate::app_icon()),
        );
        let builder = if crate::offscreen() {
            builder.with_position(crate::offscreen_at())
        } else {
            builder
        };
        let open = ctx.show_viewport_immediate(viewport(), builder, |ui, _| {
            if ui.input(|i| i.viewport().close_requested()) {
                return false;
            }
            egui::Panel::left("cloud-remotes")
                .default_size(170.0)
                .show(ui, |ui| {
                    ui.heading(t("Remotes"));
                    if ui.button(t("Add cloud")).clicked() {
                        actions.push(Action::Settings);
                    }
                    if self.prompt.is_none() && ui.button(t("Refresh remotes")).clicked() {
                        self.connect(prefs, rt, ctx);
                    }
                    ui.separator();
                    let mut next = None;
                    for remote in &self.remotes {
                        let selected = self.location().is_some_and(|at| at.remote == remote.name);
                        if ui.selectable_label(selected, &remote.name).clicked() {
                            next = RemotePath::new(remote.name.clone(), String::new()).ok();
                        }
                    }
                    if self.prompt.is_none()
                        && let Some(next) = next
                    {
                        self.go(next, rt, ctx);
                    }
                });
            if !transfers.is_empty() {
                egui::Panel::bottom("cloud-transfers")
                    .default_size(105.0)
                    .show(ui, |ui| {
                        ui.heading(t("Uploads"));
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for row in transfers {
                                ui.push_id(row.id, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.strong(&row.name);
                                        ui.label(&row.status_text);
                                        if let Some(size) = row.size.filter(|n| *n > 0) {
                                            ui.add(
                                                egui::ProgressBar::new(
                                                    (row.bytes as f64 / size as f64) as f32,
                                                )
                                                .desired_width(100.0)
                                                .show_percentage(),
                                            );
                                        }
                                        if row.rate > 0.0 {
                                            ui.label(crate::model::rate(row.rate));
                                        }
                                        let control = match row.status {
                                            Status::Downloading | Status::Queued => {
                                                Some((t("Cancel"), Action::Cancel(row.id)))
                                            }
                                            Status::Stopped | Status::Error => {
                                                Some((t("Retry"), Action::Retry(row.id)))
                                            }
                                            _ => None,
                                        };
                                        if let Some((label, action)) = control
                                            && ui.button(label).clicked()
                                        {
                                            actions.push(action);
                                        }
                                    })
                                });
                            }
                        });
                    });
            }
            egui::CentralPanel::default().show(ui, |ui| self.files(ui, rt, &mut actions));
            true
        });
        (open, actions)
    }

    fn connect(&mut self, prefs: &Preferences, rt: &Handle, ctx: &Context) {
        self.prefs = Some(prefs.clone());
        self.prompt = None;
        self.work = None;
        self.listing = None;
        self.entries.clear();
        self.visible.clear();
        self.selection.reset();
        self.client = None;
        self.remotes.clear();
        self.error = None;
        let prefs = prefs.clone();
        self.connecting = Some(Task::run(rt, ctx, move |cancel| async move {
            let (_, client) = prefs.connect(cancel.child_token()).await?;
            let remotes = client.remotes(cancel).await?;
            Ok((client, remotes))
        }));
    }

    fn location(&self) -> Option<&RemotePath> {
        self.history.get(self.at)
    }

    fn poll(&mut self, rt: &Handle, ctx: &Context) {
        if let Some(result) = Task::poll(&mut self.connecting, ctx) {
            match result {
                Ok((client, remotes)) => {
                    self.client = Some(client);
                    self.remotes = remotes;
                    if self
                        .location()
                        .is_some_and(|at| self.remotes.iter().any(|r| r.name == at.remote))
                    {
                        self.refresh(rt, ctx);
                    } else if let Some(remote) = self.remotes.first() {
                        self.history.clear();
                        self.at = 0;
                        if let Ok(root) = RemotePath::new(remote.name.clone(), String::new()) {
                            self.go(root, rt, ctx);
                        }
                    } else {
                        self.history.clear();
                        self.at = 0;
                    }
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        if let Some(listing) = &mut self.listing {
            let before = self.entries.len();
            self.entries.extend(listing.rows.try_iter().take(3000));
            self.dirty |= self.entries.len() != before;
            if let Some(result) = Task::poll(&mut listing.task, ctx) {
                self.entries.extend(listing.rows.try_iter());
                self.dirty = true;
                self.listing = None;
                if let Err(error) = result {
                    self.error = Some(error.to_string());
                }
            }
        }
    }

    fn go(&mut self, at: RemotePath, rt: &Handle, ctx: &Context) {
        if self.location() != Some(&at) {
            self.history.truncate(self.at + 1);
            self.history.push(at);
            self.at = self.history.len() - 1;
        }
        self.refresh(rt, ctx);
    }

    fn refresh(&mut self, rt: &Handle, ctx: &Context) {
        let (Some(client), Some(at)) = (self.client.clone(), self.location().cloned()) else {
            return;
        };
        self.entries.clear();
        self.visible.clear();
        self.selection.reset();
        self.error = None;
        let (tx, rx) = mpsc::sync_channel(512);
        let repaint = ctx.clone();
        let task = Task::run(rt, ctx, move |cancel| async move {
            client
                .list(at, false, cancel, move |entry| {
                    tx.send(entry).map_err(|_| Error::Cancelled)?;
                    repaint.request_repaint();
                    Ok(())
                })
                .await
        });
        self.listing = Some(Listing {
            rows: rx,
            task: Some(task),
        });
    }

    fn files(&mut self, ui: &mut Ui, rt: &Handle, actions: &mut Vec<Action>) {
        let ctx = ui.ctx().clone();
        let Some(folder) = self.location().cloned().filter(|_| self.client.is_some()) else {
            if self.connecting.is_some() {
                ui.spinner();
                ui.label(t("Loading remotes…"));
            } else if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else {
                ui.label(t("Add a cloud remote to browse its files"));
            }
            return;
        };
        let busy = self.work.is_some();
        let mut location = None;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    self.at > 0 && !busy && self.prompt.is_none(),
                    egui::Button::new(t("Back")),
                )
                .clicked()
            {
                self.at -= 1;
                self.refresh(rt, &ctx);
                return;
            }
            if ui
                .add_enabled(
                    self.at + 1 < self.history.len() && !busy && self.prompt.is_none(),
                    egui::Button::new(t("Forward")),
                )
                .clicked()
            {
                self.at += 1;
                self.refresh(rt, &ctx);
                return;
            }
            if ui
                .add_enabled(
                    folder.parent().is_some() && !busy && self.prompt.is_none(),
                    egui::Button::new(t("Up")),
                )
                .clicked()
            {
                location = folder.parent();
            }
            if ui
                .add_enabled(!busy, egui::Button::new(t("Refresh")))
                .clicked()
            {
                self.refresh(rt, &ctx);
            }
            ui.separator();
            if let Ok(mut crumb) = RemotePath::new(folder.remote.clone(), String::new()) {
                if ui.link(&folder.remote).clicked() && !busy && self.prompt.is_none() {
                    location = Some(crumb.clone());
                }
                for component in folder.path.split('/').filter(|s| !s.is_empty()) {
                    if let Ok(child) = crumb.child(component) {
                        crumb = child;
                        ui.label("/");
                        if ui.link(component).clicked() && !busy && self.prompt.is_none() {
                            location = Some(crumb.clone());
                        }
                    }
                }
            }
        });
        if let Some(at) = location {
            self.go(at, rt, &ctx);
            return;
        }
        let filter =
            ui.add(egui::TextEdit::singleline(&mut self.search).hint_text(t("Filter files")));
        self.dirty |= filter.changed();
        let mut picked_action = None;
        let selected = self.selection.ids().len();
        let path = self
            .client
            .as_ref()
            .map(|client| client.config_path().to_owned());
        ui.add_enabled_ui(!busy && self.prompt.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                picked_action = file_commands(ui, selected);
                if ui.button(t("New folder")).clicked() {
                    self.prompt = Some(Prompt::Mkdir(String::new()));
                }
                ui.menu_button(t("Upload"), |ui| {
                    let mut paths = None;
                    if ui.button(t("Choose files…")).clicked() {
                        paths = crate::winui::file_dialog(t("Choose files to upload")).pick_files();
                        ui.close();
                    }
                    if ui.button(t("Choose folders…")).clicked() {
                        paths =
                            crate::winui::file_dialog(t("Choose folders to upload")).pick_folders();
                        ui.close();
                    }
                    if let (Some(paths), Some(config)) = (paths, path.clone()) {
                        actions.push(Action::Upload {
                            config,
                            folder: folder.clone(),
                            paths,
                        });
                    }
                });
            })
        });
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if self.listing.is_some() || busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if busy {
                    t("Working…")
                } else {
                    t("Loading files…")
                });
                if busy && ui.button(t("Cancel")).clicked() {
                    self.work = None;
                }
            });
        }
        self.confirm(ui, rt, &ctx, &folder);
        ui.separator();
        ui.horizontal(|ui| {
            for (column, label) in [t("Name"), t("Size"), t("Modified"), t("Type")]
                .into_iter()
                .enumerate()
            {
                let label = if column == self.sort.0 {
                    format!("{label} {}", if self.sort.1 { "↑" } else { "↓" })
                } else {
                    label.to_owned()
                };
                if ui.button(label).clicked() {
                    self.sort = (
                        column,
                        if self.sort.0 == column {
                            !self.sort.1
                        } else {
                            true
                        },
                    );
                    self.dirty = true;
                }
            }
            if ui.button(t("Select all")).clicked() {
                self.selection.apply(Pick::All, &self.visible);
            }
        });
        if self.dirty {
            self.sort_rows();
        }
        if self.visible.is_empty() && self.listing.is_none() && self.error.is_none() {
            ui.label(if self.search.is_empty() {
                t("This folder is empty")
            } else {
                t("No matching files")
            });
        }
        let file_area = ui.available_rect_before_wrap();
        if !filter.has_focus()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::A))
        {
            self.selection.apply(Pick::All, &self.visible);
        }
        let mut open = None;
        egui::ScrollArea::vertical()
            .id_salt("cloud-files")
            .auto_shrink([false, false])
            .show_rows(ui, 23.0, self.visible.len(), |ui, range| {
                for index in range {
                    let id = self.visible[index];
                    let entry = &self.entries[id as usize];
                    let (name, size, time) = (&entry.name, entry.size, &entry.mod_time);
                    ui.push_id(id, |ui| {
                        let response = ui
                            .horizontal(|ui| {
                                let kind = if entry.is_dir {
                                    t("Folder")
                                } else {
                                    &entry.mime_type
                                };
                                let icon = if entry.is_dir {
                                    "📁"
                                } else if entry.mime_type.starts_with("image/") {
                                    "▧"
                                } else if entry.mime_type.starts_with("audio/")
                                    || entry.mime_type.starts_with("video/")
                                {
                                    "♫"
                                } else {
                                    "▤"
                                };
                                let name = format!("{icon}  {name}");
                                let width = (ui.available_width() * 0.49).max(90.0);
                                let button =
                                    egui::Button::selectable(self.selection.contains(id), name);
                                let row = ui
                                    .add_sized([width, 21.0], button)
                                    .on_hover_text(&entry.name);
                                ui.add_sized(
                                    [70.0, 21.0],
                                    egui::Label::new(if size < 0 {
                                        String::new()
                                    } else {
                                        crate::model::size(size as u64)
                                    }),
                                );
                                ui.add_sized(
                                    [135.0, 21.0],
                                    egui::Label::new(time.split('.').next().unwrap_or(time))
                                        .truncate(),
                                );
                                ui.add(egui::Label::new(kind).truncate());
                                row
                            })
                            .inner;
                        if response.clicked() {
                            let mods = ui.input(|i| i.modifiers);
                            let pick = if mods.shift {
                                Pick::Range {
                                    to: index,
                                    add: mods.command,
                                }
                            } else if mods.command {
                                Pick::Toggle(index)
                            } else {
                                Pick::Only(index)
                            };
                            self.selection.apply(pick, &self.visible);
                        }
                        if response.double_clicked()
                            && entry.is_dir
                            && !busy
                            && self.prompt.is_none()
                        {
                            open = folder.child(&entry.path).ok();
                        }
                        if response.secondary_clicked() && !self.selection.contains(id) {
                            self.selection.apply(Pick::Only(index), &self.visible);
                        }
                        response.context_menu(|ui| {
                            if !busy
                                && let Some(action) = file_commands(ui, self.selection.ids().len())
                            {
                                picked_action = Some(action);
                                ui.close();
                            }
                        });
                    });
                }
            });
        if let Some(at) = open {
            self.go(at, rt, &ctx);
        }
        if let Some(action) = picked_action {
            self.file_action(action, folder.clone(), rt, &ctx);
        }

        let mut dropped: Vec<PathBuf> = self
            .drops
            .poll(&ctx, t(TITLE))
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let platform_drop = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_owned())
                .collect::<Vec<_>>()
        });
        dropped.extend(platform_drop);
        dropped.retain(|path| path.is_absolute());
        dropped.sort();
        dropped.dedup();
        if !busy
            && self.prompt.is_none()
            && let Some(config) = path
        {
            if !dropped.is_empty()
                && ui.input(|i| i.pointer.hover_pos().is_none_or(|p| file_area.contains(p)))
            {
                actions.push(Action::Upload {
                    config,
                    folder,
                    paths: dropped,
                });
            }
            if self.drops.over() || ui.input(|i| !i.raw.hovered_files.is_empty()) {
                ui.painter().rect_stroke(
                    file_area,
                    4.0,
                    egui::Stroke::new(3.0, ui.visuals().selection.stroke.color),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }

    fn sort_rows(&mut self) {
        self.dirty = false;
        let needle = self.search.to_lowercase();
        self.visible = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                row.name
                    .to_lowercase()
                    .contains(&needle)
                    .then_some(i as u64)
            })
            .collect();
        self.visible.sort_by(|a, b| {
            let (a, b) = (&self.entries[*a as usize], &self.entries[*b as usize]);
            let valued = match self.sort.0 {
                1 => a.size.cmp(&b.size),
                2 => a.mod_time.cmp(&b.mod_time),
                3 => a.mime_type.cmp(&b.mime_type),
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            }
            .then_with(|| a.name.cmp(&b.name));
            b.is_dir.cmp(&a.is_dir).then(if self.sort.1 {
                valued
            } else {
                valued.reverse()
            })
        });
        self.selection.retain(&self.visible);
    }

    fn file_action(&mut self, action: FileAction, folder: RemotePath, rt: &Handle, ctx: &Context) {
        let selected: Vec<_> = self
            .selection
            .ids()
            .iter()
            .filter_map(|id| self.entries.get(*id as usize).cloned())
            .collect();
        let (Some(client), Some(entry)) = (self.client.clone(), selected.first().cloned()) else {
            return;
        };
        let Ok(at) = folder.child(&entry.path) else {
            self.error = Some(Error::InvalidPath.to_string());
            return;
        };
        self.error = None;
        match action {
            FileAction::Download => {
                if let Some(root) =
                    crate::winui::file_dialog(t("Choose a download folder")).pick_folder()
                {
                    let config = client.config_path().to_owned();
                    self.work = Some(Task::run(rt, ctx, move |cancel| async move {
                        let files =
                            transfer::expand(client, folder, selected, root.clone(), cancel)
                                .await?;
                        Ok(Work::Downloads(config, root, files))
                    }));
                }
            }
            FileAction::Rename => {
                self.prompt = Some(Prompt::Rename(entry.clone(), entry.name));
            }
            FileAction::Delete => {
                self.prompt = Some(Prompt::Delete(selected));
            }
            FileAction::Properties if entry.is_dir => {
                self.work = Some(Task::run(rt, ctx, move |cancel| async move {
                    let mut entry = entry;
                    let size = client.size(at, cancel).await?;
                    entry.size = size
                        .get("bytes")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(-1);
                    Ok(Work::Properties(entry))
                }));
            }
            FileAction::Properties => {
                self.prompt = Some(Prompt::Properties(entry));
            }
            FileAction::CopyLink => {
                self.work = Some(Task::run(rt, ctx, move |cancel| async move {
                    Ok(Work::Link(client.public_link(at, cancel).await?))
                }));
            }
        }
    }

    fn confirm(&mut self, ui: &mut Ui, rt: &Handle, ctx: &Context, folder: &RemotePath) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        let mut yes = false;
        let mut close = false;
        ui.group(|ui| {
            match prompt {
                Prompt::Mkdir(name) => {
                    ui.label(t("New folder name"));
                    ui.text_edit_singleline(name);
                    yes = ui.button(t("Create folder")).clicked();
                }
                Prompt::Rename(entry, name) => {
                    ui.label(&entry.name);
                    ui.text_edit_singleline(name);
                    yes = ui.button(t("Rename")).clicked();
                }
                Prompt::Delete(entries) => {
                    ui.label(t(
                        "Permanently delete the selected files and folders from this remote?",
                    ));
                    ui.label(
                        entries
                            .iter()
                            .map(|entry| entry.name.as_str())
                            .take(5)
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                    yes = ui.button(t("Delete permanently")).clicked();
                }
                Prompt::Properties(entry) => {
                    ui.strong(&entry.name);
                    if let Ok(size) = u64::try_from(entry.size) {
                        ui.label(crate::model::size(size));
                    }
                    ui.label(&entry.mod_time);
                    ui.label(&entry.mime_type);
                }
            }
            close = ui.button(t("Close")).clicked();
        });
        if close {
            self.prompt = None;
        }
        if yes && let (Some(client), Some(prompt)) = (self.client.clone(), self.prompt.take()) {
            let folder = folder.clone();
            self.work = Some(Task::run(rt, ctx, move |cancel| async move {
                let path = |name: &str| {
                    if name.contains('/') {
                        return Err(Error::InvalidPath);
                    }
                    folder.child(name)
                };
                match prompt {
                    Prompt::Mkdir(name) => client.mkdir(path(&name)?, cancel).await?,
                    Prompt::Rename(entry, name) => {
                        client
                            .move_to(folder.child(&entry.path)?, path(&name)?, cancel)
                            .await?;
                    }
                    Prompt::Delete(entries) => {
                        for entry in entries {
                            client
                                .remove(
                                    folder.child(&entry.path)?,
                                    entry.is_dir,
                                    cancel.child_token(),
                                )
                                .await?;
                        }
                    }
                    Prompt::Properties(_) => {}
                }
                Ok(Work::Refresh)
            }));
        }
    }
}

fn file_commands(ui: &mut Ui, count: usize) -> Option<FileAction> {
    [
        (t("Download"), FileAction::Download, count > 0),
        (t("Rename"), FileAction::Rename, count == 1),
        (t("Delete"), FileAction::Delete, count > 0),
        (t("Copy public link"), FileAction::CopyLink, count == 1),
        (t("Properties"), FileAction::Properties, count == 1),
    ]
    .into_iter()
    .find_map(|(label, action, enabled)| {
        ui.add_enabled(enabled, egui::Button::new(label))
            .clicked()
            .then_some(action)
    })
}

fn viewport() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("cloud-browser")
}

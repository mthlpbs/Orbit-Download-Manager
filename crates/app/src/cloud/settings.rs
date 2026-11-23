use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use egui::{Context, Ui};
use odm_tools::rclone::{
    self, Binary, Client, ConfigSession, ConfigStep, Error, Provider, ProviderOption, Remote,
    Source,
};
use tokio::runtime::Handle;

use super::{Mode, Preferences, Task};
use crate::i18n::t;

type Fields = BTreeMap<String, String>;

enum ResultKind {
    Connected(Binary, Client, Vec<Remote>),
    Providers(Vec<Provider>),
    Fields(Fields),
    Step(Arc<ConfigSession>, ConfigStep),
    Report(String),
    Reload,
    Renamed(String, String),
}

#[derive(Default)]
pub struct SettingsPane {
    loaded: Option<Preferences>,
    binary: Option<Binary>,
    client: Option<Client>,
    remotes: Vec<Remote>,
    providers: Vec<Provider>,
    editor: Option<Editor>,
    prompt: Option<RemotePrompt>,
    task: Option<Task<ResultKind>>,
    installing: Option<Arc<rclone::InstallProgress>>,
    notice: Option<(bool, String)>,
    config_input: String,
    pub(crate) changed: bool,
    pub(crate) renamed: Vec<(PathBuf, String, String)>,
}

#[derive(Default)]
struct Editor {
    name: String,
    filter: String,
    provider: Option<Provider>,
    fields: Fields,
    edit: bool,
    step: Option<(Arc<ConfigSession>, ConfigStep)>,
    answer: String,
}

enum RemotePrompt {
    Rename { old: String, new: String },
    Delete(String),
}

impl SettingsPane {
    pub fn show(&mut self, ui: &mut Ui, prefs: &mut Preferences, rt: &Handle) {
        let ctx = ui.ctx().clone();
        if self.loaded.as_ref() != Some(prefs) {
            self.config_input = prefs
                .config
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            self.reload(prefs, rt, &ctx);
        }
        if let Some(result) = Task::poll(&mut self.task, &ctx) {
            self.installing = None;
            match result {
                Ok(ResultKind::Connected(binary, client, remotes)) => {
                    self.binary = Some(binary);
                    self.client = Some(client);
                    self.remotes = remotes;
                }
                Ok(ResultKind::Providers(providers)) => self.providers = providers,
                Ok(ResultKind::Fields(fields)) => {
                    if let Some(editor) = &mut self.editor {
                        editor.fields = fields;
                    }
                }
                Ok(ResultKind::Step(session, step)) => {
                    if let Some(editor) = &mut self.editor {
                        if step.has_error() {
                            self.notice = Some((true, t("rclone rejected the answer").into()));
                        }
                        editor.answer.clear();
                        editor.step = Some((session, step));
                    }
                }
                Ok(ResultKind::Report(message)) => self.notice = Some((false, message)),
                Ok(ResultKind::Renamed(old, new)) => {
                    self.changed = true;
                    if let Some(client) = &self.client {
                        self.renamed
                            .push((client.config_path().to_owned(), old, new));
                    }
                    self.reload(prefs, rt, &ctx);
                }
                Ok(ResultKind::Reload) => {
                    self.changed = true;
                    self.editor = None;
                    self.reload(prefs, rt, &ctx);
                }
                Err(error) => self.notice = Some((true, error.to_string())),
            }
        }
        egui::ScrollArea::vertical()
            .id_salt("cloud-settings")
            .show(ui, |ui| {
                ui.heading(t("Cloud storage"));
                if let Some((error, message)) = &self.notice {
                    if *error {
                        ui.colored_label(ui.visuals().error_fg_color, message);
                    } else {
                        ui.label(message);
                    }
                }
                let busy = self.task.is_some();
                let edit_open = self.editor.is_some() || self.prompt.is_some();
                ui.add_enabled_ui(!busy && !edit_open, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .radio_value(&mut prefs.mode, Mode::Auto, t("Auto-detect"))
                            .changed()
                        {
                            self.reload(prefs, rt, &ctx);
                        }
                        if ui
                            .radio_value(&mut prefs.mode, Mode::Choose, t("Choose path"))
                            .changed()
                            && prefs.executable.is_none()
                        {
                            if let Some(path) =
                                crate::winui::file_dialog(t("Choose rclone executable")).pick_file()
                            {
                                prefs.executable = Some(path);
                            } else {
                                prefs.mode = Mode::Auto;
                            }
                            self.reload(prefs, rt, &ctx);
                        }
                        if ui
                            .add_enabled(
                                rclone::can_install(),
                                egui::RadioButton::new(
                                    prefs.mode == Mode::Managed,
                                    t("Download automatically"),
                                ),
                            )
                            .clicked()
                        {
                            prefs.mode = Mode::Managed;
                            self.install(prefs.clone(), rt, &ctx);
                        }
                    });
                    if prefs.mode == Mode::Choose {
                        ui.horizontal_wrapped(|ui| {
                            if let Some(path) = &prefs.executable {
                                ui.label(path.display().to_string());
                            }
                            if ui.button(t("Browse…")).clicked()
                                && let Some(path) =
                                    crate::winui::file_dialog(t("Choose rclone executable"))
                                        .pick_file()
                            {
                                prefs.executable = Some(path);
                                self.reload(prefs, rt, &ctx);
                            }
                        });
                    }
                    if let Some(binary) = &self.binary {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(
                                if prefs.mode == Mode::Choose && binary.source != Source::Chosen {
                                    t("Using a detected copy")
                                } else {
                                    t("Ready")
                                },
                            );
                            ui.label(&binary.version);
                            ui.label(binary.path.display().to_string());
                        });
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(t("Re-detect")).clicked() {
                            self.reload(prefs, rt, &ctx);
                        }
                        if ui.button(t("Check for updates")).clicked() {
                            let current = self.binary.as_ref().map(|b| b.version.clone());
                            let net = crate::settings::own_net();
                            self.task = Some(Task::run(rt, &ctx, move |cancel| async move {
                                let latest = rclone::latest_version(&net, &cancel).await?;
                                let label = if current.as_deref() == Some(&latest) {
                                    t("Up to date")
                                } else {
                                    t("Latest rclone release")
                                };
                                Ok(ResultKind::Report(format!("{label} {latest}")))
                            }));
                        }
                        if prefs.mode == Mode::Managed
                            && ui.button(t("Install or update rclone")).clicked()
                        {
                            self.install(prefs.clone(), rt, &ctx);
                        }
                    });
                    ui.separator();
                    ui.label(t("rclone configuration file"));
                    if let Some(client) = &self.client {
                        ui.label(client.config_path().display().to_string());
                    }
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.config_input)
                                .hint_text(t("Default rclone configuration")),
                        );
                        if ui.button(t("Apply path")).clicked() {
                            let path = PathBuf::from(self.config_input.trim());
                            if path.is_absolute() && path.file_name().is_some() && !path.is_dir() {
                                prefs.config = Some(path);
                                self.reload(prefs, rt, &ctx);
                            } else {
                                self.notice = Some((true, Error::ConfigPath.to_string()));
                            }
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(t("Browse…")).clicked()
                            && let Some(path) =
                                crate::winui::file_dialog(t("Choose rclone configuration file"))
                                    .pick_file()
                        {
                            self.config_input = path.display().to_string();
                            prefs.config = Some(path);
                            self.reload(prefs, rt, &ctx);
                        }
                        if ui.button(t("Open folder")).clicked()
                            && let Some(dir) =
                                self.client.as_ref().and_then(|c| c.config_path().parent())
                            && open::that_detached(dir).is_err()
                        {
                            self.notice = Some((
                                true,
                                t("The configuration folder could not be opened").into(),
                            ));
                        }
                        if ui.button(t("Reset to default")).clicked() {
                            prefs.config = None;
                            self.config_input.clear();
                            self.reload(prefs, rt, &ctx);
                        }
                    });
                    ui.separator();
                    if let Some(client) = self.client.clone() {
                        if ui.button(t("Add new cloud")).clicked() {
                            self.editor = Some(Editor::default());
                            self.load_providers(client.clone(), rt, &ctx);
                        }
                        for remote in self.remotes.clone() {
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(&remote.name);
                                ui.label(
                                    remote
                                        .provider
                                        .as_deref()
                                        .unwrap_or(t("Environment remote")),
                                );
                                if ui.button(t("Test connection")).clicked() {
                                    let client = client.clone();
                                    let name = remote.name.clone();
                                    self.task =
                                        Some(Task::run(rt, &ctx, move |cancel| async move {
                                            client.test_connection(name, cancel).await?;
                                            Ok(ResultKind::Report(
                                                t("Connection successful").into(),
                                            ))
                                        }));
                                }
                                if remote.provider.is_some() {
                                    if ui.button(t("Rename")).clicked() {
                                        self.prompt = Some(RemotePrompt::Rename {
                                            old: remote.name.clone(),
                                            new: remote.name.clone(),
                                        });
                                    }
                                    if ui.button(t("Delete")).clicked() {
                                        self.prompt =
                                            Some(RemotePrompt::Delete(remote.name.clone()));
                                    }
                                    if ui.button(t("Edit")).clicked() {
                                        self.editor = Some(Editor {
                                            name: remote.name.clone(),
                                            edit: true,
                                            ..Editor::default()
                                        });
                                        self.load_providers(client.clone(), rt, &ctx);
                                    }
                                }
                            });
                        }
                    }
                });
                if busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(if self.installing.is_some() {
                            t("Downloading rclone…")
                        } else if self.editor.is_some() {
                            t("Waiting for rclone or browser authorization…")
                        } else {
                            t("Working…")
                        });
                        if ui.button(t("Cancel")).clicked() {
                            self.task = None;
                            self.installing = None;
                            self.editor = None;
                        }
                    });
                    if let Some(progress) = &self.installing {
                        let (done, total) = progress.snapshot();
                        if let Some(total) = total {
                            ui.add(
                                egui::ProgressBar::new((done as f64 / total as f64) as f32)
                                    .show_percentage(),
                            );
                        }
                    }
                } else {
                    self.remote_prompt(ui, rt, &ctx);
                    self.editor(ui, rt, &ctx);
                }
            });
    }

    fn reload(&mut self, prefs: &Preferences, rt: &Handle, ctx: &Context) {
        self.loaded = Some(prefs.clone());
        self.client = None;
        self.binary = None;
        self.remotes.clear();
        self.providers.clear();
        self.notice = None;
        let prefs = prefs.clone();
        self.task = Some(Task::run(rt, ctx, move |cancel| connect(prefs, cancel)));
    }

    fn install(&mut self, prefs: Preferences, rt: &Handle, ctx: &Context) {
        self.loaded = Some(prefs.clone());
        let net = crate::settings::own_net();
        let progress = Arc::new(rclone::InstallProgress::default());
        self.installing = Some(progress.clone());
        self.task = Some(Task::run(rt, ctx, move |cancel| async move {
            let tools = odm_tools::tools_dir().ok_or(Error::Missing)?;
            rclone::install_latest(&tools, &net, &progress, cancel.child_token()).await?;
            connect(prefs, cancel).await
        }));
    }

    fn load_providers(&mut self, client: Client, rt: &Handle, ctx: &Context) {
        if self.providers.is_empty() {
            self.task = Some(Task::run(rt, ctx, move |cancel| async move {
                Ok(ResultKind::Providers(client.providers(cancel).await?))
            }));
        }
    }

    fn remote_prompt(&mut self, ui: &mut Ui, rt: &Handle, ctx: &Context) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        let mut confirm = false;
        let mut cancel = false;
        ui.group(|ui| {
            match prompt {
                RemotePrompt::Rename { old, new } => {
                    ui.label(t("Rename cloud remote"));
                    ui.label(old.as_str());
                    ui.text_edit_singleline(new);
                    confirm = ui.button(t("Rename")).clicked();
                }
                RemotePrompt::Delete(remote) => {
                    ui.label(t("Remove this remote from the rclone configuration?"));
                    ui.strong(remote.as_str());
                    confirm = ui.button(t("Delete remote")).clicked();
                }
            }
            cancel = ui.button(t("Cancel")).clicked();
        });
        if cancel {
            self.prompt = None;
        }
        if confirm && let (Some(prompt), Some(client)) = (self.prompt.take(), self.client.clone()) {
            self.task = Some(Task::run(rt, ctx, move |cancel| async move {
                match prompt {
                    RemotePrompt::Rename { old, new } => {
                        client
                            .rename_remote(old.clone(), new.clone(), cancel)
                            .await?;
                        Ok(ResultKind::Renamed(old, new))
                    }
                    RemotePrompt::Delete(name) => {
                        client.delete_remote(name, cancel).await?;
                        Ok(ResultKind::Reload)
                    }
                }
            }));
        }
    }

    fn editor(&mut self, ui: &mut Ui, rt: &Handle, ctx: &Context) {
        let (Some(editor), Some(client)) = (self.editor.as_mut(), self.client.clone()) else {
            return;
        };
        if editor.edit && editor.provider.is_none() {
            let provider = self
                .remotes
                .iter()
                .find(|r| r.name == editor.name)
                .and_then(|r| r.provider.as_ref());
            if let Some(provider) = self
                .providers
                .iter()
                .find(|p| Some(&p.name) == provider)
                .cloned()
            {
                editor.provider = Some(provider.clone());
                let name = editor.name.clone();
                self.task = Some(Task::run(rt, ctx, move |cancel| async move {
                    Ok(ResultKind::Fields(
                        client.editable_fields(name, provider, cancel).await?,
                    ))
                }));
                return;
            }
        }

        let mut next = false;
        let mut cancelled = false;
        ui.group(|ui| {
            if editor.step.is_some() {
                let Some((_, step)) = &editor.step else {
                    return;
                };
                if let Some(option) = &step.option {
                    show_field(ui, option, &mut editor.answer);
                    next = ui.button(t("Continue")).clicked();
                } else {
                    next = ui.button(t("Save remote")).clicked();
                }
            } else if let Some(provider) = &editor.provider {
                ui.strong(&provider.description);
                if !editor.edit {
                    ui.label(t("Remote name"));
                    ui.text_edit_singleline(&mut editor.name);
                }
                let show = |ui: &mut Ui, fields: &mut Fields, advanced| {
                    for option in provider
                        .options
                        .iter()
                        .filter(|option| option.hide & 2 == 0 && option.advanced == advanced)
                    {
                        show_field(ui, option, fields.entry(option.name.clone()).or_default());
                    }
                };
                show(ui, &mut editor.fields, false);
                ui.collapsing(t("Advanced"), |ui| show(ui, &mut editor.fields, true));
                let enabled = !editor.name.trim().is_empty()
                    && provider.options.iter().all(|option| {
                        !option.required
                            || option.hide & 2 != 0
                            || !is_empty_default(option)
                            || editor
                                .fields
                                .get(&option.name)
                                .is_some_and(|value| !value.is_empty())
                            || (editor.edit && option.secret())
                    });
                next = ui
                    .add_enabled(enabled, egui::Button::new(t("Continue")))
                    .clicked();
            } else {
                ui.label(t("Choose a cloud provider"));
                ui.add(
                    egui::TextEdit::singleline(&mut editor.filter).hint_text(t("Search providers")),
                );
                egui::ScrollArea::vertical()
                    .id_salt("cloud-providers")
                    .max_height(160.0)
                    .show(ui, |ui| {
                        let needle = editor.filter.to_lowercase();
                        for provider in &self.providers {
                            if (provider.name.contains(&needle)
                                || provider.description.to_lowercase().contains(&needle))
                                && ui.button(&provider.description).clicked()
                            {
                                editor.provider = Some(provider.clone());
                            }
                        }
                    });
            }
            cancelled = ui.button(t("Cancel")).clicked();
        });
        if cancelled {
            self.editor = None;
        } else if next {
            if let Some((session, step)) = &editor.step {
                let session = session.clone();
                if let Some(option) = &step.option {
                    let answer = if editor.answer.is_empty() {
                        default_value(option)
                    } else {
                        std::mem::take(&mut editor.answer)
                    };
                    let oauth = option.name == "config_is_local" && answer == "true";
                    let state = step.state.clone();
                    self.task = Some(Task::run(rt, ctx, move |cancel| async move {
                        let work = session.step(
                            Fields::new(),
                            Some((state, answer)),
                            cancel.child_token(),
                        );
                        tokio::pin!(work);
                        let step = if oauth {
                            loop {
                                tokio::select! {
                                    step = &mut work => break step?,
                                    _ = tokio::time::sleep(std::time::Duration::from_millis(350)) => {
                                        if let Ok(Some(address)) = session.oauth_url(cancel.child_token()).await {
                                            let _ = open::that_detached(address.as_str());
                                            break work.await?;
                                        }
                                    }
                                }
                            }
                        } else {
                            work.await?
                        };
                        Ok(ResultKind::Step(session.clone(), step))
                    }));
                } else {
                    self.task = Some(Task::run(rt, ctx, move |cancel| async move {
                        session.save(cancel).await?;
                        Ok(ResultKind::Reload)
                    }));
                }
            } else if let Some(provider) = &editor.provider {
                let name = editor.name.trim().to_owned();
                let kind = provider.name.clone();
                let editing = editor.edit;
                let fields: Fields = std::mem::take(&mut editor.fields)
                    .into_iter()
                    .filter(|(key, value)| {
                        !value.is_empty()
                            || (editing
                                && provider
                                    .options
                                    .iter()
                                    .any(|opt| &opt.name == key && !opt.secret()))
                    })
                    .collect();
                self.task = Some(Task::run(rt, ctx, move |cancel| async move {
                    let session =
                        Arc::new(client.begin_config(name, kind, editing, &cancel).await?);
                    let step = session.step(fields, None, cancel).await?;
                    Ok(ResultKind::Step(session, step))
                }));
            }
        }
    }
}

fn is_empty_default(option: &ProviderOption) -> bool {
    default_value(option).is_empty()
}

fn default_value(option: &ProviderOption) -> String {
    match &option.default {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(value) => value.clone(),
        value => value.to_string(),
    }
}

fn show_field(ui: &mut Ui, option: &ProviderOption, value: &mut String) {
    ui.label(&option.name).on_hover_text(&option.help);
    let default = default_value(option);
    if option.value_type == "bool" {
        let mut yes = if value.is_empty() {
            default == "true"
        } else {
            value == "true"
        };
        if ui.checkbox(&mut yes, t("Enabled")).changed() {
            *value = yes.to_string();
        }
    } else if !option.examples.is_empty() {
        egui::ComboBox::from_id_salt(&option.name)
            .selected_text(if value.is_empty() {
                default.as_str()
            } else {
                value.as_str()
            })
            .show_ui(ui, |ui| {
                for example in &option.examples {
                    ui.selectable_value(value, example.value.clone(), &example.value)
                        .on_hover_text(&example.help);
                }
            });
        if !option.exclusive {
            ui.add(egui::TextEdit::singleline(value).password(option.secret()));
        }
    } else {
        let hint = if option.secret() {
            String::new()
        } else {
            default
        };
        ui.add(
            egui::TextEdit::singleline(value)
                .hint_text(hint)
                .password(option.secret()),
        );
    }
}

async fn connect(
    prefs: Preferences,
    token: rclone::CancellationToken,
) -> Result<ResultKind, Error> {
    let (binary, client) = prefs.connect(token.child_token()).await?;
    let remotes = client.remotes(token).await?;
    Ok(ResultKind::Connected(binary, client, remotes))
}

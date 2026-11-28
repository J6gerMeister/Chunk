use eframe::egui;

use crate::ui::{
    self,
    content_toolbar::ContentToolbar,
    instance_creation, instance_details, instance_editor, instance_settings, instances,
    sidebar::{Page, Sidebar},
    toolbar::Toolbar,
};

pub struct ChunkApp {
    sidebar: Sidebar,
    instances: Vec<crate::instances::Instance>,
    selected_page: Page,
    toolbar: Toolbar,
    terminal_dock: ui::terminal_dock::TerminalDock,
    selected_instance: usize,
    editing_instance: Option<usize>,
    creation: Option<crate::instance_creation::CreationDraft>,
    editor_tab: instance_editor::EditorTab,
    content_toolbar: ContentToolbar,
    installed_content: Vec<Vec<crate::content::InstalledContent>>,
    content_list_state: Vec<ui::content_list::ContentListState>,
    files_state: Vec<ui::files_browser::FilesState>,
    worlds_state: Vec<ui::worlds::WorldsState>,
    logs_state: Vec<ui::logs::LogsState>,
    settings_open: bool,
    settings_state: instance_settings::SettingsState,
    installation_settings: Vec<crate::installation::InstallationSettings>,
    storage: Option<crate::storage::instances::InstanceStorage>,
    storage_error: Option<String>,
    dirty: bool,
    file_manager: crate::file_manager::FileManager,
    folder_error: Option<String>,
    duplication: Option<crate::storage::instances::DuplicateTask>,
    versions: crate::minecraft::versions::VersionCatalog,
    installations: crate::installation_manager::InstallationManager,
    java_manager: crate::java_manager::JavaManager,
    launches: crate::launch_manager::LaunchManager,
    launch_error: Option<String>,
    minecraft_logs: crate::minecraft_logs::MinecraftLogs,
    accounts: crate::accounts::AccountManager,
}

impl ChunkApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        ui::theme::apply(&cc.egui_ctx);
        let (storage, saved, storage_error) =
            match crate::storage::instances::InstanceStorage::discover() {
                Ok(mut storage) => match storage.load() {
                    Ok(saved) => {
                        let warning = storage.warning();
                        (Some(storage), saved, warning)
                    }
                    Err(error) => (None, Default::default(), Some(error)),
                },
                Err(error) => (None, Default::default(), Some(error)),
            };
        if let Some(error) = &storage_error {
            eprintln!("{error}");
        }
        let mut versions = crate::minecraft::versions::VersionCatalog::default();
        versions.request_load();
        let instances = saved.instances;
        let selected_instance = instances
            .iter()
            .position(|i| Some(&i.id) == saved.selected_instance_id.as_ref())
            .unwrap_or(0);
        let mut installations = crate::installation_manager::InstallationManager::new(
            storage.as_ref().map(|s| s.paths().clone()),
        );
        installations.sync_instances(&instances);
        let java_manager =
            crate::java_manager::JavaManager::new(storage.as_ref().map(|s| s.paths().clone()));
        let mut terminal_dock = ui::terminal_dock::TerminalDock::default();
        terminal_dock.log(
            crate::launcher_console::Level::Info,
            format!("Chunk initialized; loaded {} instances", instances.len()),
        );
        if let Some(error) = &storage_error {
            terminal_dock.log(crate::launcher_console::Level::Error, error.clone());
        }
        Self {
            accounts: crate::accounts::AccountManager::new(
                storage.as_ref().map(|s| s.paths().clone()),
            ),
            minecraft_logs: Default::default(),
            launches: crate::launch_manager::LaunchManager::new(
                storage.as_ref().map(|s| s.paths().clone()),
            ),
            launch_error: None,
            java_manager,
            installations,
            sidebar: Sidebar::new(&cc.egui_ctx),
            selected_page: Page::Instances,
            toolbar: Toolbar::default(),
            terminal_dock,
            selected_instance,
            editing_instance: None,
            creation: None,
            editor_tab: Default::default(),
            content_toolbar: Default::default(),
            installed_content: instances.iter().map(|_| Vec::new()).collect(),
            content_list_state: instances.iter().map(|_| Default::default()).collect(),
            files_state: instances.iter().map(|_| Default::default()).collect(),
            worlds_state: instances
                .iter()
                .map(|_| ui::worlds::WorldsState::empty())
                .collect(),
            logs_state: instances.iter().map(|_| Default::default()).collect(),
            settings_open: false,
            settings_state: Default::default(),
            installation_settings: instances
                .iter()
                .map(crate::installation::InstallationSettings::from_instance)
                .collect(),
            instances,
            storage,
            storage_error,
            dirty: false,
            file_manager: Default::default(),
            folder_error: None,
            duplication: None,
            versions,
        }
    }
    fn handle_settings_action(&mut self, index: usize, action: instance_settings::SettingsAction) {
        if matches!(
            action,
            instance_settings::SettingsAction::Delete
                | instance_settings::SettingsAction::Duplicate
        ) && self
            .instances
            .get(index)
            .is_some_and(|i| self.installations.is_active(&i.id) || self.launches.is_active(&i.id))
        {
            self.storage_error=Some("Stop this instance's process or installation and wait before deleting or duplicating it.".into());
            return;
        }
        match action {
            instance_settings::SettingsAction::Java(command) => self.handle_java_command(command),
            instance_settings::SettingsAction::Back => self.settings_open = false,
            instance_settings::SettingsAction::Duplicate => {
                if self.duplication.is_some() {
                    self.storage_error = Some(
                        "An instance is already being duplicated. Please wait for it to finish."
                            .into(),
                    );
                    return;
                }
                let result = match (&self.storage, self.instances.get(index)) {
                    (Some(storage), Some(source)) => storage.start_duplicate(source),
                    (None, _) => Err("Cannot duplicate instance: storage is unavailable".into()),
                    (_, None) => Err("Cannot duplicate instance: no instance is selected".into()),
                };
                match result {
                    Ok(task) => self.duplication = Some(task),
                    Err(error) => {
                        eprintln!("{error}");
                        self.storage_error = Some(error);
                    }
                }
            }
            instance_settings::SettingsAction::Delete => {
                if let Some(storage) = &mut self.storage {
                    if let Err(error) = storage.delete_instance(&self.instances[index].id) {
                        eprintln!("{error}");
                        self.storage_error = Some(error);
                        return;
                    }
                }
                self.instances.remove(index);
                self.installation_settings.remove(index);
                self.installed_content.remove(index);
                self.content_list_state.remove(index);
                self.files_state.remove(index);
                self.worlds_state.remove(index);
                self.logs_state.remove(index);
                self.selected_instance = self
                    .selected_instance
                    .min(self.instances.len().saturating_sub(1));
                self.editing_instance = None;
                self.settings_open = false;
                self.dirty = true;
            }
            instance_settings::SettingsAction::None => {}
        }
    }

    fn handle_java_command(&mut self, command: crate::java_manager::Command) {
        use crate::java_manager::Command;
        match command {
            Command::Refresh => self.java_manager.refresh(&self.instances),
            Command::Select { instance_id, path } => {
                match self
                    .java_manager
                    .select(&instance_id, &path, &mut self.instances)
                {
                    Ok(()) => self.dirty = true,
                    Err(error) => self.java_manager.operation_error = Some(error),
                }
            }
            Command::ProbePath(path) => self.java_manager.probe_path(path),
            Command::Install(major) => self.java_manager.install_runtime(major),
            Command::RetryInstall => {
                if let Some(major) = self.java_manager.install_major {
                    self.java_manager.install_runtime(major);
                }
            }
            Command::CancelInstall => self.java_manager.cancel_install(),
            Command::Remove(id) => {
                if self.save_instances() {
                    self.java_manager.remove(&id, &self.instances);
                } else {
                    self.java_manager.operation_error =
                        Some("Save instance settings successfully before removing Java".into());
                }
            }
            Command::RetryRequirements(version) => {
                self.java_manager.retry_requirements(&version);
                if !self.versions.has_releases() {
                    self.versions.request_load();
                }
            }
        }
    }

    fn poll_duplication(&mut self) {
        let result = match (&mut self.storage, &mut self.duplication) {
            (Some(storage), Some(task)) => storage.poll_duplicate(task),
            _ => None,
        };
        let Some(result) = result else {
            return;
        };
        self.duplication = None;
        match result {
            Ok(copy) => {
                self.installation_settings.push(
                    crate::installation::InstallationSettings::from_instance(&copy),
                );
                self.instances.push(copy);
                self.installed_content.push(Vec::new());
                self.content_list_state.push(Default::default());
                self.files_state.push(Default::default());
                self.worlds_state.push(ui::worlds::WorldsState::empty());
                self.logs_state.push(Default::default());
                self.selected_instance = self.instances.len() - 1;
                self.selected_page = Page::Instances;
                self.editing_instance = None;
                self.settings_open = false;
                self.dirty = true;
            }
            Err(error) => {
                eprintln!("{error}");
                self.storage_error = Some(error);
            }
        }
    }

    fn open_instance_folder(&mut self) {
        let selected = self
            .instances
            .get(self.selected_instance)
            .map(|instance| instance.id.clone());
        self.open_folder_for_instance(selected.as_deref());
    }
    fn open_folder_for_instance(&mut self, selected: Option<&str>) {
        let result = match (selected, &self.storage) {
            (None, _) => Err("Cannot open folder: no instance is selected".into()),
            (Some(id), Some(storage)) => self
                .file_manager
                .open_instance_folder(storage.paths(), Some(id)),
            (Some(_), None) => {
                Err("Cannot open folder: the application data directory is unavailable".into())
            }
        };
        self.folder_error = result.err();
        if let Some(error) = &self.folder_error {
            eprintln!("{error}");
        }
    }

    fn save_instances(&mut self) -> bool {
        let Some(storage) = &mut self.storage else {
            return false;
        };
        let selected = self
            .instances
            .get(self.selected_instance)
            .map(|i| i.id.as_str());
        match storage.save(&self.instances, selected) {
            Ok(()) => {
                self.storage_error = storage.warning();
                true
            }
            Err(error) => {
                eprintln!("{error}");
                self.storage_error = Some(error);
                false
            }
        }
    }
    fn handle_installation_command(&mut self, command: crate::installation_manager::Command) {
        use crate::installation_manager::Action;
        if command.action == Action::Cancel {
            self.installations.cancel(&command.key);
            return;
        }
        if self.launches.is_active(&command.key.instance_id) {
            self.launch_error =
                Some("Stop the instance and wait for it to exit before installing.".into());
            return;
        }
        let Some(instance) = self
            .instances
            .iter()
            .find(|i| {
                i.id == command.key.instance_id && i.minecraft.as_ref() == command.key.version_id
            })
            .cloned()
        else {
            return;
        };
        if self.installations.view(&instance).action() != Some(Action::Start) {
            return;
        }
        // The coordinator reads instance.json. Persist the current application model
        // through the existing storage mechanism before asking it to load that ID.
        if !self.save_instances() {
            self.installations.report_start_error(
                &command.key,
                self.storage_error
                    .clone()
                    .unwrap_or_else(|| "Cannot install: instance storage is unavailable".into()),
            );
            return;
        }
        if let Err(error) = self.installations.execute(command.clone(), &self.instances) {
            self.installations.report_start_error(&command.key, error);
        }
        self.terminal_dock.show_queue();
    }
    fn handle_primary_command(&mut self, command: ui::launch_controls::Command) {
        use ui::launch_controls::Command;
        match command {
            Command::Accounts => {
                self.selected_page = Page::Accounts;
                self.editing_instance = None;
                self.creation = None;
                self.settings_open = false;
            }
            Command::Installation(command) => self.handle_installation_command(command),
            Command::Launch(command) => {
                self.terminal_dock.log(
                    crate::launcher_console::Level::Info,
                    format!(
                        "{:?} requested for instance {}",
                        command.action, command.instance_id
                    ),
                );
                if command.action == crate::launch_manager::Action::Stop {
                    self.launch_error = self.launches.stop(&command.instance_id).err();
                    return;
                }
                let Some(instance) = self
                    .instances
                    .iter()
                    .find(|i| i.id == command.instance_id)
                    .cloned()
                else {
                    self.launch_error =
                        Some("Cannot launch: the instance no longer exists.".into());
                    return;
                };
                if self.launches.is_active(&instance.id) {
                    return;
                }
                // Preparation loads the canonical saved instance model by stable ID.
                if !self.save_instances() {
                    let error = self.storage_error.clone().unwrap_or_else(|| {
                        "Cannot launch: instance storage is unavailable.".into()
                    });
                    self.launches.report_error(&instance, error.clone());
                    self.launch_error = Some(error);
                    return;
                }
                let installation = self.installations.view(&instance);
                self.launch_error = self
                    .launches
                    .execute(command, &self.instances, &installation, &self.accounts)
                    .err();
            }
        }
    }
}

impl eframe::App for ChunkApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.installations.sync_instances(&self.instances);
        self.installations.poll();
        self.accounts.poll(ui.ctx());
        let mut account_command = None;
        self.launches.poll(&self.instances);
        for event in self.minecraft_logs.sync(self.launches.log_sources()) {
            self.terminal_dock
                .log(crate::launcher_console::Level::Info, event);
        }
        let mut installation_command = None;
        let mut primary_command = None;
        self.versions.poll();
        self.java_manager.sync_instances(&self.instances);
        self.java_manager.poll(&self.instances);
        if let Some(draft) = &mut self.creation {
            draft.refresh_versions(&self.versions);
        }
        let mut retry_versions = false;
        self.poll_duplication();
        for error in self.file_manager.poll_errors() {
            eprintln!("{error}");
            self.terminal_dock
                .log(crate::launcher_console::Level::Error, error.clone());
            self.folder_error = Some(error);
        }
        let previous_selection = self.selected_instance;
        let mut retry_save = false;
        if self.storage_error.is_some()
            || self.folder_error.is_some()
            || self.launch_error.is_some()
        {
            egui::Panel::top("storage_error").show(ui, |ui| {
                if let Some(error) = &self.storage_error {
                    ui.colored_label(ui::theme::ERROR, error);
                    if self.storage.is_some() {
                        retry_save = ui.button("Retry saving").clicked();
                    }
                }
                if let Some(error) = &self.folder_error {
                    ui.colored_label(ui::theme::ERROR, error);
                }
                if let Some(error) = &self.launch_error {
                    ui.colored_label(ui::theme::ERROR, error);
                }
            });
        }
        let mut logs_requested = false;
        let navigated = self.sidebar.show(
            ui,
            &mut self.selected_page,
            &mut self.editing_instance,
            &self.instances,
            self.creation.as_ref().map(|draft| draft.name.as_str()),
            &mut logs_requested,
            Some(&self.accounts),
            &mut account_command,
        );
        if logs_requested {
            self.minecraft_logs.state().request_open(
                self.instances
                    .get(self.selected_instance)
                    .map(|i| i.id.as_str()),
            );
        }
        if navigated {
            self.creation = None;
        }
        if self.editing_instance.is_none() && self.creation.is_none() {
            self.settings_open = false;
            if self.toolbar.show(ui, self.selected_page == Page::Instances) {
                let mut draft = crate::instance_creation::CreationDraft::default();
                draft.refresh_versions(&self.versions);
                self.creation = Some(draft);
            }
        }
        let show_dock = (self.editing_instance.is_none()
            && self.creation.is_none()
            && self.selected_page == Page::Instances)
            || self.installations.has_attempts();
        if show_dock {
            let entries = self.installations.queue(&self.instances);
            installation_command =
                if let Some(instance) = self.instances.get(self.selected_instance) {
                    self.terminal_dock
                        .show(ui, instance, &instance.java_settings, &entries)
                } else {
                    self.terminal_dock.show_empty(ui, &entries)
                };
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ui::theme::BACKGROUND))
            .show(ui, |ui| {
                if let Some(draft) = &mut self.creation {
                    match instance_creation::show(ui, draft, &self.versions, &mut retry_versions) {
                        instance_creation::CreationAction::None => {}
                        instance_creation::CreationAction::Cancel => {
                            self.creation = None;
                        }
                        instance_creation::CreationAction::Create => {
                            if let Some(draft) = self.creation.take() {
                                if let Some((mut instance, installation)) = draft.into_instance() {
                                    if let Some(storage) = &self.storage {
                                        storage.set_game_directory(&mut instance);
                                    }
                                    self.instances.push(instance);
                                    self.installation_settings.push(installation);
                                    self.installed_content.push(Vec::new());
                                    self.content_list_state.push(Default::default());
                                    self.files_state.push(Default::default());
                                    self.worlds_state.push(ui::worlds::WorldsState::empty());
                                    self.logs_state.push(Default::default());
                                    self.dirty = true;
                                    self.selected_instance = self.instances.len() - 1;
                                }
                            }
                        }
                    }
                } else if let Some(index) = self.editing_instance {
                    if self.settings_open {
                        let before = self.instances[index].clone();
                        let installation_before = self.installation_settings[index].clone();
                        let mut java = self.instances[index].java_settings.clone();
                        let installation_busy =
                            self.installations.is_active(&self.instances[index].id)
                                || self.launches.is_active(&self.instances[index].id);
                        let java_removal = self.java_manager.removal_reasons(&self.instances);
                        let action = instance_settings::show(
                            ui,
                            &mut self.instances[index],
                            &mut self.settings_state,
                            &mut self.installation_settings[index],
                            &mut java,
                            &self.versions,
                            &mut retry_versions,
                            installation_busy,
                            &self.java_manager,
                            &java_removal,
                        );
                        self.installation_settings[index]
                            .apply_changes(&installation_before, &mut self.instances[index]);
                        if java != before.java_settings {
                            self.instances[index].memory = format!("{} MB", java.memory_mb).into();
                            self.instances[index].java_settings = java;
                        }
                        self.dirty |= before != self.instances[index];
                        let action_requested =
                            !matches!(&action, instance_settings::SettingsAction::None);
                        self.handle_settings_action(index, action);
                        if action_requested {
                            ui.ctx().request_repaint();
                        }
                    } else {
                        match instance_editor::show(
                            ui,
                            &self.instances[index],
                            &mut self.editor_tab,
                            &mut self.content_toolbar,
                            &mut self.installed_content[index],
                            &mut self.content_list_state[index],
                            &mut self.files_state[index],
                            &mut self.worlds_state[index],
                            &mut self.logs_state[index],
                            &self.installations.view(&self.instances[index]),
                            &self.launches.view(
                                &self.instances[index],
                                &self.installations.view(&self.instances[index]),
                            ),
                        ) {
                            instance_editor::EditorAction::Primary(command) => {
                                primary_command = Some(command)
                            }
                            instance_editor::EditorAction::Close => {
                                self.editing_instance = None;
                                self.selected_page = Page::Instances;
                            }
                            instance_editor::EditorAction::Settings => {
                                self.settings_state = instance_settings::SettingsState::default();
                                self.settings_open = true;
                            }
                            instance_editor::EditorAction::Logs => {
                                self.minecraft_logs
                                    .state()
                                    .request_open(Some(&self.instances[index].id));
                            }
                            instance_editor::EditorAction::None => {}
                        }
                    }
                } else if self.selected_page == Page::Accounts {
                    if let Some(command) = ui::accounts::show(ui, &mut self.accounts) {
                        account_command = Some(command);
                    }
                } else if self.selected_page == Page::Instances {
                    if self.instances.is_empty() {
                        ui.label("No instances yet. Create an instance to get started.");
                        return;
                    }
                    let installation = self
                        .installations
                        .view(&self.instances[self.selected_instance]);
                    match instance_details::show(
                        ui,
                        &self.instances[self.selected_instance],
                        &installation,
                        &self
                            .launches
                            .view(&self.instances[self.selected_instance], &installation),
                        self.installations
                            .is_active(&self.instances[self.selected_instance].id)
                            || self
                                .launches
                                .is_active(&self.instances[self.selected_instance].id),
                    ) {
                        instance_details::DetailsAction::Primary(command) => {
                            primary_command = Some(command)
                        }
                        instance_details::DetailsAction::Edit => {
                            self.editing_instance = Some(self.selected_instance);
                            self.editor_tab = instance_editor::EditorTab::default();
                        }
                        instance_details::DetailsAction::OpenFolder => {
                            self.open_instance_folder();
                            ui.ctx().request_repaint();
                        }
                        instance_details::DetailsAction::Duplicate => self.handle_settings_action(
                            self.selected_instance,
                            instance_settings::SettingsAction::Duplicate,
                        ),
                        instance_details::DetailsAction::Delete => {
                            self.editing_instance = Some(self.selected_instance);
                            self.settings_open = true;
                            self.settings_state =
                                instance_settings::SettingsState::deletion_confirmation();
                        }
                        instance_details::DetailsAction::None => {}
                    }
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new().fill(ui::theme::BACKGROUND))
                        .show(ui, |ui| {
                            if let Some(action) = instances::show(
                                ui,
                                &mut self.selected_instance,
                                &self.instances,
                                &self.installations,
                                &self.launches,
                            ) {
                                match action {
                                    instances::InstanceAction::Primary(command) => {
                                        primary_command = Some(command)
                                    }
                                    instances::InstanceAction::Edit(index) => {
                                        self.editing_instance = Some(index);
                                        self.editor_tab = instance_editor::EditorTab::Content;
                                    }
                                    instances::InstanceAction::Logs(index) => {
                                        self.minecraft_logs
                                            .state()
                                            .request_open(Some(&self.instances[index].id));
                                    }
                                    instances::InstanceAction::OpenFolder(id) => {
                                        self.open_folder_for_instance(Some(&id));
                                        ui.ctx().request_repaint();
                                    }
                                }
                            }
                        });
                }
            });
        self.installations.sync_instances(&self.instances);
        if let Some(command) = account_command {
            self.accounts.execute(command);
            ui.ctx().request_repaint();
        }
        let changed = self.dirty || previous_selection != self.selected_instance;
        self.dirty = false;
        if changed || retry_save {
            self.save_instances();
        }
        if let Some(command) = primary_command {
            self.handle_primary_command(command);
            ui.ctx().request_repaint();
        }
        if let Some(command) = installation_command {
            self.handle_installation_command(command);
        }
        if retry_versions {
            self.versions.request_load();
        }
        if self.settings_open && self.settings_state.java_memory_visible() {
            if let Some(index) = self.editing_instance {
                let mut changed = self.java_manager.ensure_loaded(&self.instances);
                changed |= self
                    .java_manager
                    .ensure_requirements(&self.instances[index].minecraft, &self.versions);
                if changed {
                    ui.ctx().request_repaint();
                }
            }
        }
        if self.java_manager.is_pending()
            || self.accounts.is_pending()
            || self.launches.is_pending()
            || self.installations.is_pending()
            || self.file_manager.is_pending()
            || self.duplication.is_some()
            || self.versions.is_loading()
        {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        if let Err(error) = self.minecraft_logs.show(ui.ctx()) {
            self.terminal_dock
                .log(crate::launcher_console::Level::Error, error.clone());
            self.launch_error = Some(error);
        }
    }
}

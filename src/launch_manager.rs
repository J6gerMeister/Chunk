//! UI lifecycle adapter. Preparation tasks and the single process manager retain
//! ownership of all validation, execution, process states and output.
use crate::{
    accounts::{AccountIdentity, AccountManager, LaunchSession, LaunchSessionTask},
    installation_manager::InstallationView,
    instances::Instance,
    minecraft::{
        installer::InstallationState,
        launch::{self, LaunchConfiguration, LaunchOptions, LaunchTask},
        process::{ProcessManager, ProcessSnapshot, ProcessState},
    },
    storage::paths::LauncherPaths,
};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Launch,
    Stop,
}
#[derive(Clone, Debug)]
pub struct Command {
    pub instance_id: String,
    pub version_id: String,
    pub action: Action,
}
pub struct LaunchView {
    pub account: Option<AccountIdentity>,
    pub authenticating: Option<&'static str>,
    pub authentication_error: bool,
    pub instance_id: String,
    pub version_id: String,
    pub state: Option<ProcessState>,
    pub process: Option<ProcessSnapshot>,
    pub error: Option<String>,
    pub blocked: Option<String>,
    pub warnings: Vec<String>,
}
impl LaunchView {
    pub fn label(&self) -> &'static str {
        match self.state {
            None => "Not running",
            Some(ProcessState::Starting) => "Starting",
            Some(ProcessState::Running) => "Running",
            Some(ProcessState::Stopping) => "Stopping",
            Some(ProcessState::Exited) => "Exited",
            Some(ProcessState::Crashed) => "Crashed",
            Some(ProcessState::Failed) => "Failed",
        }
    }
    pub fn active(&self) -> bool {
        self.state.is_some_and(ProcessState::is_active)
    }
    pub fn action(&self) -> Option<Action> {
        match self.state {
            Some(ProcessState::Running) => Some(Action::Stop),
            Some(ProcessState::Starting | ProcessState::Stopping) => None,
            _ => self.blocked.is_none().then_some(Action::Launch),
        }
    }
    pub fn button_label(&self) -> &'static str {
        match self.state {
            Some(ProcessState::Starting) => "Starting…",
            Some(ProcessState::Running) => "Stop",
            Some(ProcessState::Stopping) => "Stopping…",
            Some(ProcessState::Crashed | ProcessState::Failed) => "Retry launch",
            _ => "Launch",
        }
    }
    pub fn command(&self) -> Option<Command> {
        self.action().map(|action| Command {
            instance_id: self.instance_id.clone(),
            version_id: self.version_id.clone(),
            action,
        })
    }
    pub fn last_result(&self) -> Option<String> {
        let p = self.process.as_ref()?;
        if p.state.is_active() {
            return None;
        }
        Some(format!(
            "{} · {}{}",
            match p.state {
                ProcessState::Exited => "Exited",
                ProcessState::Crashed => "Crashed",
                ProcessState::Failed => "Failed",
                _ => unreachable!(),
            },
            p.version_id,
            p.exit_code
                .map(|c| format!(" · code {c}"))
                .unwrap_or_default()
        ))
    }
}
trait Preparation: Send {
    fn poll(&mut self) -> Option<Result<LaunchConfiguration, String>>;
}
impl Preparation for LaunchTask {
    fn poll(&mut self) -> Option<Result<LaunchConfiguration, String>> {
        self.try_complete()
    }
}
trait Backend: Send + Sync {
    fn prepare(
        &self,
        paths: LauncherPaths,
        id: String,
        options: LaunchOptions,
    ) -> Result<Box<dyn Preparation>, String>;
}
struct Official;
impl Backend for Official {
    fn prepare(
        &self,
        paths: LauncherPaths,
        id: String,
        options: LaunchOptions,
    ) -> Result<Box<dyn Preparation>, String> {
        Ok(Box::new(launch::prepare_launch(paths, id, options)?))
    }
}
struct Attempt {
    authorization: Option<LaunchSessionTask>,
    session: Option<Arc<LaunchSession>>,
    account: Option<AccountIdentity>,
    authentication_error: bool,
    instance: Instance,
    preparation: Option<Box<dyn Preparation>>,
    error: Option<String>,
    warnings: Vec<String>,
}
pub struct LaunchManager {
    paths: Option<LauncherPaths>,
    backend: Arc<dyn Backend>,
    processes: ProcessManager,
    attempts: BTreeMap<String, Attempt>,
}
impl LaunchManager {
    pub fn log_sources(&self) -> Vec<crate::minecraft_logs::LogSource> {
        self.attempts
            .iter()
            .filter_map(|(id, attempt)| {
                self.processes
                    .handle(id)
                    .map(|handle| crate::minecraft_logs::LogSource {
                        instance_id: id.clone(),
                        name: attempt.instance.name.to_string(),
                        handle,
                    })
            })
            .collect()
    }
    pub fn new(paths: Option<LauncherPaths>) -> Self {
        Self {
            paths,
            backend: Arc::new(Official),
            processes: ProcessManager::default(),
            attempts: BTreeMap::new(),
        }
    }
    pub fn is_active(&self, id: &str) -> bool {
        self.attempts
            .get(id)
            .is_some_and(|a| a.preparation.is_some() || a.authorization.is_some())
            || self.processes.is_running(id)
    }
    pub fn is_pending(&self) -> bool {
        self.attempts.keys().any(|id| self.is_active(id))
    }
    pub fn view(&self, instance: &Instance, installation: &InstallationView) -> LaunchView {
        let attempt = self.attempts.get(&instance.id);
        let process = self.processes.handle(&instance.id).map(|h| h.snapshot());
        let error = attempt.and_then(|a| a.error.clone()).or_else(|| {
            if attempt.is_some_and(|a| a.preparation.is_some() || a.authorization.is_some()) {
                None
            } else {
                process.as_ref().and_then(|p| p.error.clone())
            }
        });
        let state = if attempt.is_some_and(|a| a.preparation.is_some() || a.authorization.is_some())
        {
            Some(ProcessState::Starting)
        } else if attempt.is_some_and(|a| a.error.is_some()) {
            Some(ProcessState::Failed)
        } else {
            process.as_ref().map(|p| p.state)
        };
        let blocked = if !instance.loader.eq_ignore_ascii_case("vanilla") {
            Some("Only Vanilla instances can be launched.".into())
        } else if self.paths.is_none() {
            Some("Instance storage is unavailable.".into())
        } else if let Some(reason) = &installation.blocked {
            Some(reason.clone())
        } else if installation.key.instance_id != instance.id
            || installation.key.version_id != instance.minecraft.as_ref()
        {
            Some("Installation status does not match this instance and version.".into())
        } else if installation.checking
            || installation.active
            || installation.progress.state != InstallationState::Completed
        {
            Some("Complete this instance's installation before launching.".into())
        } else {
            None
        };
        LaunchView {
            account: attempt
                .and_then(|a| a.account.clone())
                .or_else(|| process.as_ref().and_then(|p| p.account.clone())),
            authenticating: attempt.and_then(|a| a.authorization.as_ref().map(|task| task.stage())),
            authentication_error: attempt.is_some_and(|a| a.authentication_error)
                || process
                    .as_ref()
                    .and_then(|p| p.error.as_ref())
                    .is_some_and(|e| e.starts_with("Minecraft authentication expired")),
            instance_id: instance.id.clone(),
            version_id: instance.minecraft.to_string(),
            state,
            process,
            error,
            blocked,
            warnings: attempt.map(|a| a.warnings.clone()).unwrap_or_default(),
        }
    }
    pub fn execute(
        &mut self,
        command: Command,
        instances: &[Instance],
        installation: &InstallationView,
        accounts: &AccountManager,
    ) -> Result<(), String> {
        // Stop targets the stable ID even if metadata was edited during this run.
        if command.action == Action::Stop {
            return self.stop(&command.instance_id);
        }
        if self.is_active(&command.instance_id) {
            return Err("This instance is already starting, running or stopping.".into());
        }
        let instance = instances
            .iter()
            .find(|i| i.id == command.instance_id && i.minecraft.as_ref() == command.version_id)
            .ok_or(
                "The instance is missing or its selected version changed. Select it and retry.",
            )?;
        if let Some(reason) = self.view(instance, installation).blocked {
            self.report_error(instance, reason.clone());
            return Err(reason);
        }
        let (account, authorization) = match accounts.authorize_launch() {
            Ok(value) => value,
            Err(error) => {
                self.report_error(instance, error.clone());
                self.attempts
                    .get_mut(&instance.id)
                    .unwrap()
                    .authentication_error = true;
                return Err(error);
            }
        };
        self.attempts.insert(
            instance.id.clone(),
            Attempt {
                authorization: Some(authorization),
                session: None,
                account: Some(account),
                authentication_error: false,
                instance: instance.clone(),
                preparation: None,
                error: None,
                warnings: vec![],
            },
        );
        Ok(())
    }
    pub fn report_error(&mut self, instance: &Instance, error: String) {
        // Never replace a live process/preparation with an unrelated UI failure.
        if self.is_active(&instance.id) {
            return;
        }
        self.attempts.insert(
            instance.id.clone(),
            Attempt {
                authorization: None,
                session: None,
                account: None,
                authentication_error: false,
                instance: instance.clone(),
                preparation: None,
                error: Some(error),
                warnings: vec![],
            },
        );
    }
    pub fn stop(&self, id: &str) -> Result<(), String> {
        let handle = self
            .processes
            .handle(id)
            .ok_or("No running process exists for this instance")?;
        if handle.snapshot().state != ProcessState::Running {
            return Err("This instance is already stopping or is not running.".into());
        }
        handle.stop()
    }
    pub fn poll(&mut self, instances: &[Instance]) {
        for (id, attempt) in &mut self.attempts {
            if let Some(result) = attempt
                .authorization
                .as_mut()
                .and_then(|task| task.try_complete())
            {
                attempt.authorization = None;
                match result {
                    Ok(session) => {
                        attempt.account = Some(session.identity.clone());
                        match session.options().and_then(|options| {
                            self.backend.prepare(
                                self.paths
                                    .clone()
                                    .ok_or("Instance storage is unavailable")?,
                                id.clone(),
                                options,
                            )
                        }) {
                            Ok(task) => {
                                attempt.preparation = Some(task);
                                attempt.session = Some(session);
                            }
                            Err(error) => {
                                attempt.error = Some(session.redact(&error));
                                attempt.authentication_error = true;
                            }
                        }
                    }
                    Err(error) => {
                        attempt.error = Some(error);
                        attempt.authentication_error = true;
                    }
                }
            }
            let result = attempt.preparation.as_mut().and_then(|p| p.poll());
            let Some(result) = result else {
                continue;
            };
            attempt.preparation = None;
            let result=result.and_then(|configuration| {
                if !instances.iter().any(|i|i==&attempt.instance) {return Err("Instance settings changed or the instance was removed during launch preparation. Retry with the current settings.".into());}
                if configuration.instance_id!=*id || configuration.version_id!=attempt.instance.minecraft.as_ref() {
                    return Err("Launch preparation returned a different instance or version".into());
                }
                attempt.warnings=configuration.warnings.clone();
                let session=attempt.session.as_ref().ok_or("A verified Minecraft account is required. Open Accounts.")?;
                if !session.usable(){attempt.authentication_error=true;return Err("Minecraft authentication expired during launch preparation. Open Accounts and retry.".into());}
                session.start(&self.processes,configuration).map(|_|())
            });
            if let Err(error) = result {
                attempt.error = Some(
                    attempt
                        .session
                        .as_ref()
                        .map_or_else(|| error.clone(), |session| session.redact(&error)),
                );
            }
            attempt.session = None;
        }
    }
}

#[cfg(test)]
#[path = "tests/launch_manager.rs"]
mod tests;

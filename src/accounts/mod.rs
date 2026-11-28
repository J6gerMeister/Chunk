//! Account lifecycle owns one background operation at a time. UI models never
//! contain tokens; refresh credentials live only in the OS credential store.
mod auth;
mod launch;
mod storage;
use crate::storage::paths::LauncherPaths;
use eframe::egui;
pub(crate) use launch::{AccountIdentity, LaunchSession, LaunchSessionTask};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{SystemTime, UNIX_EPOCH},
};
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountRecord {
    pub id: String,
    pub username: String,
    pub skin_url: Option<String>,
    pub verified_at: u64,
    pub expires_at: u64,
    pub credential_key: String,
    pub client_id: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountBook {
    pub schema_version: u32,
    pub accounts: Vec<AccountRecord>,
    pub selected_account_id: Option<String>,
}
impl Default for AccountBook {
    fn default() -> Self {
        Self {
            schema_version: 1,
            accounts: vec![],
            selected_account_id: None,
        }
    }
}
// Deliberately not Debug. Only the refresh credential is persisted, as a binary
// OS secret; Minecraft access tokens stay in the service's in-memory sessions.
#[derive(Serialize, Deserialize)]
struct Credentials {
    profile_id: String,
    client_id: String,
    refresh_token: String,
}
struct Face {
    rgba: Vec<u8>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Loading,
    Microsoft,
    WaitingForBrowser,
    Xbox,
    Xsts,
    Minecraft,
    Ownership,
    Profile,
    Skin,
    Saving,
    Completed,
    Cancelled,
    Failed,
}
impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Loading => "Loading saved accounts",
            Self::Microsoft => "Contacting Microsoft",
            Self::WaitingForBrowser => "Waiting for Microsoft sign-in",
            Self::Xbox => "Signing in to Xbox Live",
            Self::Xsts => "Authorizing Xbox security",
            Self::Minecraft => "Signing in to Minecraft",
            Self::Ownership => "Checking Java Edition ownership",
            Self::Profile => "Loading Minecraft profile",
            Self::Skin => "Loading official skin",
            Self::Saving => "Saving account securely",
            Self::Completed => "Completed",
            Self::Cancelled => "Sign-in cancelled",
            Self::Failed => "Account operation failed",
        }
    }
}
#[derive(Clone)]
pub struct Progress {
    pub stage: Stage,
    pub device: Option<auth::DevicePrompt>,
}
#[derive(Clone, Debug)]
pub enum Command {
    SignIn,
    Refresh(String),
    Select(String),
    SignOut(String),
    Reload,
    Cancel,
}
fn validate_profile(id: &str, name: &str) -> Result<(), String> {
    if id.len() != 32
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || name.is_empty()
        || name.len() > 16
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("Minecraft profile has an invalid UUID or username".into());
    }
    Ok(())
}
fn check_cancel(phase: &AtomicU8) -> Result<(), String> {
    if phase.load(Ordering::Acquire) == 1 {
        Err("Account operation cancelled".into())
    } else {
        Ok(())
    }
}
fn commit(phase: &AtomicU8, state: &Mutex<Progress>) -> Result<(), String> {
    phase
        .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| "Account operation cancelled")?;
    state.lock().unwrap_or_else(|e| e.into_inner()).stage = Stage::Saving;
    Ok(())
}
struct ResultData {
    revision: u64,
    book: AccountBook,
    faces: BTreeMap<String, Face>,
    verified: Option<String>,
    missing: HashSet<String>,
    warnings: Vec<String>,
    reloaded: bool,
}
struct Service {
    paths: LauncherPaths,
    vault: Arc<dyn storage::Vault>,
    http: Arc<dyn auth::Transport>,
    client_id: Result<String, String>,
    shared: launch::Shared,
}
impl Service {
    fn run(
        &self,
        command: Command,
        progress: &Mutex<Progress>,
        phase: &AtomicU8,
    ) -> Result<ResultData, String> {
        let _operation = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        check_cancel(phase)?;
        let mut data = ResultData {
            revision: 0,
            book: storage::load(&self.paths)?,
            faces: BTreeMap::new(),
            verified: None,
            missing: HashSet::new(),
            warnings: vec![],
            reloaded: matches!(command, Command::Reload),
        };
        match command {
            Command::SignIn | Command::Refresh(_) => {
                if let Command::Refresh(id) = &command {
                    self.shared
                        .sessions
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(id);
                }
                let refresh = if let Command::Refresh(id) = &command {
                    let record = data
                        .book
                        .accounts
                        .iter()
                        .find(|a| &a.id == id)
                        .ok_or("Account no longer exists")?;
                    Some(storage::credential(self.vault.as_ref(), record)?)
                } else {
                    None
                };
                let client = if let Some(old) = &refresh {
                    old.client_id.clone()
                } else {
                    self.client_id.clone()?
                };
                let mut verified = auth::authenticate(
                    self.http.as_ref(),
                    &client,
                    refresh.as_ref(),
                    progress,
                    phase,
                )?;
                commit(phase, progress)?;
                data.book =
                    storage::commit_verified(&self.paths, self.vault.as_ref(), &mut verified)?;
                self.shared
                    .sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(
                        verified.record.id.clone(),
                        Arc::new(LaunchSession::from_verified(&verified)),
                    );
                data.verified = Some(verified.record.id.clone());
                data.warnings = verified.warnings;
                if let Some(face) = verified.face {
                    data.faces.insert(verified.record.id, face);
                }
            }
            Command::Select(id) => {
                if !data.book.accounts.iter().any(|a| a.id == id) {
                    return Err("Account no longer exists".into());
                }
                commit(phase, progress)?;
                data.book.selected_account_id = Some(id);
                storage::save(&self.paths, &data.book)?;
            }
            Command::SignOut(id) => {
                self.shared
                    .sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                commit(phase, progress)?;
                data.book = storage::remove(&self.paths, self.vault.as_ref(), &id)?;
            }
            Command::Reload => {
                for account in &data.book.accounts {
                    check_cancel(phase)?;
                    if storage::credential(self.vault.as_ref(), account).is_err() {
                        data.missing.insert(account.id.clone());
                    }
                }
                if !data.missing.is_empty() {
                    data.warnings.push("Some saved credentials are unavailable. Unlock the OS credential store and reload accounts, or sign in again.".into());
                }
            }
            Command::Cancel => return Err("Cancellation is not a worker command".into()),
        }
        data.revision = self.shared.revision.fetch_add(1, Ordering::AcqRel) + 1;
        Ok(data)
    }
}
struct Task {
    completed: Receiver<Result<ResultData, String>>,
    progress: Arc<Mutex<Progress>>,
    phase: Arc<AtomicU8>,
}
impl Drop for Task {
    fn drop(&mut self) {
        let _ = self
            .phase
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
    }
}
struct SkinTask {
    completed: Receiver<(String, String, Option<Face>)>,
    phase: Arc<AtomicU8>,
}
impl Drop for SkinTask {
    fn drop(&mut self) {
        self.phase.store(1, Ordering::Release);
    }
}
pub struct AccountManager {
    session_updates: Receiver<launch::Update>,
    session_sender: Sender<launch::Update>,
    applied_revision: u64,
    pub book: AccountBook,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub warnings: Vec<String>,
    pub confirm_sign_out: Option<String>,
    pub textures: BTreeMap<String, egui::TextureHandle>,
    service: Option<Arc<Service>>,
    task: Option<Task>,
    skin_task: Option<SkinTask>,
    verified: HashSet<String>,
    missing: HashSet<String>,
    last_stage: Stage,
    browser_opened: bool,
    pub client_configuration: Result<String, String>,
}
impl AccountManager {
    pub fn new(paths: Option<LauncherPaths>) -> Self {
        let (session_sender, session_updates) = mpsc::channel();
        let client_configuration = auth::client_id();
        let service = paths.map(|paths| {
            Arc::new(Service {
                paths,
                vault: Arc::new(storage::OsVault),
                http: Arc::new(auth::OfficialTransport),
                client_id: client_configuration.clone(),
                shared: Default::default(),
            })
        });
        let mut manager = Self {
            session_updates,
            session_sender,
            applied_revision: 0,
            book: AccountBook::default(),
            error: None,
            notice: None,
            warnings: vec![],
            confirm_sign_out: None,
            textures: BTreeMap::new(),
            service,
            task: None,
            skin_task: None,
            verified: HashSet::new(),
            missing: HashSet::new(),
            last_stage: Stage::Loading,
            browser_opened: false,
            client_configuration,
        };
        manager.execute(Command::Reload);
        manager
    }
    pub fn is_pending(&self) -> bool {
        self.task.is_some() || self.skin_task.is_some()
    }
    pub fn busy(&self) -> bool {
        self.task.is_some()
    }
    pub fn cancelling(&self) -> bool {
        self.task
            .as_ref()
            .is_some_and(|t| t.phase.load(Ordering::Acquire) == 1)
    }
    pub fn progress(&self) -> Progress {
        self.task
            .as_ref()
            .map(|t| t.progress.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .unwrap_or(Progress {
                stage: self.last_stage,
                device: None,
            })
    }
    pub fn selected(&self) -> Option<&AccountRecord> {
        self.book
            .selected_account_id
            .as_ref()
            .and_then(|id| self.book.accounts.iter().find(|a| &a.id == id))
    }
    pub fn status(&self, account: &AccountRecord) -> &'static str {
        if self.missing.contains(&account.id) {
            "Sign-in required · OS credential unavailable"
        } else if !self.verified.contains(&account.id) || account.expires_at <= now() + 60 {
            "Refresh needed"
        } else {
            "Authenticated"
        }
    }
    pub fn execute(&mut self, command: Command) {
        if matches!(command, Command::Cancel) {
            if let Some(task) = &self.task {
                if task
                    .phase
                    .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    self.notice = Some("Cancelling sign-in…".into());
                } else {
                    self.notice = Some("Finishing the secure account update…".into());
                }
            }
            return;
        }
        if self.task.is_some() {
            self.error = Some("An account operation is already in progress.".into());
            return;
        }
        if let Command::Refresh(id) | Command::SignOut(id) = &command {
            self.verified.remove(id);
        }
        let Some(service) = self.service.clone() else {
            self.error = Some("Account storage is unavailable.".into());
            return;
        };
        let progress = Arc::new(Mutex::new(Progress {
            stage: Stage::Loading,
            device: None,
        }));
        let phase = Arc::new(AtomicU8::new(0));
        let (sender, completed) = mpsc::channel();
        let p = progress.clone();
        let flag = phase.clone();
        self.error = None;
        self.notice = None;
        self.warnings.clear();
        self.browser_opened = false;
        match std::thread::Builder::new()
            .name("chunk-account".into())
            .spawn(move || {
                let result = service.run(command, &p, &flag);
                // Cancellation must never hide a successfully committed account.
                let result = if flag.load(Ordering::Acquire) == 1 {
                    Err("Account operation cancelled".into())
                } else {
                    result
                };
                let _ = sender.send(result);
            }) {
            Ok(_) => {
                self.task = Some(Task {
                    completed,
                    progress,
                    phase,
                })
            }
            Err(_) => {
                self.error = Some("Could not start the account worker".into());
                self.last_stage = Stage::Failed;
            }
        }
    }
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(update) = self.session_updates.try_recv() {
            match update {
                launch::Update::Verified(data) => self.apply_data(data, ctx),
                launch::Update::Failed(id) => {
                    self.verified.remove(&id);
                }
            }
        }
        if let Some(task) = &self.skin_task {
            loop {
                match task.completed.try_recv() {
                    Ok((id, url, Some(face)))
                        if self
                            .book
                            .accounts
                            .iter()
                            .any(|a| a.id == id && a.skin_url.as_deref() == Some(url.as_str())) =>
                    {
                        self.textures.insert(
                            id.clone(),
                            ctx.load_texture(
                                format!("account-skin-{id}"),
                                egui::ColorImage::from_rgba_unmultiplied([8, 8], &face.rgba),
                                egui::TextureOptions::NEAREST,
                            ),
                        );
                    }
                    Ok(_) => (),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.skin_task = None;
                        break;
                    }
                }
            }
        }
        let Some(task) = &self.task else {
            return;
        };
        let progress = task
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if progress.stage == Stage::WaitingForBrowser
            && !self.browser_opened
            && task.phase.load(Ordering::Acquire) == 0
        {
            if let Some(device) = progress.device {
                ctx.open_url(egui::OpenUrl::new_tab(device.verification_uri));
                self.browser_opened = true;
            }
        }
        let result = match task.completed.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("Account worker stopped unexpectedly".into()),
        };
        let cancelled = task.phase.load(Ordering::Acquire) == 1;
        self.task = None;
        match result {
            Ok(data) => self.apply_data(data, ctx),
            Err(error) if cancelled || error.contains("cancelled") => {
                self.error = None;
                self.last_stage = Stage::Cancelled;
                self.notice = Some("Sign-in cancelled. Existing accounts were preserved.".into());
            }
            Err(error) => {
                self.last_stage = Stage::Failed;
                self.error = Some(error);
            }
        }
    }
    fn apply_data(&mut self, data: ResultData, ctx: &egui::Context) {
        if data.revision < self.applied_revision {
            return;
        }
        self.applied_revision = data.revision;

        self.error = None;
        self.notice = None;
        self.textures.retain(|id, _| {
            data.book.accounts.iter().any(|a| {
                &a.id == id
                    && self
                        .book
                        .accounts
                        .iter()
                        .any(|old| old.id == a.id && old.skin_url == a.skin_url)
            })
        });
        self.book = data.book;
        if data.reloaded {
            self.missing = data.missing;
        }
        self.missing
            .retain(|id| self.book.accounts.iter().any(|a| &a.id == id));
        self.warnings = data.warnings;
        self.verified
            .retain(|id| self.book.accounts.iter().any(|a| &a.id == id));
        if let Some(id) = data.verified {
            self.missing.remove(&id);
            self.verified.insert(id);
            self.notice = Some("Microsoft, Xbox and Minecraft sign-in completed.".into());
        }
        self.textures
            .retain(|id, _| self.book.accounts.iter().any(|a| &a.id == id));
        for (id, face) in data.faces {
            let image = egui::ColorImage::from_rgba_unmultiplied([8, 8], &face.rgba);
            self.textures.insert(
                id.clone(),
                ctx.load_texture(
                    format!("account-skin-{id}"),
                    image,
                    egui::TextureOptions::NEAREST,
                ),
            );
        }
        self.last_stage = Stage::Completed;
        self.load_skins();
    }
    fn load_skins(&mut self) {
        let Some(service) = &self.service else {
            return;
        };
        if self.skin_task.is_some() {
            return;
        }
        let pending: Vec<_> = self
            .book
            .accounts
            .iter()
            .filter(|a| !self.textures.contains_key(&a.id))
            .filter_map(|a| a.skin_url.clone().map(|url| (a.id.clone(), url)))
            .collect();
        if pending.is_empty() {
            return;
        }
        let http = service.http.clone();
        let phase = Arc::new(AtomicU8::new(0));
        let flag = phase.clone();
        let (sender, completed) = mpsc::channel();
        if std::thread::Builder::new()
            .name("chunk-account-skins".into())
            .spawn(move || {
                for (id, url) in pending {
                    if check_cancel(&flag).is_err() {
                        break;
                    }
                    let face = auth::fetch_face(http.as_ref(), &url, &flag).ok();
                    if sender.send((id, url, face)).is_err() {
                        break;
                    }
                }
            })
            .is_ok()
        {
            self.skin_task = Some(SkinTask { completed, phase });
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;

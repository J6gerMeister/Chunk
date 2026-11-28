//! Account-bound launch authorization; no interactive OAuth flow is started here.
use super::*;
use crate::minecraft::{
    launch::{LaunchConfiguration, LaunchOptions},
    process::{ProcessHandle, ProcessManager},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountIdentity {
    pub id: String,
    pub username: String,
}
impl From<&AccountRecord> for AccountIdentity {
    fn from(record: &AccountRecord) -> Self {
        Self {
            id: record.id.clone(),
            username: record.username.clone(),
        }
    }
}
#[derive(Default)]
pub(super) struct Shared {
    pub gate: Mutex<()>,
    pub sessions: Mutex<BTreeMap<String, Arc<LaunchSession>>>,
    pub revision: AtomicU64,
}
pub struct LaunchSession {
    pub identity: AccountIdentity,
    access_token: String,
    client_id: String,
    xuid: String,
    expires_at: u64,
    credential_key: String,
}
impl std::fmt::Debug for LaunchSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchSession")
            .field("identity", &self.identity)
            .field("expires_at", &self.expires_at)
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}
impl LaunchSession {
    pub(super) fn from_verified(verified: &auth::Verified) -> Self {
        Self {
            identity: AccountIdentity::from(&verified.record),
            access_token: verified.access_token.clone(),
            client_id: verified.record.client_id.clone(),
            xuid: verified.xuid.clone(),
            expires_at: verified.record.expires_at,
            credential_key: verified.record.credential_key.clone(),
        }
    }
    pub fn usable(&self) -> bool {
        self.expires_at > now() + 60 && !self.access_token.is_empty() && self.access_token != "0"
    }
    pub fn options(&self) -> Result<LaunchOptions, String> {
        if !self.usable() {
            return Err(
                "Minecraft authentication expired. Open Accounts and refresh sign-in.".into(),
            );
        }
        validate_profile(&self.identity.id, &self.identity.username)?;
        Ok(LaunchOptions {
            player_name: self.identity.username.clone(),
            uuid: self.identity.id.clone(),
            access_token: self.access_token.clone(),
            client_id: self.client_id.clone(),
            xuid: self.xuid.clone(),
            user_type: "msa".into(),
            ..Default::default()
        })
    }
    pub fn redact(&self, text: &str) -> String {
        text.replace(&self.access_token, "[REDACTED]")
    }
    pub fn start(
        &self,
        manager: &ProcessManager,
        configuration: LaunchConfiguration,
    ) -> Result<ProcessHandle, String> {
        if !self.usable() {
            return Err(
                "Minecraft authentication expired. Open Accounts and refresh sign-in.".into(),
            );
        }
        manager.start_authenticated(
            configuration,
            self.identity.clone(),
            self.expires_at,
            self.access_token.clone(),
        )
    }
}
pub(super) enum Update {
    Verified(ResultData),
    Failed(String),
}
pub struct LaunchSessionTask {
    completed: Receiver<Result<Arc<LaunchSession>, String>>,
    phase: Arc<AtomicU8>,
    progress: Arc<Mutex<Progress>>,
    consumed: bool,
}
impl LaunchSessionTask {
    pub fn try_complete(&mut self) -> Option<Result<Arc<LaunchSession>, String>> {
        if self.consumed {
            return None;
        }
        let result = match self.completed.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(_) => Err("Account authorization worker stopped. Open Accounts and retry.".into()),
        };
        self.consumed = true;
        Some(result)
    }
    pub fn stage(&self) -> &'static str {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stage
            .label()
    }
}
impl Drop for LaunchSessionTask {
    fn drop(&mut self) {
        let _ = self
            .phase
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
    }
}

impl AccountManager {
    /// Captures the selected profile now. Later selection changes cannot retarget
    /// this request or any process created from its session.
    pub fn authorize_launch(&self) -> Result<(AccountIdentity, LaunchSessionTask), String> {
        if self.busy() {
            return Err(
                "An account update is in progress. Wait in Accounts, then retry launching.".into(),
            );
        }
        let record = self
            .selected()
            .cloned()
            .ok_or("Select an authenticated Minecraft account in Accounts before launching.")?;
        validate_profile(&record.id, &record.username)?;
        let service = self
            .service
            .clone()
            .ok_or("Account storage is unavailable. Open Accounts to sign in.")?;
        let (sender, completed) = mpsc::channel();
        let phase = Arc::new(AtomicU8::new(0));
        let flag = phase.clone();
        let progress = Arc::new(Mutex::new(Progress {
            stage: Stage::Loading,
            device: None,
        }));
        let p = progress.clone();
        let updates = self.session_sender.clone();
        let identity = AccountIdentity::from(&record);
        std::thread::Builder::new()
            .name("chunk-launch-account".into())
            .spawn(move || {
                let result = service.session_for_launch(&record, &p, &flag);
                let result = match result {
                    Ok((session, data)) => {
                        let _ = updates.send(Update::Verified(data));
                        Ok(session)
                    }
                    Err(error) => {
                        let _ = updates.send(Update::Failed(record.id));
                        Err(format!(
                            "{error} Open Accounts to refresh sign-in or sign in again."
                        ))
                    }
                };
                let _ = sender.send(result);
            })
            .map_err(|_| "Could not start account validation worker")?;
        Ok((
            identity,
            LaunchSessionTask {
                completed,
                phase,
                progress,
                consumed: false,
            },
        ))
    }
}
impl Service {
    fn session_for_launch(
        &self,
        captured: &AccountRecord,
        progress: &Mutex<Progress>,
        phase: &AtomicU8,
    ) -> Result<(Arc<LaunchSession>, ResultData), String> {
        let _operation = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        check_cancel(phase)?;
        let mut book = storage::load(&self.paths)?;
        let record = book
            .accounts
            .iter()
            .find(|r| r.id == captured.id)
            .cloned()
            .ok_or("The selected account no longer exists.")?;
        if record.client_id != captured.client_id {
            return Err("The selected account registration changed. Retry from Accounts.".into());
        }
        // Validate the credential reference even when a cached access token exists.
        let credential = storage::credential(self.vault.as_ref(), &record)?;
        let cached = self
            .shared
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&record.id)
            .cloned();
        if let Some(session) =
            cached.filter(|s| s.usable() && s.credential_key == record.credential_key)
        {
            match auth::validate_session(
                self.http.as_ref(),
                &session.access_token,
                &record.id,
                progress,
                phase,
            ) {
                Ok(username) => {
                    let session = Arc::new(LaunchSession {
                        identity: AccountIdentity {
                            id: record.id.clone(),
                            username: username.clone(),
                        },
                        access_token: session.access_token.clone(),
                        client_id: session.client_id.clone(),
                        xuid: session.xuid.clone(),
                        expires_at: session.expires_at,
                        credential_key: record.credential_key.clone(),
                    });
                    if record.username != username {
                        book.accounts
                            .iter_mut()
                            .find(|r| r.id == record.id)
                            .unwrap()
                            .username = username;
                        commit(phase, progress)?;
                        storage::save(&self.paths, &book)?;
                    }
                    self.shared
                        .sessions
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(record.id.clone(), session.clone());
                    let revision = self.shared.revision.fetch_add(1, Ordering::AcqRel) + 1;
                    return Ok((
                        session,
                        ResultData {
                            book,
                            revision,
                            faces: BTreeMap::new(),
                            verified: Some(record.id),
                            missing: HashSet::new(),
                            warnings: vec![],
                            reloaded: false,
                        },
                    ));
                }
                Err(error) if !error.contains("HTTP 401") => {
                    self.shared
                        .sessions
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&record.id);
                    return Err(session.redact(&error));
                }
                Err(_) => (), // A rejected access token must use the existing refresh chain.
            }
        }
        self.shared
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&record.id);
        let mut verified = auth::authenticate(
            self.http.as_ref(),
            &credential.client_id,
            Some(&credential),
            progress,
            phase,
        )?;
        if verified.record.id != captured.id {
            return Err("Minecraft profile changed during refresh".into());
        }
        let session = Arc::new(LaunchSession::from_verified(&verified));
        if !session.usable() {
            return Err("Minecraft returned an expired or unusable access token.".into());
        }
        commit(phase, progress)?;
        let book = storage::commit_verified(&self.paths, self.vault.as_ref(), &mut verified)?;
        self.shared
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(record.id.clone(), session.clone());
        let mut faces = BTreeMap::new();
        if let Some(face) = verified.face {
            faces.insert(record.id.clone(), face);
        }
        let revision = self.shared.revision.fetch_add(1, Ordering::AcqRel) + 1;
        Ok((
            session,
            ResultData {
                book,
                revision,
                faces,
                verified: Some(record.id),
                missing: HashSet::new(),
                warnings: verified.warnings,
                reloaded: false,
            },
        ))
    }
}

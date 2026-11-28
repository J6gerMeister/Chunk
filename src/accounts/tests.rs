use super::*;
use auth::{Body, Request, Response, Transport};
use serde_json::json;
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};
use storage::Vault;
const CLIENT: &str = "12345678-1234-1234-1234-123456789abc";
const FIRST: &str = "11111111111111111111111111111111";
const SECOND: &str = "22222222222222222222222222222222";

#[path = "tests_launch.rs"]
mod launch_tests;

/// Shared fully authenticated mock service for launch UI tests. Never accesses
/// the OS vault or network, and uses only the caller's temporary directory.
pub(crate) fn launch_test_manager(paths: LauncherPaths) -> AccountManager {
    let vault = Arc::new(MockVault::default());
    let http = Arc::new(MockHttp::default());
    http.success(FIRST, "FirstPlayer", true, false);
    let service = Arc::new(Service {
        paths,
        vault,
        http: http.clone(),
        client_id: Ok(CLIENT.into()),
        shared: Default::default(),
    });
    let data = service
        .run(
            Command::SignIn,
            &Mutex::new(Progress {
                stage: Stage::Loading,
                device: None,
            }),
            &AtomicU8::new(0),
        )
        .unwrap();
    for _ in 0..50 {
        http.push(
            auth::OWNERSHIP,
            200,
            json!({"items":[{"name":"game_minecraft"}]}),
        );
        http.push(
            auth::PROFILE,
            200,
            json!({"id":FIRST,"name":"FirstPlayer","skins":[]}),
        );
    }
    let mut manager = AccountManager::new(None);
    manager.service = Some(service);
    manager.error = None;
    manager.client_configuration = Ok(CLIENT.into());
    manager.book = data.book;
    manager.verified.insert(FIRST.into());
    manager
}
fn response(status: u16, value: serde_json::Value) -> Response {
    Response {
        status,
        bytes: serde_json::to_vec(&value).unwrap(),
    }
}
#[derive(Default)]
struct MockHttp {
    queue: Mutex<VecDeque<(String, Result<Response, String>)>>,
    requests: Mutex<Vec<Request>>,
    waits: Mutex<Vec<u64>>,
    cancel_on_wait: AtomicBool,
}
impl MockHttp {
    fn push(&self, url: &str, status: u16, value: serde_json::Value) {
        self.queue
            .lock()
            .unwrap()
            .push_back((url.into(), Ok(response(status, value))));
    }
    fn success(&self, id: &str, name: &str, device: bool, skin: bool) {
        if device {
            self.push(auth::DEVICE,200,json!({"device_code":"private-device-code","user_code":"ABCD-EFGH","verification_uri":"https://microsoft.com/devicelogin","expires_in":900,"interval":5}));
        }
        self.push(auth::TOKEN,200,json!({"access_token":"microsoft-access-secret","refresh_token":"microsoft-refresh-secret","token_type":"Bearer","expires_in":3600}));
        self.push(
            auth::XBOX,
            200,
            json!({"Token":"xbox-secret","DisplayClaims":{"xui":[{"uhs":"user-hash"}]}}),
        );
        self.push(
            auth::XSTS,
            200,
            json!({"Token":"xsts-secret","DisplayClaims":{"xui":[{"uhs":"user-hash"}]}}),
        );
        self.push(auth::MINECRAFT,200,json!({"access_token":"minecraft-access-secret","expires_in":86400,"token_type":"Bearer"}));
        self.push(
            auth::OWNERSHIP,
            200,
            json!({"items":[{"name":"game_minecraft"}]}),
        );
        let skins = if skin {
            json!([{"state":"ACTIVE","url":format!("http://textures.minecraft.net/texture/{}","a".repeat(64))}])
        } else {
            json!([])
        };
        self.push(
            auth::PROFILE,
            200,
            json!({"id":id,"name":name,"skins":skins}),
        );
        if skin {
            self.queue.lock().unwrap().push_back((
                format!("https://textures.minecraft.net/texture/{}", "a".repeat(64)),
                Ok(Response {
                    status: 200,
                    bytes: png(),
                }),
            ));
        }
    }
    fn change(&self, url: &str, status: u16, value: serde_json::Value) {
        let mut queue = self.queue.lock().unwrap();
        let item = queue.iter_mut().find(|(u, _)| u == url).unwrap();
        item.1 = Ok(response(status, value));
    }
}
impl Transport for MockHttp {
    fn send(&self, request: Request) -> Result<Response, String> {
        let actual = request.url.clone();
        self.requests.lock().unwrap().push(request);
        let (expected, result) = self
            .queue
            .lock()
            .unwrap()
            .pop_front()
            .ok_or("Unexpected mock HTTP request")?;
        assert_eq!(actual, expected);
        result
    }
    fn wait(&self, duration: Duration, phase: &AtomicU8) -> Result<(), String> {
        self.waits.lock().unwrap().push(duration.as_secs());
        if self.cancel_on_wait.load(Ordering::Relaxed) {
            phase.store(1, Ordering::Release);
        }
        check_cancel(phase)
    }
}
type OnSet = Box<dyn FnOnce() + Send>;
#[derive(Default)]
struct MockVault {
    values: Mutex<BTreeMap<String, Vec<u8>>>,
    fail_set: AtomicBool,
    fail_remove: AtomicBool,
    on_set: Mutex<Option<OnSet>>,
}
impl Vault for MockVault {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.values.lock().unwrap().get(key).cloned())
    }
    fn set(&self, key: &str, secret: &[u8]) -> Result<(), String> {
        if self.fail_set.load(Ordering::Relaxed) {
            return Err("Credential store unavailable".into());
        }
        self.values
            .lock()
            .unwrap()
            .insert(key.into(), secret.to_vec());
        if let Some(hook) = self.on_set.lock().unwrap().take() {
            hook();
        }
        Ok(())
    }
    fn remove(&self, key: &str) -> Result<(), String> {
        if self.fail_remove.load(Ordering::Relaxed) {
            return Err("Credential removal denied".into());
        }
        self.values.lock().unwrap().remove(key);
        Ok(())
    }
}
struct Fixture {
    paths: LauncherPaths,
    vault: Arc<MockVault>,
    http: Arc<MockHttp>,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "chunk-accounts-test-{}",
            crate::instances::new_id()
        ));
        fs::create_dir(&root).unwrap();
        Self {
            paths: LauncherPaths::at(root),
            vault: Arc::new(MockVault::default()),
            http: Arc::new(MockHttp::default()),
        }
    }
    fn service(&self) -> Arc<Service> {
        Arc::new(Service {
            paths: self.paths.clone(),
            vault: self.vault.clone(),
            http: self.http.clone(),
            client_id: Ok(CLIENT.into()),
            shared: Default::default(),
        })
    }
    fn run(&self, command: Command) -> Result<ResultData, String> {
        self.service().run(
            command,
            &Mutex::new(Progress {
                stage: Stage::Loading,
                device: None,
            }),
            &AtomicU8::new(0),
        )
    }
    fn manager(&self) -> AccountManager {
        let mut m = AccountManager::new(None);
        m.service = Some(self.service());
        m.error = None;
        m.client_configuration = Ok(CLIENT.into());
        m
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let root = fs::canonicalize(self.paths.application_data()).unwrap();
        assert_eq!(
            root.parent(),
            Some(fs::canonicalize(std::env::temp_dir()).unwrap().as_path())
        );
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("chunk-accounts-test-")
        );
        fs::remove_dir_all(root).unwrap();
    }
}
fn finish(manager: &mut AccountManager, ctx: &egui::Context) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while manager.is_pending() {
        manager.poll(ctx);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
}

// Tiny synthetic test fixture only; production faces always come from the
// authenticated profile's official texture URL, never from a generated skin.
fn png() -> Vec<u8> {
    fn crc(data: &[u8]) -> u32 {
        let mut c = !0_u32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 == 1 {
                    (c >> 1) ^ 0xedb88320
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let mut payload = kind.to_vec();
        payload.extend_from_slice(body);
        out.extend_from_slice(&crc(&payload).to_be_bytes());
    }
    let mut raw = vec![];
    for y in 0..64 {
        raw.push(0);
        for x in 0..64 {
            let color = if (8..16).contains(&y) && (8..16).contains(&x) {
                [10, 20, 30, 255]
            } else if (8..16).contains(&y) && (40..48).contains(&x) {
                [110, 20, 30, 128]
            } else {
                [0, 0, 0, 0]
            };
            raw.extend_from_slice(&color);
        }
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&raw).unwrap();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = 64_u32.to_be_bytes().to_vec();
    header.extend_from_slice(&64_u32.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &encoder.finish().unwrap());
    chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn full_chain_saves_only_public_metadata_and_os_refresh_credentials() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, true);
    let data = f.run(Command::SignIn).unwrap();
    assert_eq!(data.verified.as_deref(), Some(FIRST));
    assert_eq!(data.book.selected_account_id.as_deref(), Some(FIRST));
    assert!(data.faces.contains_key(FIRST));
    assert_eq!(data.book.accounts[0].username, "FirstPlayer");
    let disk = fs::read_to_string(f.paths.accounts()).unwrap();
    for secret in [
        "microsoft-refresh-secret",
        "microsoft-access-secret",
        "minecraft-access-secret",
        "xbox-secret",
        "xsts-secret",
        "private-device-code",
    ] {
        assert!(!disk.contains(secret));
    }
    let stored = f
        .vault
        .get(&data.book.accounts[0].credential_key)
        .unwrap()
        .unwrap();
    let credential: Credentials = serde_json::from_slice(&stored).unwrap();
    assert_eq!(credential.profile_id, FIRST);
    assert!(
        !String::from_utf8(stored)
            .unwrap()
            .contains("minecraft-access-secret")
    );
    let requests = f.http.requests.lock().unwrap();
    assert_eq!(requests.len(), 8);
    assert!(requests.last().unwrap().bearer.is_none());
    let Body::Form(form) = &requests[0].body else {
        panic!("Device request must be form encoded")
    };
    assert!(form.contains(&("client_id".into(), CLIENT.into())));
    let Body::Json(xbox) = &requests[2].body else {
        panic!("Xbox request must be JSON")
    };
    assert_eq!(xbox["Properties"]["RpsTicket"], "d=microsoft-access-secret");
    assert_eq!(
        requests[6].bearer.as_deref(),
        Some("minecraft-access-secret")
    );
    assert!(requests.iter().all(|r| r.url.starts_with("https://")));
    assert_eq!(storage::load(&f.paths).unwrap(), data.book);
}

#[test]
fn incomplete_chains_never_create_authenticated_accounts_or_credentials() {
    for url in [
        auth::TOKEN,
        auth::XBOX,
        auth::XSTS,
        auth::MINECRAFT,
        auth::OWNERSHIP,
        auth::PROFILE,
    ] {
        let f = Fixture::new();
        f.http.success(FIRST, "FirstPlayer", true, false);
        f.http.change(
            url,
            403,
            json!({"error_description":"microsoft-refresh-secret"}),
        );
        let error = f.run(Command::SignIn).err().unwrap();
        assert!(!error.contains("microsoft-refresh-secret"));
        assert!(storage::load(&f.paths).unwrap().accounts.is_empty());
        assert!(f.vault.values.lock().unwrap().is_empty());
    }
}

#[test]
fn missing_entitlement_profile_and_identity_mismatch_are_rejected() {
    for (url, value) in [
        (auth::OWNERSHIP, json!({"items":[]})),
        (auth::PROFILE, json!({"id":"invalid","name":"Player"})),
        (
            auth::XSTS,
            json!({"Token":"token","DisplayClaims":{"xui":[{"uhs":"different-user"}]}}),
        ),
    ] {
        let f = Fixture::new();
        f.http.success(FIRST, "FirstPlayer", true, false);
        f.http.change(url, 200, value);
        assert!(f.run(Command::SignIn).is_err());
        assert!(f.vault.values.lock().unwrap().is_empty());
    }
}

#[test]
fn device_pending_slowdown_cancellation_and_provider_denial_are_handled() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    {
        let mut q = f.http.queue.lock().unwrap();
        q.insert(
            1,
            (
                auth::TOKEN.into(),
                Ok(response(400, json!({"error":"authorization_pending"}))),
            ),
        );
        q.insert(
            2,
            (
                auth::TOKEN.into(),
                Ok(response(400, json!({"error":"slow_down"}))),
            ),
        );
    }
    assert!(f.run(Command::SignIn).is_ok());
    assert_eq!(*f.http.waits.lock().unwrap(), vec![5, 5, 10]);
    for denied in [false, true] {
        let f = Fixture::new();
        f.http.success(FIRST, "FirstPlayer", true, false);
        if denied {
            f.http
                .change(auth::TOKEN, 400, json!({"error":"authorization_declined"}));
        } else {
            f.http.cancel_on_wait.store(true, Ordering::Relaxed);
        }
        assert!(f.run(Command::SignIn).err().unwrap().contains("cancelled"));
        assert!(storage::load(&f.paths).unwrap().accounts.is_empty());
        assert!(f.vault.values.lock().unwrap().is_empty());
    }
}

#[test]
fn adding_selecting_refreshing_and_removing_accounts_never_mixes_credentials() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    let first = f.run(Command::SignIn).unwrap().book.accounts[0].clone();
    f.http.success(SECOND, "SecondPlayer", true, false);
    let both = f.run(Command::SignIn).unwrap().book;
    assert_eq!(both.accounts.len(), 2);
    assert_eq!(both.selected_account_id.as_deref(), Some(FIRST));
    let second = both.accounts.iter().find(|a| a.id == SECOND).unwrap();
    assert_ne!(first.credential_key, second.credential_key);
    let selected = f.run(Command::Select(SECOND.into())).unwrap();
    assert_eq!(selected.book.selected_account_id.as_deref(), Some(SECOND));
    assert_eq!(
        storage::credential(f.vault.as_ref(), &first)
            .unwrap()
            .profile_id,
        FIRST
    );
    f.http.success(FIRST, "RenamedPlayer", false, false);
    let updated = f.run(Command::Refresh(FIRST.into())).unwrap();
    assert_eq!(updated.book.selected_account_id.as_deref(), Some(SECOND));
    assert_eq!(
        updated
            .book
            .accounts
            .iter()
            .find(|a| a.id == FIRST)
            .unwrap()
            .username,
        "RenamedPlayer"
    );
    assert!(f.vault.get(&first.credential_key).unwrap().is_none());
    f.run(Command::SignOut(SECOND.into())).unwrap();
    let saved = storage::load(&f.paths).unwrap();
    assert_eq!(saved.accounts.len(), 1);
    assert!(saved.selected_account_id.is_none());
}

#[test]
fn wrong_profile_during_refresh_preserves_existing_saved_account() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    f.run(Command::SignIn).unwrap();
    let before = fs::read(f.paths.accounts()).unwrap();
    f.http.success(SECOND, "SecondPlayer", false, false);
    assert!(
        f.run(Command::Refresh(FIRST.into()))
            .err()
            .unwrap()
            .contains("identity")
    );
    assert_eq!(fs::read(f.paths.accounts()).unwrap(), before);
}

#[test]
fn failed_secure_storage_or_metadata_writes_do_not_publish_an_account() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    f.vault.fail_set.store(true, Ordering::Relaxed);
    assert!(f.run(Command::SignIn).is_err());
    assert!(storage::load(&f.paths).unwrap().accounts.is_empty());
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    let blocked = f.paths.accounts();
    *f.vault.on_set.lock().unwrap() = Some(Box::new(move || fs::create_dir(blocked).unwrap()));
    assert!(f.run(Command::SignIn).is_err());
    assert!(f.vault.values.lock().unwrap().is_empty());
    assert!(f.paths.accounts().is_dir());
}

#[test]
fn sign_out_failures_preserve_account_and_selection() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    f.run(Command::SignIn).unwrap();
    let before = fs::read(f.paths.accounts()).unwrap();
    f.vault.fail_remove.store(true, Ordering::Relaxed);
    assert!(f.run(Command::SignOut(FIRST.into())).is_err());
    assert_eq!(fs::read(f.paths.accounts()).unwrap(), before);
    assert_eq!(f.vault.values.lock().unwrap().len(), 1);
}

#[test]
fn malformed_storage_is_retained_and_prevents_network_or_overwrite() {
    let f = Fixture::new();
    fs::write(f.paths.accounts(), b"invalid account data").unwrap();
    assert!(f.run(Command::SignIn).is_err());
    assert!(f.http.requests.lock().unwrap().is_empty());
    assert_eq!(
        fs::read(f.paths.accounts()).unwrap(),
        b"invalid account data"
    );
}

#[test]
fn skin_is_cropped_from_official_texture_and_missing_skin_is_not_fabricated() {
    let face = auth::face_from_png(&png()).unwrap();
    assert_eq!(face.rgba.len(), 256);
    assert!(face.rgba.chunks(4).all(|pixel| pixel == [60, 20, 30, 255]));
    assert!(auth::face_from_png(b"not a png").is_err());
    let mut huge = png();
    huge[16..20].copy_from_slice(&4096_u32.to_be_bytes());
    assert!(auth::face_from_png(&huge).is_err());
    assert!(auth::skin_url("https://example.com/texture/abc").is_err());
    assert!(auth::verification_uri("https://microsoft.com.evil.test/login").is_err());
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, true);
    f.http.queue.lock().unwrap().back_mut().unwrap().1 = Ok(Response {
        status: 404,
        bytes: vec![],
    });
    let data = f.run(Command::SignIn).unwrap();
    assert!(data.faces.is_empty());
    assert!(!data.warnings.is_empty());
    assert_eq!(data.verified.as_deref(), Some(FIRST));
}

#[test]
fn restart_restores_selection_but_never_claims_a_saved_account_is_freshly_authenticated() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    f.run(Command::SignIn).unwrap();
    let ctx = egui::Context::default();
    let mut manager = f.manager();
    manager.execute(Command::Reload);
    finish(&mut manager, &ctx);
    assert_eq!(manager.selected().unwrap().id, FIRST);
    assert_eq!(manager.status(&manager.book.accounts[0]), "Refresh needed");
    f.http.success(FIRST, "FirstPlayer", false, true);
    manager.execute(Command::Refresh(FIRST.into()));
    finish(&mut manager, &ctx);
    assert_eq!(manager.status(&manager.book.accounts[0]), "Authenticated");
    assert_eq!(manager.textures[FIRST].size(), [8, 8]);
}

#[test]
fn absent_credentials_are_reported_without_damaging_metadata() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    f.run(Command::SignIn).unwrap();
    let before = fs::read(f.paths.accounts()).unwrap();
    f.vault.values.lock().unwrap().clear();
    let mut manager = f.manager();
    manager.execute(Command::Reload);
    finish(&mut manager, &egui::Context::default());
    assert!(
        manager
            .status(manager.selected().unwrap())
            .contains("OS credential unavailable")
    );
    assert_eq!(fs::read(f.paths.accounts()).unwrap(), before);
}

fn render(
    manager: &mut AccountManager,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
) -> (Option<Command>, Vec<(String, egui::Pos2)>) {
    let mut command = None;
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 1100.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            command = crate::ui::accounts::show(ui, manager);
        },
    );
    fn collect(shape: &egui::Shape, found: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::Shape::Text(t) => found.push((
                t.galley.job.text.clone(),
                t.pos + t.galley.rect.center().to_vec2(),
            )),
            egui::Shape::Vec(v) => {
                for s in v {
                    collect(s, found)
                }
            }
            _ => (),
        }
    }
    let mut found = vec![];
    for shape in &output.shapes {
        collect(&shape.shape, &mut found);
    }
    output.textures_delta.clear();
    (command, found)
}
fn click(manager: &mut AccountManager, ctx: &egui::Context, label: &str) -> Option<Command> {
    render(manager, ctx, vec![]);
    let (_, labels) = render(manager, ctx, vec![]);
    let pos = labels
        .iter()
        .rev()
        .find(|(s, _)| s == label)
        .unwrap_or_else(|| panic!("No {label}: {labels:?}"))
        .1;
    render(
        manager,
        ctx,
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ],
    );
    render(
        manager,
        ctx,
        vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }],
    )
    .0
}

#[test]
fn account_ui_sign_in_succeeds_and_sign_out_requires_confirmation() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    let mut manager = f.manager();
    let ctx = egui::Context::default();
    let command = click(&mut manager, &ctx, "Sign in with Microsoft").unwrap();
    assert!(matches!(command, Command::SignIn));
    manager.execute(command);
    finish(&mut manager, &ctx);
    let (_, labels) = render(&mut manager, &ctx, vec![]);
    assert!(labels.iter().any(|(s, _)| s == "FirstPlayer"));
    assert!(labels.iter().any(|(s, _)| s == "Selected"));
    assert!(click(&mut manager, &ctx, "Sign out").is_none());
    assert_eq!(manager.confirm_sign_out.as_deref(), Some(FIRST));
    assert_eq!(manager.book.accounts.len(), 1);
    let command = click(&mut manager, &ctx, "Sign out").unwrap();
    assert!(matches!(command, Command::SignOut(_)));
    manager.execute(command);
    finish(&mut manager, &ctx);
    assert!(manager.book.accounts.is_empty());
    assert!(f.vault.values.lock().unwrap().is_empty());
}

#[test]
fn unconfigured_client_id_has_a_clear_error_without_an_invented_identity() {
    let f = Fixture::new();
    let service = Service {
        paths: f.paths.clone(),
        vault: f.vault.clone(),
        http: f.http.clone(),
        client_id: Err("Set CHUNK_MICROSOFT_CLIENT_ID".into()),
        shared: Default::default(),
    };
    let error = service
        .run(
            Command::SignIn,
            &Mutex::new(Progress {
                stage: Stage::Loading,
                device: None,
            }),
            &AtomicU8::new(0),
        )
        .err()
        .unwrap();
    assert!(error.contains("CHUNK_MICROSOFT_CLIENT_ID"));
    assert!(f.http.requests.lock().unwrap().is_empty());
    assert!(auth::validate_client_id("not-a-client-secret-or-id").is_err());
}

#[test]
fn cancelling_before_commit_never_modifies_accounts() {
    let f = Fixture::new();
    let phase = AtomicU8::new(1);
    assert!(
        f.service()
            .run(
                Command::SignIn,
                &Mutex::new(Progress {
                    stage: Stage::Loading,
                    device: None
                }),
                &phase
            )
            .is_err()
    );
    assert!(storage::load(&f.paths).unwrap().accounts.is_empty());
}

#[test]
fn tampered_credential_references_cannot_delete_another_accounts_secret() {
    let f = Fixture::new();
    f.http.success(FIRST, "FirstPlayer", true, false);
    let mut book = f.run(Command::SignIn).unwrap().book;
    let original_key = book.accounts[0].credential_key.clone();
    book.accounts[0].id = SECOND.into();
    book.accounts[0].username = "SecondPlayer".into();
    book.selected_account_id = Some(SECOND.into());
    storage::save(&f.paths, &book).unwrap();
    assert!(
        f.run(Command::SignOut(SECOND.into()))
            .err()
            .unwrap()
            .contains("identity")
    );
    assert!(f.vault.get(&original_key).unwrap().is_some());
    assert_eq!(storage::load(&f.paths).unwrap(), book);
}

#[test]
fn cancelled_browser_flow_keeps_ui_responsive_and_prevents_overlapping_operations() {
    struct Gate {
        http: MockHttp,
        arrived: std::sync::mpsc::Sender<()>,
        release: Mutex<Receiver<()>>,
    }
    impl Transport for Gate {
        fn send(&self, request: Request) -> Result<Response, String> {
            self.http.send(request)
        }
        fn wait(&self, _: Duration, phase: &AtomicU8) -> Result<(), String> {
            self.arrived.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            check_cancel(phase)
        }
    }
    let f = Fixture::new();
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let http = MockHttp::default();
    http.success(FIRST, "FirstPlayer", true, false);
    let mut manager = f.manager();
    manager.service = Some(Arc::new(Service {
        paths: f.paths.clone(),
        vault: f.vault.clone(),
        http: Arc::new(Gate {
            http,
            arrived: arrived_tx,
            release: Mutex::new(release_rx),
        }),
        client_id: Ok(CLIENT.into()),
        shared: Default::default(),
    }));
    manager.execute(Command::SignIn);
    arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(manager.busy());
    assert_eq!(manager.progress().stage, Stage::WaitingForBrowser);
    assert!(manager.book.accounts.is_empty());
    let ctx = egui::Context::default();
    let command = click(&mut manager, &ctx, "Cancel").unwrap();
    assert!(matches!(command, Command::Cancel));
    manager.execute(command);
    assert!(manager.cancelling());
    manager.execute(Command::SignIn);
    assert!(
        manager
            .error
            .as_deref()
            .unwrap()
            .contains("already in progress")
    );
    release_tx.send(()).unwrap();
    finish(&mut manager, &ctx);
    assert_eq!(manager.last_stage, Stage::Cancelled);
    assert!(manager.book.accounts.is_empty());
    assert!(f.vault.values.lock().unwrap().is_empty());
    manager.service = Some(f.service());
    f.http.success(FIRST, "FirstPlayer", true, false);
    manager.execute(Command::SignIn);
    finish(&mut manager, &ctx);
    assert_eq!(manager.book.accounts.len(), 1);
}

#[test]
fn sign_in_button_has_requested_amber_background_and_monochrome_four_square_mark() {
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(Default::default(), |ui| {
        crate::ui::accounts::sign_in_button(ui, 280.0);
    });
    fn count(shape: &egui::Shape, amber: &mut usize, dark: &mut usize) {
        match shape {
            egui::Shape::Rect(r) if r.fill == egui::Color32::from_rgb(0xE9, 0x9A, 0x32) => {
                *amber += 1
            }
            egui::Shape::Rect(r)
                if r.fill == crate::ui::theme::BACKGROUND
                    && r.rect.size() == egui::vec2(7.0, 7.0) =>
            {
                *dark += 1
            }
            egui::Shape::Vec(v) => {
                for s in v {
                    count(s, amber, dark)
                }
            }
            _ => (),
        }
    }
    let mut amber = 0;
    let mut mark = 0;
    for shape in &output.shapes {
        count(&shape.shape, &mut amber, &mut mark);
    }
    output.textures_delta.clear();
    assert_eq!(amber, 1);
    assert_eq!(mark, 4);
}

use super::*;

fn authorize(manager: &AccountManager) -> Result<Arc<LaunchSession>, String> {
    let (_, mut task) = manager.authorize_launch()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = task.try_complete() {
            return result;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn signed_in(f: &Fixture, expired: bool) -> AccountManager {
    let mut manager = f.manager();
    f.http.success(FIRST, "FirstPlayer", true, false);
    if expired {
        f.http.change(
            auth::MINECRAFT,
            200,
            json!({
                "access_token":"expired-minecraft-secret", "expires_in":1, "token_type":"Bearer"
            }),
        );
    }
    let data = manager
        .service
        .as_ref()
        .unwrap()
        .run(
            Command::SignIn,
            &Mutex::new(Progress {
                stage: Stage::Loading,
                device: None,
            }),
            &AtomicU8::new(0),
        )
        .unwrap();
    manager.book = data.book;
    manager
}
fn profile(f: &Fixture, id: &str, name: &str) {
    f.http.push(
        auth::OWNERSHIP,
        200,
        json!({"items":[{"name":"game_minecraft"}]}),
    );
    f.http
        .push(auth::PROFILE, 200, json!({"id":id,"name":name}));
}

#[test]
fn launch_requires_selected_account_and_valid_profile() {
    let f = Fixture::new();
    let mut manager = f.manager();
    assert!(authorize(&manager).unwrap_err().contains("Accounts"));
    manager = signed_in(&f, false);
    manager.book.accounts[0].id = "invalid-profile".into();
    manager.book.selected_account_id = Some("invalid-profile".into());
    assert!(authorize(&manager).is_err());
    assert_eq!(f.http.requests.lock().unwrap().len(), 7);
}

#[test]
fn valid_launch_rechecks_entitlement_and_profile_and_uses_real_session_fields() {
    let f = Fixture::new();
    let manager = signed_in(&f, false);
    profile(&f, FIRST, "RenamedPlayer");
    let session = authorize(&manager).unwrap();
    let options = session.options().unwrap();
    assert_eq!(options.player_name, "RenamedPlayer");
    assert_eq!(options.uuid, FIRST);
    assert_eq!(options.access_token, "minecraft-access-secret");
    assert_eq!(options.client_id, CLIENT);
    assert_eq!(options.user_type, "msa");
    assert!(!format!("{session:?} {options:?}").contains("minecraft-access-secret"));
    assert_eq!(
        storage::load(&f.paths).unwrap().accounts[0].username,
        "RenamedPlayer"
    );
    let requests = f.http.requests.lock().unwrap();
    assert_eq!(
        requests.last().unwrap().bearer.as_deref(),
        Some("minecraft-access-secret")
    );
    assert_eq!(requests.iter().filter(|r| r.url == auth::TOKEN).count(), 1);
}

#[test]
fn expired_session_refreshes_and_rotates_secure_credentials_before_launch() {
    let f = Fixture::new();
    let manager = signed_in(&f, true);
    let old_key = manager.book.accounts[0].credential_key.clone();
    f.http.success(FIRST, "FirstPlayer", false, false);
    f.http.change(
        auth::TOKEN,
        200,
        json!({
            "access_token":"new-ms-secret","refresh_token":"rotated-refresh-secret",
            "expires_in":3600,"token_type":"Bearer"
        }),
    );
    f.http.change(auth::XSTS, 200, json!({"Token":"xsts-secret","DisplayClaims":{"xui":[{"uhs":"user-hash","xid":"123456789"}]}}));
    let session = authorize(&manager).unwrap();
    assert!(session.usable());
    assert_eq!(session.options().unwrap().xuid, "123456789");
    let book = storage::load(&f.paths).unwrap();
    assert_ne!(book.accounts[0].credential_key, old_key);
    assert!(f.vault.get(&old_key).unwrap().is_none());
    assert_eq!(
        storage::credential(f.vault.as_ref(), &book.accounts[0])
            .unwrap()
            .refresh_token,
        "rotated-refresh-secret"
    );
    assert!(
        !fs::read_to_string(f.paths.accounts())
            .unwrap()
            .contains("secret")
    );
    let requests = f.http.requests.lock().unwrap();
    assert_eq!(requests.iter().filter(|r| r.url == auth::DEVICE).count(), 1);
    assert!(requests.iter().any(|r| matches!(&r.body, Body::Form(form) if form.iter().any(|(k,v)| k=="grant_type" && v=="refresh_token"))));
}

#[test]
fn revoked_refresh_credentials_never_fall_back_or_leak_server_response() {
    let f = Fixture::new();
    let mut manager = signed_in(&f, true);
    let before = storage::load(&f.paths).unwrap();
    f.http.push(auth::TOKEN, 400, json!({"error":"invalid_grant","error_description":"microsoft-refresh-secret expired-minecraft-secret"}));
    let error = authorize(&manager).unwrap_err();
    assert!(error.contains("Accounts"));
    assert!(error.contains("revoked"));
    assert!(!error.contains("secret"));
    manager.poll(&egui::Context::default());
    assert!(!manager.verified.contains(FIRST));
    assert_eq!(storage::load(&f.paths).unwrap(), before);
    assert_eq!(
        f.http.requests.lock().unwrap().last().unwrap().url,
        auth::TOKEN
    );
}

#[test]
fn rejected_access_token_uses_existing_refresh_flow() {
    let f = Fixture::new();
    let manager = signed_in(&f, false);
    f.http.push(auth::OWNERSHIP, 401, json!({}));
    f.http.success(FIRST, "FirstPlayer", false, false);
    assert!(authorize(&manager).unwrap().usable());
}

#[test]
fn missing_mismatched_profiles_or_entitlements_never_authorize() {
    for case in 0..3 {
        let f = Fixture::new();
        let manager = signed_in(&f, false);
        if case == 0 {
            f.http.push(auth::OWNERSHIP, 200, json!({"items":[]}));
        } else {
            f.http.push(
                auth::OWNERSHIP,
                200,
                json!({"items":[{"name":"game_minecraft"}]}),
            );
            f.http.push(
                auth::PROFILE,
                if case == 1 { 404 } else { 200 },
                json!({"id":SECOND,"name":"OtherPlayer"}),
            );
        }
        assert!(authorize(&manager).is_err());
    }
}

#[test]
fn account_switches_cannot_retarget_pending_or_completed_authorization() {
    let f = Fixture::new();
    let mut manager = signed_in(&f, false);
    f.http.success(SECOND, "SecondPlayer", true, false);
    f.http.change(
        auth::MINECRAFT,
        200,
        json!({"access_token":"second-minecraft-secret","expires_in":86400,"token_type":"Bearer"}),
    );
    manager.book = manager
        .service
        .as_ref()
        .unwrap()
        .run(
            Command::SignIn,
            &Mutex::new(Progress {
                stage: Stage::Loading,
                device: None,
            }),
            &AtomicU8::new(0),
        )
        .unwrap()
        .book;
    manager.book.selected_account_id = Some(FIRST.into());
    profile(&f, FIRST, "FirstPlayer");
    let (captured, mut pending) = manager.authorize_launch().unwrap();
    let selected = manager
        .service
        .as_ref()
        .unwrap()
        .run(
            Command::Select(SECOND.into()),
            &Mutex::new(Progress {
                stage: Stage::Loading,
                device: None,
            }),
            &AtomicU8::new(0),
        )
        .unwrap();
    manager.apply_data(selected, &egui::Context::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    let first = loop {
        if let Some(result) = pending.try_complete() {
            break result.unwrap();
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    };
    let running = TestRun::start(&f, &first, "first-instance");
    profile(&f, SECOND, "SecondPlayer");
    let second = authorize(&manager).unwrap();
    let other = TestRun::start(&f, &second, "second-instance");
    assert_eq!(captured.id, FIRST);
    assert_eq!(first.identity.id, FIRST);
    assert_eq!(
        first.options().unwrap().access_token,
        "minecraft-access-secret"
    );
    assert_eq!(second.identity.id, SECOND);
    assert_eq!(
        second.options().unwrap().access_token,
        "second-minecraft-secret"
    );
    manager.poll(&egui::Context::default());
    // Late launch validation must not restore the previous account selection.
    assert_eq!(manager.book.selected_account_id.as_deref(), Some(SECOND));
    assert_eq!(running.handle.snapshot().account.unwrap().id, FIRST);
    assert_eq!(other.handle.snapshot().account.unwrap().id, SECOND);
    assert!(running.handle.snapshot().state.is_active());
    assert!(other.handle.snapshot().state.is_active());
}

/// Real test executable, never Java or Minecraft. Drains shutdown even if an
/// assertion fails, before Fixture removes its temporary working directories.
struct TestRun {
    _manager: crate::minecraft::process::ProcessManager,
    handle: crate::minecraft::process::ProcessHandle,
}
impl TestRun {
    fn start(f: &Fixture, session: &LaunchSession, id: &str) -> Self {
        use crate::minecraft::{
            launch::LaunchConfiguration,
            process::{ProcessManager, ProcessOptions, ProcessState},
        };
        let game = f.paths.application_data().join(id);
        fs::create_dir(&game).unwrap();
        let child = "minecraft::process::tests::child_process_fixture";
        let jvm_arguments = vec!["--exact".into()];
        let game_arguments = vec![
            "--ignored".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
            "--skip".into(),
            serde_json::json!({"mode":"wait"}).to_string().into(),
        ];
        let mut arguments = jvm_arguments.clone();
        arguments.push(child.into());
        arguments.extend(game_arguments.clone());
        let configuration = LaunchConfiguration {
            instance_id: id.into(),
            version_id: "fixture-version".into(),
            java_executable: std::env::current_exe().unwrap(),
            working_directory: game.clone(),
            native_directory: game,
            jvm_arguments,
            classpath_entries: vec![],
            classpath: Default::default(),
            main_class: child.into(),
            game_arguments,
            arguments,
            warnings: vec![],
        };
        let manager = ProcessManager::with_options(ProcessOptions {
            graceful_stop_timeout: Duration::from_millis(50),
            ..Default::default()
        })
        .unwrap();
        let handle = session.start(&manager, configuration).unwrap();
        let run = Self {
            _manager: manager,
            handle,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while run.handle.snapshot().state != ProcessState::Running {
            assert!(run.handle.snapshot().state.is_active());
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        run
    }
}
impl Drop for TestRun {
    fn drop(&mut self) {
        let _ = self.handle.terminate();
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.handle.snapshot().state.is_active() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

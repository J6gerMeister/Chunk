//! Open existing instance game directories without blocking the UI or changing storage.
use crate::storage::paths::LauncherPaths;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
};

pub struct FileManager {
    sender: Sender<Result<(), String>>,
    completed: Receiver<Result<(), String>>,
    pending: usize,
}

impl Default for FileManager {
    fn default() -> Self {
        let (sender, completed) = mpsc::channel();
        Self {
            sender,
            completed,
            pending: 0,
        }
    }
}

impl FileManager {
    pub fn open_instance_folder(
        &mut self,
        paths: &LauncherPaths,
        selected_id: Option<&str>,
    ) -> Result<(), String> {
        self.open_with(paths, selected_id, launch_file_manager)
    }

    fn open_with(
        &mut self,
        paths: &LauncherPaths,
        selected_id: Option<&str>,
        launch: impl FnOnce(&Path) -> Result<(), String> + Send + 'static,
    ) -> Result<(), String> {
        let directory = resolve_game_directory(paths, selected_id)?;
        let sender = self.sender.clone();
        // Desktop openers can wait for another process or session service. Run them
        // off the UI thread and report both spawn errors and launcher failures.
        std::thread::Builder::new()
            .name("chunk-open-folder".into())
            .spawn(move || {
                let result = launch(&directory)
                    .map_err(|error| format!("Could not open {}: {error}", directory.display()));
                let _ = sender.send(result);
            })
            .map_err(|error| format!("Could not start the file manager task: {error}"))?;
        self.pending += 1;
        Ok(())
    }

    pub fn poll_errors(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        for result in self.completed.try_iter() {
            self.pending = self.pending.saturating_sub(1);
            if let Err(error) = result {
                errors.push(error);
            }
        }
        errors
    }

    pub fn is_pending(&self) -> bool {
        self.pending > 0
    }
}

fn resolve_game_directory(
    paths: &LauncherPaths,
    selected_id: Option<&str>,
) -> Result<PathBuf, String> {
    let id = selected_id.ok_or("Cannot open folder: no instance is selected")?;
    let instance = paths
        .instance(id)
        .map_err(|e| format!("Cannot open instance folder: {e}"))?;
    // Inspect only: unlike startup initialization, this action never creates paths.
    for (label, directory) in [
        ("Application data directory", paths.application_data()),
        ("Instances directory", paths.instances().as_path()),
        ("Instance directory", instance.root.as_path()),
        ("Minecraft directory", instance.minecraft.as_path()),
    ] {
        let metadata = fs::symlink_metadata(directory)
            .map_err(|e| format!("{label} {} is unavailable: {e}", directory.display()))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(format!(
                "{label} {} must be a directory, not a file or link",
                directory.display()
            ));
        }
    }
    Ok(instance.minecraft)
}

#[cfg(target_os = "windows")]
fn launch_file_manager(directory: &Path) -> Result<(), String> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            window: *mut std::ffi::c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            working_directory: *const u16,
            show: i32,
        ) -> isize;
    }
    let directory: Vec<u16> = directory.as_os_str().encode_wide().chain(Some(0)).collect();
    let operation: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    // Opening a directory with the Windows shell delegates to File Explorer.
    // ShellExecute reports launch errors directly; explorer.exe's process exit
    // status does not reliably indicate whether an existing Explorer accepted it.
    // SAFETY: both UTF-16 buffers are NUL-terminated and live through the call;
    // optional pointers are null. SW_SHOWNORMAL (1) opens a normal folder window.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            operation.as_ptr(),
            directory.as_ptr(),
            ptr::null(),
            ptr::null(),
            1,
        )
    };
    if result <= 32 {
        Err(format!(
            "Windows could not open File Explorer (shell error {result})"
        ))
    } else {
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn launch_file_manager(directory: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let program = "xdg-open";
    #[cfg(target_os = "macos")]
    let program = "open";
    let output = std::process::Command::new(program)
        .arg(directory)
        .output()
        .map_err(|e| format!("Could not launch {program}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "{program} failed ({}): {}",
        output.status,
        message.trim()
    ))
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn launch_file_manager(_directory: &Path) -> Result<(), String> {
    Err("Opening folders is unsupported on this operating system".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct TestPaths(LauncherPaths);
    impl TestPaths {
        fn new() -> Self {
            Self(LauncherPaths::at(std::env::temp_dir().join(format!(
                "chunk-open-folder-test-{}",
                crate::instances::new_id()
            ))))
        }
        fn create_instance(&self) -> crate::storage::paths::InstancePaths {
            let instance = self.0.instance("stable-id-123").unwrap();
            fs::create_dir_all(&instance.minecraft).unwrap();
            instance
        }
    }
    impl Drop for TestPaths {
        fn drop(&mut self) {
            if let Ok(root) = fs::canonicalize(self.0.application_data()) {
                let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
                assert_eq!(root.parent(), Some(temp.as_path()));
                assert!(
                    root.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("chunk-open-folder-test-")
                );
                fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[test]
    fn launches_minecraft_by_id_and_preserves_instance_data() {
        let paths = TestPaths::new();
        let instance = paths.create_instance();
        fs::write(&instance.metadata, b"metadata must not change").unwrap();
        let modified = fs::metadata(&instance.metadata)
            .unwrap()
            .modified()
            .unwrap();
        let (sent, received) = mpsc::channel();
        let mut opener = FileManager::default();
        opener
            .open_with(&paths.0, Some("stable-id-123"), move |directory| {
                sent.send(directory.to_path_buf()).unwrap();
                Ok(())
            })
            .unwrap();
        assert_eq!(
            received.recv_timeout(Duration::from_secs(5)).unwrap(),
            instance.minecraft
        );
        assert!(
            opener
                .completed
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .is_ok()
        );
        assert_eq!(
            fs::read(&instance.metadata).unwrap(),
            b"metadata must not change"
        );
        assert_eq!(
            fs::metadata(&instance.metadata)
                .unwrap()
                .modified()
                .unwrap(),
            modified
        );
        assert_eq!(fs::read_dir(&instance.minecraft).unwrap().count(), 0);
    }

    #[test]
    fn missing_instance_directory_is_reported_without_creating_it() {
        let paths = TestPaths::new();
        fs::create_dir_all(paths.0.instances()).unwrap();
        let error = resolve_game_directory(&paths.0, Some("missing-id")).unwrap_err();
        assert!(error.contains("Instance directory"));
        assert!(!paths.0.instance("missing-id").unwrap().root.exists());
    }

    #[test]
    fn missing_minecraft_directory_is_reported_without_creating_it() {
        let paths = TestPaths::new();
        let instance = paths.0.instance("stable-id-123").unwrap();
        fs::create_dir_all(&instance.root).unwrap();
        let error = resolve_game_directory(&paths.0, Some("stable-id-123")).unwrap_err();
        assert!(error.contains("Minecraft directory"));
        assert!(!instance.minecraft.exists());
    }

    #[test]
    fn no_selection_is_reported_without_launching_or_creating_directories() {
        let paths = TestPaths::new();
        let mut opener = FileManager::default();
        let error = opener
            .open_with(&paths.0, None, |_| panic!("must not launch"))
            .unwrap_err();
        assert!(error.contains("no instance is selected"));
        assert!(!opener.is_pending());
        assert!(!paths.0.application_data().exists());
    }

    #[test]
    fn invalid_id_and_non_directory_game_path_are_rejected() {
        let paths = TestPaths::new();
        assert!(resolve_game_directory(&paths.0, Some("../outside")).is_err());
        let instance = paths.0.instance("stable-id-123").unwrap();
        fs::create_dir_all(&instance.root).unwrap();
        fs::write(&instance.minecraft, b"a file, not a folder").unwrap();
        let mut opener = FileManager::default();
        assert!(
            opener
                .open_with(&paths.0, Some("stable-id-123"), |_| panic!(
                    "must not launch"
                ))
                .is_err()
        );
        assert_eq!(
            fs::read(instance.minecraft).unwrap(),
            b"a file, not a folder"
        );
    }

    #[test]
    fn launch_failures_reach_the_error_queue() {
        let paths = TestPaths::new();
        let instance = paths.create_instance();
        let mut opener = FileManager::default();
        opener
            .open_with(&paths.0, Some("stable-id-123"), |_| {
                Err("simulated file manager failure".into())
            })
            .unwrap();
        assert!(opener.is_pending());
        let failure = opener
            .completed
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        // Put the completed result back to exercise the same polling used by the app.
        opener.sender.send(failure).unwrap();
        let errors = opener.poll_errors();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("simulated file manager failure"));
        assert!(errors[0].contains(&instance.minecraft.display().to_string()));
        assert!(!opener.is_pending());
    }
}

//! Public account metadata and OS-only refresh credentials. Called on workers.
use super::{AccountBook, Credentials, auth};
use crate::storage::{
    instances::atomic_json,
    paths::{LauncherPaths, ensure_directory, require_directory},
};
use std::{
    fs,
    io::{self, Read},
};
pub(super) trait Vault: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String>;
    fn set(&self, key: &str, secret: &[u8]) -> Result<(), String>;
    fn remove(&self, key: &str) -> Result<(), String>;
}
pub(super) struct OsVault;
impl OsVault {
    fn entry(key: &str) -> Result<keyring::Entry, String> {
        validate_key(key)?;
        keyring::Entry::new("Chunk.Minecraft.Accounts", key)
            .map_err(|_| "Could not access the OS credential store".into())
    }
}
impl Vault for OsVault {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        match Self::entry(key)?.get_secret() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(
                "OS credentials are unavailable. Unlock the system credential store and retry."
                    .into(),
            ),
        }
    }
    fn set(&self, key: &str, secret: &[u8]) -> Result<(), String> {
        Self::entry(key)?.set_secret(secret).map_err(|_|"Could not securely store the refresh credential in the OS credential store; no plaintext fallback was used.".into())
    }
    fn remove(&self, key: &str) -> Result<(), String> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err("Could not remove the account's OS credential".into()),
        }
    }
}
fn validate_key(key: &str) -> Result<(), String> {
    if key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("Invalid account credential reference".into());
    }
    Ok(())
}
fn validate(book: &AccountBook) -> Result<(), String> {
    if book.schema_version != 1 || book.accounts.len() > 128 {
        return Err("Unsupported account metadata format".into());
    }
    let mut ids = std::collections::HashSet::new();
    let mut keys = std::collections::HashSet::new();
    for account in &book.accounts {
        super::validate_profile(&account.id, &account.username)?;
        validate_key(&account.credential_key)?;
        auth::validate_client_id(&account.client_id)?;
        if !ids.insert(&account.id) || !keys.insert(&account.credential_key) {
            return Err(
                "Account metadata has duplicate identities or credential references".into(),
            );
        }
        if let Some(url) = &account.skin_url {
            auth::skin_url(url)?;
        }
    }
    if book
        .selected_account_id
        .as_ref()
        .is_some_and(|id| !ids.iter().any(|existing| *existing == id))
    {
        return Err("Selected account is missing from the account metadata".into());
    }
    Ok(())
}
pub(super) fn load(paths: &LauncherPaths) -> Result<AccountBook, String> {
    match fs::symlink_metadata(paths.application_data()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(AccountBook::default()),
        _ => require_directory(paths.application_data())
            .map_err(|e| format!("Account storage is unavailable: {e}"))?,
    }
    let path = paths.accounts();
    let metadata = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(AccountBook::default()),
        other => other.map_err(|e| format!("Could not read accounts: {e}"))?,
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 1024 * 1024 {
        return Err("Accounts file must be bounded regular JSON".into());
    }
    let mut bytes = vec![];
    fs::File::open(&path)
        .map_err(|e| e.to_string())?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 1024 * 1024 {
        return Err("Account metadata is too large".into());
    }
    let book = serde_json::from_slice(&bytes)
        .map_err(|_| "Account metadata is invalid; the file has been preserved")?;
    validate(&book)?;
    Ok(book)
}
pub(super) fn save(paths: &LauncherPaths, book: &AccountBook) -> Result<(), String> {
    validate(book)?;
    ensure_directory(paths.application_data()).map_err(|e| e.to_string())?;
    atomic_json(&paths.accounts(), book).map_err(|e| format!("Could not save accounts safely: {e}"))
}
pub(super) fn credential(
    vault: &dyn Vault,
    account: &super::AccountRecord,
) -> Result<Credentials, String> {
    let bytes = vault
        .get(&account.credential_key)?
        .ok_or("This saved account needs sign-in; its OS credential is missing.")?;
    let value: Credentials = serde_json::from_slice(&bytes)
        .map_err(|_| "Saved OS credential is invalid; sign in again")?;
    if value.profile_id != account.id
        || value.client_id != account.client_id
        || value.refresh_token.is_empty()
    {
        return Err("Credential identity does not match the selected account".into());
    }
    Ok(value)
}
pub(super) fn commit_verified(
    paths: &LauncherPaths,
    vault: &dyn Vault,
    verified: &mut super::auth::Verified,
) -> Result<AccountBook, String> {
    let mut book = load(paths)?;
    let old = book
        .accounts
        .iter()
        .find(|a| a.id == verified.record.id)
        .cloned();
    let secret = serde_json::to_vec(&verified.credentials)
        .map_err(|_| "Could not serialize the refresh credential")?;
    // A fresh reference makes rotation rollback-safe; an existing secret is never overwritten.
    vault.set(&verified.record.credential_key, &secret)?;
    book.accounts.retain(|a| a.id != verified.record.id);
    book.accounts.push(verified.record.clone());
    if book.selected_account_id.is_none() {
        book.selected_account_id = Some(verified.record.id.clone());
    }
    if let Err(error) = save(paths, &book) {
        return match vault.remove(&verified.record.credential_key) {
            Ok(()) => Err(error),
            Err(_) => Err(format!(
                "{error}. A newly created OS credential could not be cleaned up; existing account metadata was preserved."
            )),
        };
    }
    if let Some(old) = old {
        if credential(vault, &old).is_err() {
            verified.warnings.push("The previous credential reference could not be verified and was preserved in the OS store.".into());
        } else if vault.remove(&old.credential_key).is_err() {
            verified.warnings.push(
                "Account updated, but the previous OS credential could not be removed.".into(),
            );
        }
    }
    Ok(book)
}
pub(super) fn remove(
    paths: &LauncherPaths,
    vault: &dyn Vault,
    id: &str,
) -> Result<AccountBook, String> {
    let mut book = load(paths)?;
    let record = book
        .accounts
        .iter()
        .find(|a| a.id == id)
        .cloned()
        .ok_or("Account no longer exists")?;
    let secret = vault.get(&record.credential_key)?;
    if secret.is_some() {
        credential(vault, &record)?;
    }
    vault.remove(&record.credential_key)?;
    book.accounts.retain(|a| a.id != id);
    if book.selected_account_id.as_deref() == Some(id) {
        book.selected_account_id = None;
    }
    if let Err(error) = save(paths, &book) {
        if let Some(secret) = secret {
            vault.set(&record.credential_key, &secret).map_err(|_| {
                format!("{error}. Credential restoration also failed; sign in again.")
            })?;
        }
        return Err(error);
    }
    Ok(book)
}

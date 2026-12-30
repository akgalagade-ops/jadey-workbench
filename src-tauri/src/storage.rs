use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::RngCore;
use uuid::Uuid;

use crate::models::{ConnectionProfile, QueryHistoryItem, SavedQuery};

const KEY_FILE: &str = "vault.key";
const PROFILES_FILE: &str = "profiles.enc";
const HISTORY_FILE: &str = "query_history.json";
const SAVED_QUERIES_FILE: &str = "saved_queries.json";
const MAX_HISTORY_ITEMS: usize = 250;

pub struct LocalStorage {
    data_dir: PathBuf,
    /// Serializes read-modify-write operations on local vault and JSON files.
    io_lock: Mutex<()>,
}

impl LocalStorage {
    pub fn new(data_dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&data_dir)
            .map_err(|e| format!("Failed to initialize app data directory: {e}"))?;
        Ok(Self {
            data_dir,
            io_lock: Mutex::new(()),
        })
    }

    fn lock_io(&self) -> std::sync::MutexGuard<'_, ()> {
        self.io_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn load_or_create_key(&self) -> Result<[u8; 32], String> {
        let key_path = self.data_dir.join(KEY_FILE);
        if key_path.exists() {
            let b64 = fs::read_to_string(&key_path)
                .map_err(|e| format!("Failed to read vault key: {e}"))?;
            let bytes = B64
                .decode(b64.trim())
                .map_err(|e| format!("Vault key is corrupted (invalid base64): {e}"))?;
            if bytes.len() != 32 {
                return Err(format!(
                    "Vault key is corrupted (expected 32 bytes, found {}). Refusing to overwrite.",
                    bytes.len()
                ));
            }
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes);
            return Ok(key);
        }

        let mut key = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut key);
        atomic_write_restricted(&key_path, B64.encode(key).as_bytes())
            .map_err(|e| format!("Failed to write vault key: {e}"))?;
        Ok(key)
    }

    fn encrypt(&self, plaintext: &[u8]) -> Result<String, String> {
        let key = self.load_or_create_key()?;
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| format!("Vault cipher init error: {e}"))?;
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| format!("Vault encryption error: {e}"))?;

        let mut combined = Vec::with_capacity(12 + ciphertext.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&ciphertext);
        Ok(B64.encode(combined))
    }

    fn decrypt(&self, encoded: &str) -> Result<Vec<u8>, String> {
        let key = self.load_or_create_key()?;
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| format!("Vault cipher init error: {e}"))?;
        let combined = B64
            .decode(encoded.trim())
            .map_err(|e| format!("Vault decode error: {e}"))?;
        if combined.len() < 13 {
            return Err("Corrupted encrypted vault data".to_string());
        }
        let (nonce_bytes, ciphertext) = combined.split_at(12);
        let nonce = Nonce::from_slice(nonce_bytes);
        cipher
            .decrypt(nonce, ciphertext)
            .map_err(|e| format!("Vault decryption error: {e}"))
    }

    fn read_profiles_unlocked(&self) -> Result<Vec<ConnectionProfile>, String> {
        let path = self.data_dir.join(PROFILES_FILE);
        if !path.exists() {
            return Ok(Vec::new());
        }
        let enc = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read profiles vault: {e}"))?;
        let plain = self.decrypt(&enc)?;
        serde_json::from_slice(&plain)
            .map_err(|e| format!("Failed to parse stored profiles: {e}"))
    }

    fn write_profiles_unlocked(&self, profiles: &[ConnectionProfile]) -> Result<(), String> {
        let json = serde_json::to_vec(profiles)
            .map_err(|e| format!("Failed to serialize profiles: {e}"))?;
        let enc = self.encrypt(&json)?;
        atomic_write_restricted(&self.data_dir.join(PROFILES_FILE), enc.as_bytes())
            .map_err(|e| format!("Failed to persist profiles: {e}"))
    }

    pub fn list_profiles(&self) -> Result<Vec<ConnectionProfile>, String> {
        let _guard = self.lock_io();
        self.read_profiles_unlocked()
    }

    pub fn save_profile(&self, profile: ConnectionProfile) -> Result<Vec<ConnectionProfile>, String> {
        let _guard = self.lock_io();
        let mut profiles = self.read_profiles_unlocked()?;
        if let Some(existing) = profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile;
        } else {
            profiles.push(profile);
        }
        self.write_profiles_unlocked(&profiles)?;
        Ok(profiles)
    }

    pub fn delete_profile(&self, id: &str) -> Result<Vec<ConnectionProfile>, String> {
        let _guard = self.lock_io();
        let mut profiles = self.read_profiles_unlocked()?;
        profiles.retain(|p| p.id != id);
        self.write_profiles_unlocked(&profiles)?;
        Ok(profiles)
    }

    pub fn list_history(&self) -> Result<Vec<QueryHistoryItem>, String> {
        let _guard = self.lock_io();
        read_json_list(&self.data_dir.join(HISTORY_FILE))
    }

    pub fn append_history(&self, item: QueryHistoryItem) -> Result<Vec<QueryHistoryItem>, String> {
        let _guard = self.lock_io();
        let mut history = read_json_list(&self.data_dir.join(HISTORY_FILE)).unwrap_or_default();
        history.insert(0, item);
        history.truncate(MAX_HISTORY_ITEMS);
        write_json_list(&self.data_dir.join(HISTORY_FILE), &history)?;
        Ok(history)
    }

    pub fn clear_history(&self) -> Result<(), String> {
        let _guard = self.lock_io();
        write_json_list::<QueryHistoryItem>(&self.data_dir.join(HISTORY_FILE), &[])
    }

    pub fn list_saved_queries(&self) -> Result<Vec<SavedQuery>, String> {
        let _guard = self.lock_io();
        read_json_list(&self.data_dir.join(SAVED_QUERIES_FILE))
    }

    pub fn save_query(&self, query: SavedQuery) -> Result<Vec<SavedQuery>, String> {
        let _guard = self.lock_io();
        let mut items: Vec<SavedQuery> = read_json_list(&self.data_dir.join(SAVED_QUERIES_FILE))?;
        if let Some(existing) = items.iter_mut().find(|q| q.id == query.id) {
            *existing = query;
        } else {
            items.insert(0, query);
        }
        write_json_list(&self.data_dir.join(SAVED_QUERIES_FILE), &items)?;
        Ok(items)
    }

    pub fn delete_saved_query(&self, id: &str) -> Result<Vec<SavedQuery>, String> {
        let _guard = self.lock_io();
        let mut items: Vec<SavedQuery> = read_json_list(&self.data_dir.join(SAVED_QUERIES_FILE))?;
        items.retain(|q| q.id != id);
        write_json_list(&self.data_dir.join(SAVED_QUERIES_FILE), &items)?;
        Ok(items)
    }
}

/// Atomically write a file (write to sibling temp file, sync, rename) with 0600 permissions on Unix.
fn atomic_write_restricted(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("vault"),
        Uuid::new_v4()
    );
    let tmp_path = parent.join(tmp_name);

    let mut file = create_restricted_file(&tmp_path)?;
    if let Err(e) = file.write_all(content).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    drop(file);

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

#[cfg(unix)]
fn create_restricted_file(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_restricted_file(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

fn read_json_list<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Vec<T>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("Failed to read file: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("Failed to parse JSON file: {e}"))
}

fn write_json_list<T: serde::Serialize>(path: &Path, items: &[T]) -> Result<(), String> {
    let raw = serde_json::to_string_pretty(items)
        .map_err(|e| format!("Failed to serialize JSON: {e}"))?;
    atomic_write_restricted(path, raw.as_bytes())
        .map_err(|e| format!("Failed to write JSON file: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{DbEngine, TlsMode};

    fn temp_storage() -> (PathBuf, LocalStorage) {
        let dir = std::env::temp_dir().join(format!("jadey_vault_test_{}", Uuid::new_v4()));
        let storage = LocalStorage::new(dir.clone()).unwrap();
        (dir, storage)
    }

    fn sample_profile(id: &str) -> ConnectionProfile {
        ConnectionProfile {
            id: id.to_string(),
            name: "Local PG".to_string(),
            engine: DbEngine::Postgres,
            host: "127.0.0.1".to_string(),
            port: 5432,
            username: Some("postgres".to_string()),
            password: Some("s3cr3t@p:w".to_string()),
            database: Some("app".to_string()),
            connection_uri: None,
            tls_mode: TlsMode::Require,
            color: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn test_vault_roundtrip_and_delete() {
        let (dir, storage) = temp_storage();
        assert!(storage.list_profiles().unwrap().is_empty());

        let saved = storage.save_profile(sample_profile("p1")).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].password.as_deref(), Some("s3cr3t@p:w"));

        let listed = storage.list_profiles().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "p1");

        let after_del = storage.delete_profile("p1").unwrap();
        assert!(after_del.is_empty());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn test_corrupt_vault_refuses_silent_overwrite() {
        let (dir, storage) = temp_storage();
        storage.save_profile(sample_profile("p1")).unwrap();

        // Corrupt the vault key to wrong length
        fs::write(dir.join(KEY_FILE), B64.encode(b"short")).unwrap();

        // Listing and saving must fail rather than silently wiping profiles
        assert!(storage.list_profiles().is_err());
        assert!(storage.save_profile(sample_profile("p2")).is_err());

        let _ = fs::remove_dir_all(dir);
    }
}

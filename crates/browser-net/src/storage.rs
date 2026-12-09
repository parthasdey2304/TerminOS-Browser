//! Pure-Rust `redb` disk-backed HTTP asset cache, AES-256-GCM encrypted cookies, and localStorage persistence.

use aes_gcm::{
    aead::{Aead, Key, KeyInit},
    Aes256Gcm, Nonce,
};
use browser_core::{BrowserError, Origin};
use rand::RngCore;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const HTTP_CACHE_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("http_cache");
const COOKIES_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("encrypted_cookies");
const LOCAL_STORAGE_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("local_storage");
const BOOKMARKS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("bookmarks");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedResponse {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub etag: Option<String>,
    pub stored_at_epoch_secs: u64,
    pub ttl_secs: u64,
}

impl CachedResponse {
    pub fn is_fresh(&self) -> bool {
        let now = now_epoch_secs();
        now.saturating_sub(self.stored_at_epoch_secs) <= self.ttl_secs
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedCookie {
    pub name: String,
    pub value: String,
    pub path: String,
    pub http_only: bool,
    pub secure: bool,
}

/// Embedded pure-Rust `redb` store holding HTTP cache, encrypted cookies, localStorage, and bookmarks.
pub struct DiskStore {
    db: Database,
    cipher_key: [u8; 32],
}

impl DiskStore {
    /// Opens or creates the `redb` store inside `db_path` (portable PWD data dir, never C:).
    pub fn open(db_path: &Path) -> Result<Self, BrowserError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::create(db_path)
            .map_err(|e| BrowserError::Storage(format!("redb open failed: {e}")))?;

        // Initialize all tables upfront in a single ACID write transaction
        let write_txn = db
            .begin_write()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        {
            let _ = write_txn
                .open_table(HTTP_CACHE_TABLE)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
            let _ = write_txn
                .open_table(COOKIES_TABLE)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
            let _ = write_txn
                .open_table(LOCAL_STORAGE_TABLE)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
            let _ = write_txn
                .open_table(BOOKMARKS_TABLE)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;

        // Portable per-installation AES-256 cookie encryption key persisted alongside DB
        let key_path = db_path.with_extension("session.key");
        let cipher_key = load_or_create_session_key(&key_path)?;

        Ok(Self { db, cipher_key })
    }

    pub fn put_cached_response(&self, entry: &CachedResponse) -> Result<(), BrowserError> {
        let encoded =
            serde_json::to_vec(entry).map_err(|e| BrowserError::Storage(e.to_string()))?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(HTTP_CACHE_TABLE)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
            table
                .insert(entry.url.as_str(), encoded.as_slice())
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_cached_response(&self, url: &str) -> Result<Option<CachedResponse>, BrowserError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        let table = read_txn
            .open_table(HTTP_CACHE_TABLE)
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        let Some(guard) = table
            .get(url)
            .map_err(|e| BrowserError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        let entry: CachedResponse = serde_json::from_slice(guard.value())
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        Ok(Some(entry))
    }

    /// Saves encrypted cookies for `origin` using AES-256-GCM so auth persists across restarts at 0 idle RAM.
    pub fn set_cookies_for_origin(
        &self,
        origin: &Origin,
        cookies: &[PersistedCookie],
    ) -> Result<(), BrowserError> {
        let key = origin.as_key();
        let mut existing = self.get_cookies_for_origin(origin)?;
        for cookie in cookies {
            if let Some(pos) = existing.iter().position(|c| c.name == cookie.name) {
                existing[pos] = cookie.clone();
            } else {
                existing.push(cookie.clone());
            }
        }
        let plaintext =
            serde_json::to_vec(&existing).map_err(|e| BrowserError::Storage(e.to_string()))?;
        let sealed = encrypt_blob(&self.cipher_key, &plaintext)?;

        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(COOKIES_TABLE)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
            table
                .insert(key.as_str(), sealed.as_slice())
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_cookies_for_origin(
        &self,
        origin: &Origin,
    ) -> Result<Vec<PersistedCookie>, BrowserError> {
        let key = origin.as_key();
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        let table = read_txn
            .open_table(COOKIES_TABLE)
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        let Some(guard) = table
            .get(key.as_str())
            .map_err(|e| BrowserError::Storage(e.to_string()))?
        else {
            return Ok(Vec::new());
        };
        let plaintext = decrypt_blob(&self.cipher_key, guard.value())?;
        let cookies: Vec<PersistedCookie> =
            serde_json::from_slice(&plaintext).map_err(|e| BrowserError::Storage(e.to_string()))?;
        Ok(cookies)
    }

    pub fn set_local_storage(
        &self,
        origin: &Origin,
        kv: &BTreeMap<String, String>,
    ) -> Result<(), BrowserError> {
        let key = origin.as_key();
        let plaintext = serde_json::to_vec(kv).map_err(|e| BrowserError::Storage(e.to_string()))?;
        let sealed = encrypt_blob(&self.cipher_key, &plaintext)?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(LOCAL_STORAGE_TABLE)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
            table
                .insert(key.as_str(), sealed.as_slice())
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_local_storage(
        &self,
        origin: &Origin,
    ) -> Result<BTreeMap<String, String>, BrowserError> {
        let key = origin.as_key();
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        let table = read_txn
            .open_table(LOCAL_STORAGE_TABLE)
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        let Some(guard) = table
            .get(key.as_str())
            .map_err(|e| BrowserError::Storage(e.to_string()))?
        else {
            return Ok(BTreeMap::new());
        };
        let plaintext = decrypt_blob(&self.cipher_key, guard.value())?;
        serde_json::from_slice(&plaintext).map_err(|e| BrowserError::Storage(e.to_string()))
    }

    pub fn save_bookmark(&self, url: &str, title: &str) -> Result<(), BrowserError> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(BOOKMARKS_TABLE)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
            table
                .insert(url, title)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn remove_bookmark(&self, url: &str) -> Result<(), BrowserError> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(BOOKMARKS_TABLE)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
            let _ = table
                .remove(url)
                .map_err(|e| BrowserError::Storage(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn list_bookmarks(&self) -> Result<Vec<(String, String)>, BrowserError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        let table = read_txn
            .open_table(BOOKMARKS_TABLE)
            .map_err(|e| BrowserError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for item in table
            .iter()
            .map_err(|e| BrowserError::Storage(e.to_string()))?
        {
            let (k, v) = item.map_err(|e| BrowserError::Storage(e.to_string()))?;
            out.push((k.value().to_string(), v.value().to_string()));
        }
        Ok(out)
    }
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_or_create_session_key(path: &Path) -> Result<[u8; 32], BrowserError> {
    if path.exists() {
        let raw = std::fs::read_to_string(path)?;
        let decoded = hex::decode(raw.trim()).map_err(|e| BrowserError::Storage(e.to_string()))?;
        if decoded.len() == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&decoded);
            return Ok(key);
        }
    }
    let mut seed = [0u8; 32];
    rand::rng().fill_bytes(&mut seed);
    let mut hasher = Sha256::new();
    hasher.update(seed);
    hasher.update(b"terminos-browser-session-key");
    let digest = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    std::fs::write(path, hex::encode(key))?;
    Ok(key)
}

fn encrypt_blob(key_bytes: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>, BrowserError> {
    let key = Key::<Aes256Gcm>::try_from(key_bytes.as_slice())
        .map_err(|e| BrowserError::Storage(e.to_string()))?;
    let cipher = Aes256Gcm::new(&key);
    let mut nonce_bytes = [0u8; 12];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|e| BrowserError::Storage(format!("AES-GCM encrypt failed: {e}")))?;
    let mut out = Vec::with_capacity(12 + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn decrypt_blob(key_bytes: &[u8; 32], blob: &[u8]) -> Result<Vec<u8>, BrowserError> {
    if blob.len() < 12 {
        return Err(BrowserError::Storage("corrupt encrypted blob".into()));
    }
    let key = Key::<Aes256Gcm>::try_from(key_bytes.as_slice())
        .map_err(|e| BrowserError::Storage(e.to_string()))?;
    let cipher = Aes256Gcm::new(&key);
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes.copy_from_slice(&blob[..12]);
    let nonce = Nonce::from(nonce_bytes);
    cipher
        .decrypt(&nonce, &blob[12..])
        .map_err(|e| BrowserError::Storage(format!("AES-GCM decrypt failed: {e}")))
}

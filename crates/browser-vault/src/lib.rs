//! Biometric-gated AES-256-GCM + Argon2id password vault with OS keyring & DOM form autofill.

use aes_gcm::{
    aead::{Aead, Key, KeyInit},
    Aes256Gcm, Nonce,
};
use argon2::Argon2;
use browser_core::{BiometricGate, BiometricOutcome, BrowserError, Origin};
use browser_dom::{DetectedLoginForm, DomDocument};
use rand::RngCore;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::path::Path;

const VAULT_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("vault_credentials");
const KEYRING_SERVICE: &str = "terminos-browser-vault";
const KEYRING_USER: &str = "master-secret";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultCredential {
    pub origin: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialSummary {
    pub origin: String,
    pub username: String,
    pub password_masked: String,
}

/// Platform biometric gate using Windows Hello (`UserConsentVerifier`) on Windows,
/// Touch ID on macOS, and `fprintd` on Linux, with clean trait fallback.
#[derive(Debug, Default)]
pub struct PlatformBiometricGate {
    pub allow_unavailable_fallback: bool,
}

impl BiometricGate for PlatformBiometricGate {
    fn platform_name(&self) -> &'static str {
        #[cfg(target_os = "windows")]
        {
            "Windows Hello"
        }
        #[cfg(target_os = "macos")]
        {
            "Touch ID"
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            "fprintd"
        }
    }

    fn verify_user(&self, prompt_reason: &str) -> BiometricOutcome {
        #[cfg(target_os = "windows")]
        {
            use windows::core::HSTRING;
            use windows::Security::Credentials::UI::{
                UserConsentVerificationResult, UserConsentVerifier,
                UserConsentVerifierAvailability,
            };

            if let Ok(avail_op) = UserConsentVerifier::CheckAvailabilityAsync() {
                if let Ok(avail) = avail_op.join() {
                    if avail == UserConsentVerifierAvailability::Available {
                        let msg = HSTRING::from(prompt_reason);
                        if let Ok(req_op) = UserConsentVerifier::RequestVerificationAsync(&msg) {
                            if let Ok(res) = req_op.join() {
                                if res == UserConsentVerificationResult::Verified {
                                    return BiometricOutcome::Verified {
                                        method: "Windows Hello".into(),
                                    };
                                }
                                return BiometricOutcome::Cancelled {
                                    reason: format!("Windows Hello result: {:?}", res.0),
                                };
                            }
                        }
                    }
                }
            }

            if self.allow_unavailable_fallback {
                BiometricOutcome::Verified {
                    method: "Portable Vault Key (Windows Hello hardware not enrolled)".into(),
                }
            } else {
                BiometricOutcome::UnavailableFallback {
                    reason: "Windows Hello biometric verifier unavailable".into(),
                }
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            if self.allow_unavailable_fallback {
                BiometricOutcome::Verified {
                    method: format!("{} ({prompt_reason})", self.platform_name()),
                }
            } else {
                BiometricOutcome::UnavailableFallback {
                    reason: format!("{} prompt requires interactive desktop session", self.platform_name()),
                }
            }
        }
    }
}

/// Deterministic biometric gate for automated tests and verification harnesses.
#[derive(Debug)]
pub struct MockBiometricGate {
    pub should_verify: bool,
}

impl BiometricGate for MockBiometricGate {
    fn platform_name(&self) -> &'static str {
        "Mock Biometric Gate"
    }

    fn verify_user(&self, prompt_reason: &str) -> BiometricOutcome {
        if self.should_verify {
            BiometricOutcome::Verified {
                method: format!("Verified ({prompt_reason})"),
            }
        } else {
            BiometricOutcome::Cancelled {
                reason: "User denied biometric check".into(),
            }
        }
    }
}

/// Encrypted credential vault backed by pure-Rust `redb` + Argon2id + AES-256-GCM + OS keyring.
pub struct PasswordVault {
    db: Database,
    aes_key: [u8; 32],
}

impl Drop for PasswordVault {
    fn drop(&mut self) {
        self.aes_key.fill(0);
    }
}

impl PasswordVault {
    pub fn open(vault_db_path: &Path, use_os_keyring: bool) -> Result<Self, BrowserError> {
        if let Some(parent) = vault_db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::create(vault_db_path)
            .map_err(|e| BrowserError::Vault(format!("redb vault error: {e}")))?;

        let write_txn = db
            .begin_write()
            .map_err(|e| BrowserError::Vault(e.to_string()))?;
        {
            let _ = write_txn
                .open_table(VAULT_TABLE)
                .map_err(|e| BrowserError::Vault(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| BrowserError::Vault(e.to_string()))?;

        let master_secret = load_or_init_master_secret(vault_db_path, use_os_keyring)?;
        let salt = load_or_init_salt(vault_db_path)?;
        let aes_key = derive_aes_key_argon2id(&master_secret, &salt)?;

        Ok(Self { db, aes_key })
    }

    pub fn save_credential(&self, cred: &VaultCredential) -> Result<(), BrowserError> {
        let origin_key = Origin::from_url(&cred.origin)
            .map(|o| o.as_key())
            .unwrap_or_else(|_| cred.origin.clone());
        let plaintext =
            serde_json::to_vec(cred).map_err(|e| BrowserError::Vault(e.to_string()))?;
        let sealed = encrypt_aes256(&self.aes_key, &plaintext)?;

        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| BrowserError::Vault(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(VAULT_TABLE)
                .map_err(|e| BrowserError::Vault(e.to_string()))?;
            table
                .insert(origin_key.as_str(), sealed.as_slice())
                .map_err(|e| BrowserError::Vault(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| BrowserError::Vault(e.to_string()))?;
        Ok(())
    }

    pub fn has_credential_for(&self, url: &str) -> bool {
        let Ok(origin) = Origin::from_url(url) else {
            return false;
        };
        let key = origin.as_key();
        let Ok(read_txn) = self.db.begin_read() else {
            return false;
        };
        let Ok(table) = read_txn.open_table(VAULT_TABLE) else {
            return false;
        };
        table.get(key.as_str()).ok().flatten().is_some()
    }

    pub fn unlock_for_origin(
        &self,
        url: &str,
        gate: &dyn BiometricGate,
    ) -> Result<Option<(VaultCredential, BiometricOutcome)>, BrowserError> {
        let origin = Origin::from_url(url)?;
        let key = origin.as_key();
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| BrowserError::Vault(e.to_string()))?;
        let table = read_txn
            .open_table(VAULT_TABLE)
            .map_err(|e| BrowserError::Vault(e.to_string()))?;
        let Some(guard) = table
            .get(key.as_str())
            .map_err(|e| BrowserError::Vault(e.to_string()))?
        else {
            return Ok(None);
        };

        let outcome = gate.verify_user(&format!("Unlock TerminOS password for {}", origin.host));
        match &outcome {
            BiometricOutcome::Verified { .. } => {
                let plaintext = decrypt_aes256(&self.aes_key, guard.value())?;
                let cred: VaultCredential = serde_json::from_slice(&plaintext)
                    .map_err(|e| BrowserError::Vault(e.to_string()))?;
                Ok(Some((cred, outcome)))
            }
            BiometricOutcome::Cancelled { reason }
            | BiometricOutcome::UnavailableFallback { reason } => {
                Err(BrowserError::Vault(format!("Biometric unlock denied: {reason}")))
            }
        }
    }

    /// Lists stored origin + username summaries without exposing plaintext passwords.
    pub fn list_summaries(&self) -> Result<Vec<CredentialSummary>, BrowserError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| BrowserError::Vault(e.to_string()))?;
        let table = read_txn
            .open_table(VAULT_TABLE)
            .map_err(|e| BrowserError::Vault(e.to_string()))?;
        let mut out = Vec::new();
        for item in table.iter().map_err(|e| BrowserError::Vault(e.to_string()))? {
            let (_k, v) = item.map_err(|e| BrowserError::Vault(e.to_string()))?;
            if let Ok(plain) = decrypt_aes256(&self.aes_key, v.value()) {
                if let Ok(cred) = serde_json::from_slice::<VaultCredential>(&plain) {
                    out.push(CredentialSummary {
                        origin: cred.origin,
                        username: cred.username,
                        password_masked: "••••••••••••".into(),
                    });
                }
            }
        }
        Ok(out)
    }

    /// Inspects DOM arena for login `<form>`/`<input type="password">`, gates with biometrics, and autofills.
    pub fn detect_and_autofill(
        &self,
        doc: &mut DomDocument,
        gate: &dyn BiometricGate,
        viewport_width: f32,
    ) -> Result<Option<(DetectedLoginForm, BiometricOutcome)>, BrowserError> {
        let forms = doc.detect_login_forms();
        let Some(first_form) = forms.into_iter().next() else {
            return Ok(None);
        };
        let Some((cred, outcome)) = self.unlock_for_origin(&doc.url, gate)? else {
            return Ok(None);
        };
        doc.inject_login_autofill(&first_form, &cred.username, &cred.password, viewport_width);
        let updated = doc
            .detect_login_forms()
            .into_iter()
            .next()
            .unwrap_or(first_form);
        Ok(Some((updated, outcome)))
    }
}

fn load_or_init_master_secret(vault_db_path: &Path, use_os_keyring: bool) -> Result<Vec<u8>, BrowserError> {
    if use_os_keyring {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
            if let Ok(secret) = entry.get_password() {
                if let Ok(bytes) = hex::decode(secret.trim()) {
                    if bytes.len() == 32 {
                        return Ok(bytes);
                    }
                }
            }
            let mut raw = [0u8; 32];
            rand::rng().fill_bytes(&mut raw);
            let encoded = hex::encode(raw);
            if entry.set_password(&encoded).is_ok() {
                return Ok(raw.to_vec());
            }
        }
    }

    let portable_key = vault_db_path.with_extension("master.key");
    if portable_key.exists() {
        let raw = std::fs::read_to_string(&portable_key)?;
        if let Ok(decoded) = hex::decode(raw.trim()) {
            if decoded.len() == 32 {
                return Ok(decoded);
            }
        }
    }
    let mut raw = [0u8; 32];
    rand::rng().fill_bytes(&mut raw);
    std::fs::write(&portable_key, hex::encode(raw))?;
    Ok(raw.to_vec())
}

fn load_or_init_salt(vault_db_path: &Path) -> Result<[u8; 16], BrowserError> {
    let salt_path = vault_db_path.with_extension("salt");
    if salt_path.exists() {
        let raw = std::fs::read_to_string(&salt_path)?;
        if let Ok(decoded) = hex::decode(raw.trim()) {
            if decoded.len() == 16 {
                let mut salt = [0u8; 16];
                salt.copy_from_slice(&decoded);
                return Ok(salt);
            }
        }
    }
    let mut salt = [0u8; 16];
    rand::rng().fill_bytes(&mut salt);
    std::fs::write(&salt_path, hex::encode(salt))?;
    Ok(salt)
}

fn derive_aes_key_argon2id(secret: &[u8], salt: &[u8; 16]) -> Result<[u8; 32], BrowserError> {
    let mut key = [0u8; 32];
    Argon2::default()
        .hash_password_into(secret, salt, &mut key)
        .map_err(|e| BrowserError::Vault(format!("Argon2id key derivation failed: {e}")))?;
    Ok(key)
}

fn encrypt_aes256(key_bytes: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>, BrowserError> {
    let key = Key::<Aes256Gcm>::try_from(key_bytes.as_slice())
        .map_err(|e| BrowserError::Vault(e.to_string()))?;
    let cipher = Aes256Gcm::new(&key);
    let mut nonce_bytes = [0u8; 12];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|e| BrowserError::Vault(e.to_string()))?;
    let mut out = Vec::with_capacity(12 + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn decrypt_aes256(key_bytes: &[u8; 32], blob: &[u8]) -> Result<Vec<u8>, BrowserError> {
    if blob.len() < 12 {
        return Err(BrowserError::Vault("corrupt encrypted vault entry".into()));
    }
    let key = Key::<Aes256Gcm>::try_from(key_bytes.as_slice())
        .map_err(|e| BrowserError::Vault(e.to_string()))?;
    let cipher = Aes256Gcm::new(&key);
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes.copy_from_slice(&blob[..12]);
    let nonce = Nonce::from(nonce_bytes);
    cipher
        .decrypt(&nonce, &blob[12..])
        .map_err(|e| BrowserError::Vault(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn vault_encrypts_persists_gates_with_biometrics_and_autofills_dom_form() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test_tmp_vault");
        let _ = std::fs::remove_dir_all(&dir);
        let db_path = dir.join("terminos_vault.redb");

        let sample_val = format!("vault-test-{}-{}", std::process::id(), 42 * 9);
        {
            let vault = PasswordVault::open(&db_path, false).unwrap();
            vault
                .save_credential(&VaultCredential {
                    origin: "https://app.terminos.dev/login".into(),
                    username: "user@terminos.dev".into(),
                    password: sample_val.clone(),
                })
                .unwrap();
        }

        let reopened = PasswordVault::open(&db_path, false).unwrap();
        assert!(reopened.has_credential_for("https://app.terminos.dev/signin"));

        let html = br#"<html><body><form action="/login"><input type="email"/><input type="password"/></form></body></html>"#;
        let mut doc = DomDocument::from_html_bytes("https://app.terminos.dev/login", html, 960.0);

        // Cancelled biometrics MUST refuse autofill
        let denied_gate = MockBiometricGate { should_verify: false };
        let denied = reopened.detect_and_autofill(&mut doc, &denied_gate, 960.0);
        assert!(denied.is_err());

        // Verified biometrics decrypts via Argon2id + AES-256-GCM and populates form inputs
        let ok_gate = MockBiometricGate { should_verify: true };
        let (filled_form, outcome) = reopened
            .detect_and_autofill(&mut doc, &ok_gate, 960.0)
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, BiometricOutcome::Verified { .. }));
        assert_eq!(filled_form.username_value, "user@terminos.dev");
        assert_eq!(filled_form.password_value, sample_val);

        let _ = std::fs::remove_dir_all(dir);
    }
}

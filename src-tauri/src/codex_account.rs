//! Independent Codex profiles and bindings to the email returned by account/read.
//! Never reads auth.json, tokens, or the desktop app's current login.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

static BINDING_LOCK: Mutex<()> = Mutex::new(());
const BINDING_FILE: &str = "earlybolt-account.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Account {
    pub email: String,
    pub plan_type: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
}

impl Account {
    pub fn parse(response: &serde_json::Value) -> Result<Self, String> {
        let account = &response["result"]["account"];
        if account.is_null() { return Err("CODEX_SIGN_IN_REQUIRED: Connect this account in Earlybolt".into()); }
        if account["type"] != "chatgpt" {
            return Err("CODEX_SIGN_IN_REQUIRED: ChatGPT login is required for subscription usage".into());
        }
        let email = account["email"].as_str().map(str::trim).filter(|s| !s.is_empty())
            .ok_or("CODEX_SIGN_IN_REQUIRED: Codex did not provide an account email")?;
        Ok(Self { email: email.into(), plan_type: account["planType"].as_str().map(String::from), account_id: None })
    }

    pub fn same_user(&self, other: &Self) -> bool {
        self.email.eq_ignore_ascii_case(&other.email)
            && match (&self.account_id, &other.account_id) { (Some(a), Some(b)) => a == b, _ => true }
    }
}

#[derive(Clone)]
pub struct Profile {
    pub folder: PathBuf,
    other_folder: PathBuf,
}

impl Profile {
    pub fn at(root: &Path, id: &str) -> Result<Self, String> {
        let (own, other) = match id {
            "codex" => (".codex-earlybolt-a", ".codex-earlybolt-b"),
            "codex_b" => (".codex-earlybolt-b", ".codex-earlybolt-a"),
            _ => return Err("Unknown Codex account".into()),
        };
        Ok(Self { folder: root.join(own), other_folder: root.join(other) })
    }

    pub fn open(id: &str) -> Result<Self, String> {
        let profile = Self::at(&crate::platform::home(), id)?;
        profile.ensure()?;
        Ok(profile)
    }

    pub fn ensure(&self) -> Result<(), String> {
        use std::io::Write;
        std::fs::create_dir_all(&self.folder).map_err(|e| e.to_string())?;
        match std::fs::OpenOptions::new().write(true).create_new(true).open(self.folder.join("config.toml")) {
            Ok(mut file) => file.write_all(b"cli_auth_credentials_store = \"file\"\n").map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn configure(&self, command: &mut Command) {
        // Force file storage even when an existing profile config requests a shared keyring.
        command.args(["-c", "cli_auth_credentials_store=\"file\""])
            .env("CODEX_HOME", &self.folder).env("CODEX_SQLITE_HOME", &self.folder)
            .env_remove("CODEX_AUTH_JSON").env_remove("CODEX_API_KEY").env_remove("OPENAI_API_KEY");
    }

    fn read_binding(folder: &Path) -> Result<Option<Account>, String> {
        match std::fs::read(folder.join(BINDING_FILE)) {
            Ok(data) => {
                let account: Account = serde_json::from_slice(&data)
                    .map_err(|_| "CODEX_ACCOUNT_MISMATCH: Saved account binding is invalid; reconnect this slot")?;
                if account.email.trim().is_empty() {
                    return Err("CODEX_ACCOUNT_MISMATCH: Saved account email is empty; reconnect this slot".into());
                }
                Ok(Some(account))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Could not read Codex account binding: {e}")),
        }
    }

    pub fn saved(&self) -> Option<Account> { Self::read_binding(&self.folder).ok().flatten() }

    pub fn verify(&self, account: &Account, reconnect: bool) -> Result<(), String> {
        let _lock = BINDING_LOCK.lock().unwrap();
        let mut bound = account.clone();
        if !reconnect {
            if let Some(expected) = Self::read_binding(&self.folder)? {
                if !expected.same_user(account) {
                    return Err(format!("CODEX_ACCOUNT_MISMATCH: Expected {}, received {}. Reconnect this slot.", expected.email, account.email));
                }
                if bound.account_id.is_none() { bound.account_id = expected.account_id; }
            }
        }
        if let Some(other) = Self::read_binding(&self.other_folder)? {
            if other.same_user(account) {
                return Err("CODEX_DUPLICATE_ACCOUNT: This email is already connected to the other Codex slot. Sign in with a different account.".into());
            }
        }
        self.ensure()?;
        let temp = self.folder.join("earlybolt-account.json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(&bound).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        std::fs::rename(temp, self.folder.join(BINDING_FILE)).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> PathBuf {
        let root = std::env::temp_dir().join(format!("earlybolt-accounts-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }
    fn account(email: &str) -> Account { Account { email: email.into(), plan_type: Some("plus".into()), account_id: None } }

    #[test]
    fn both_slots_override_inherited_home_and_shared_credentials() {
        let root = fixture();
        for (id, name) in [("codex", ".codex-earlybolt-a"), ("codex_b", ".codex-earlybolt-b")] {
            let profile = Profile::at(&root, id).unwrap();
            profile.ensure().unwrap();
            // Existing settings are preserved; the command override still forces isolation.
            std::fs::write(profile.folder.join("config.toml"), "cli_auth_credentials_store = \"keyring\"\n").unwrap();
            let mut cmd = Command::new("codex");
            profile.configure(&mut cmd);
            cmd.arg("app-server");
            assert_eq!(profile.folder, root.join(name));
            let args: Vec<_> = cmd.get_args().collect();
            assert_eq!(args, ["-c", "cli_auth_credentials_store=\"file\"", "app-server"]);
            let env: std::collections::HashMap<_, _> = cmd.get_envs().collect();
            assert_eq!(env[std::ffi::OsStr::new("CODEX_HOME")], Some(profile.folder.as_os_str()));
            assert_eq!(env[std::ffi::OsStr::new("CODEX_SQLITE_HOME")], Some(profile.folder.as_os_str()));
            for key in ["CODEX_AUTH_JSON", "CODEX_API_KEY", "OPENAI_API_KEY"] {
                assert_eq!(env[std::ffi::OsStr::new(key)], None);
            }
        }
        assert!(!root.join(".codex").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn binding_rejects_account_switch_and_duplicate_but_allows_explicit_reconnect() {
        let root = fixture();
        let a = Profile::at(&root, "codex").unwrap();
        let b = Profile::at(&root, "codex_b").unwrap();
        a.verify(&account("a@example.com"), false).unwrap();
        let mut upgraded = account("A@example.com"); upgraded.plan_type = Some("pro".into());
        a.verify(&upgraded, false).unwrap();
        assert!(a.verify(&account("b@example.com"), false).unwrap_err().contains("CODEX_ACCOUNT_MISMATCH"));
        assert!(b.verify(&account("a@example.com"), false).unwrap_err().contains("CODEX_DUPLICATE_ACCOUNT"));
        b.verify(&account("b@example.com"), false).unwrap();
        assert!(a.verify(&account("b@example.com"), true).unwrap_err().contains("CODEX_DUPLICATE_ACCOUNT"));
        assert_eq!(a.saved().unwrap().email, "A@example.com");
        a.verify(&account("new-a@example.com"), true).unwrap();
        assert_eq!(a.saved().unwrap().email, "new-a@example.com");
        assert_eq!(b.saved().unwrap().email, "b@example.com");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_binding_is_never_silently_replaced() {
        let root = fixture();
        let a = Profile::at(&root, "codex").unwrap(); a.ensure().unwrap();
        std::fs::write(a.folder.join(BINDING_FILE), "broken").unwrap();
        assert!(a.verify(&account("a@example.com"), false).is_err());
        a.verify(&account("a@example.com"), true).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn provider_account_id_is_pinned_and_survives_metadata_only_checks() {
        let root = fixture();
        let a = Profile::at(&root, "codex").unwrap();
        let mut original = account("a@example.com"); original.account_id = Some("account-original".into());
        a.verify(&original, false).unwrap();
        a.verify(&account("a@example.com"), false).unwrap();
        assert_eq!(a.saved().unwrap().account_id.as_deref(), Some("account-original"));
        let mut wrong = original; wrong.account_id = Some("account-switched".into());
        assert!(a.verify(&wrong, false).unwrap_err().contains("CODEX_ACCOUNT_MISMATCH"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_chatgpt_accounts_with_identifiable_emails_are_accepted() {
        for value in [serde_json::json!(null), serde_json::json!({"type":"apiKey"}),
            serde_json::json!({"type":"chatgpt","email":null}), serde_json::json!({"type":"chatgpt","email":" "})] {
            assert!(Account::parse(&serde_json::json!({"result":{"account":value}})).is_err());
        }
        let a = Account::parse(&serde_json::json!({"result":{"account":{"type":"chatgpt","email":"a@example.com","planType":"pro"}}})).unwrap();
        assert_eq!(a.email, "a@example.com");
    }
}

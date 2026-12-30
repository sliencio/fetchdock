use crate::{Provider, Result};
use keyring::{Entry, Error};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};
use tauri::State;

const STORAGE_ERROR: &str = "errorTokenStorage";
const SERVICE: &str = "com.itcodes.github-release-downloader";
const CAN_REMEMBER: bool = cfg!(any(target_os = "macos", target_os = "windows"));

#[derive(Default)]
pub struct SessionTokens(Arc<Mutex<TokenState>>);

#[derive(Default)]
struct TokenState {
    values: HashMap<Provider, String>,
    remembered: HashMap<Provider, bool>,
    loaded: bool,
    storage_unavailable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenStatus {
    tokens: BTreeMap<&'static str, bool>,
    remembered: BTreeMap<&'static str, bool>,
    can_remember: bool,
    storage_unavailable: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUpdate {
    provider: Provider,
    token: Option<String>,
    remember: bool,
    clear: bool,
}

trait Vault {
    fn get(&self, provider: Provider) -> Result<Option<String>>;
    fn set(&self, provider: Provider, token: &str) -> Result<()>;
    fn delete(&self, provider: Provider) -> Result<()>;
}

struct KeyringVault;

fn entry(provider: Provider) -> Result<Entry> {
    Entry::new(SERVICE, &format!("{}-token", provider.key())).map_err(|_| STORAGE_ERROR.into())
}

impl Vault for KeyringVault {
    fn get(&self, provider: Provider) -> Result<Option<String>> {
        match entry(provider)?.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(Error::NoEntry) => Ok(None),
            Err(_) => Err(STORAGE_ERROR.into()),
        }
    }

    fn set(&self, provider: Provider, token: &str) -> Result<()> {
        entry(provider)?
            .set_password(token)
            .map_err(|_| STORAGE_ERROR.into())
    }

    fn delete(&self, provider: Provider) -> Result<()> {
        match entry(provider)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(_) => Err(STORAGE_ERROR.into()),
        }
    }
}

impl SessionTokens {
    pub fn value(&self, provider: Provider) -> Result<Option<String>> {
        self.0
            .lock()
            .map(|state| state.values.get(&provider).cloned())
            .map_err(|_| STORAGE_ERROR.into())
    }
}

fn token_value(token: &str) -> Result<String> {
    let token = token.trim();
    if token.is_empty()
        || token.len() > 1024
        || !token.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'~')
        })
    {
        return Err("errorToken".into());
    }
    Ok(token.to_string())
}

impl TokenState {
    fn status(&self) -> TokenStatus {
        TokenStatus {
            tokens: Provider::ALL
                .iter()
                .map(|provider| (provider.key(), self.values.contains_key(provider)))
                .collect(),
            remembered: Provider::ALL
                .iter()
                .map(|provider| {
                    (
                        provider.key(),
                        *self.remembered.get(provider).unwrap_or(&false),
                    )
                })
                .collect(),
            can_remember: CAN_REMEMBER,
            storage_unavailable: self.storage_unavailable,
        }
    }

    fn restore(&mut self, vault: &dyn Vault) -> Result<()> {
        for provider in Provider::ALL {
            if let Some(token) = vault.get(provider)? {
                self.values.insert(provider, token_value(&token)?);
                self.remembered.insert(provider, true);
            }
        }
        Ok(())
    }

    fn update(&mut self, updates: &[TokenUpdate], vault: Option<&dyn Vault>) -> Result<()> {
        for update in updates {
            let provider = update.provider;
            let was_remembered = *self.remembered.get(&provider).unwrap_or(&false);
            let next = if update.clear {
                None
            } else {
                update
                    .token
                    .as_deref()
                    .map(token_value)
                    .transpose()?
                    .or_else(|| self.values.get(&provider).cloned())
            };
            if update.remember && !update.clear {
                let value = next.as_deref().ok_or("errorTokenRequired")?;
                vault.ok_or(STORAGE_ERROR)?.set(provider, value)?;
            } else if update.clear || was_remembered {
                if let Some(vault) = vault {
                    vault.delete(provider)?;
                }
            }
            match next {
                Some(value) => {
                    self.values.insert(provider, value);
                }
                None => {
                    self.values.remove(&provider);
                }
            }
            self.remembered
                .insert(provider, update.remember && !update.clear);
        }
        self.loaded = true;
        if vault.is_some() && CAN_REMEMBER {
            self.storage_unavailable = false;
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn load_token_status(session: State<'_, SessionTokens>) -> Result<TokenStatus> {
    let state = session.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut state = state.lock().map_err(|_| STORAGE_ERROR)?;
        if !state.loaded {
            let vault = if CAN_REMEMBER {
                Some(KeyringVault)
            } else {
                None
            };
            let result = match vault.as_ref() {
                Some(vault) => state.restore(vault),
                None => Ok(()),
            };
            state.storage_unavailable = result.is_err();
            state.loaded = true;
        }
        Ok(state.status())
    })
    .await
    .map_err(|_| STORAGE_ERROR)?
}

#[tauri::command]
pub async fn set_provider_tokens(
    session: State<'_, SessionTokens>,
    updates: Vec<TokenUpdate>,
) -> Result<TokenStatus> {
    let state = session.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut state = state.lock().map_err(|_| STORAGE_ERROR)?;
        let vault = if CAN_REMEMBER {
            Some(KeyringVault)
        } else {
            None
        };
        state.update(&updates, vault.as_ref().map(|vault| vault as &dyn Vault))?;
        Ok(state.status())
    })
    .await
    .map_err(|_| STORAGE_ERROR)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct MemoryVault(RefCell<HashMap<Provider, String>>);

    impl Vault for MemoryVault {
        fn get(&self, provider: Provider) -> Result<Option<String>> {
            Ok(self.0.borrow().get(&provider).cloned())
        }

        fn set(&self, provider: Provider, token: &str) -> Result<()> {
            self.0.borrow_mut().insert(provider, token.to_string());
            Ok(())
        }

        fn delete(&self, provider: Provider) -> Result<()> {
            self.0.borrow_mut().remove(&provider);
            Ok(())
        }
    }

    fn update(provider: Provider, token: Option<&str>, remember: bool, clear: bool) -> TokenUpdate {
        TokenUpdate {
            provider,
            token: token.map(str::to_string),
            remember,
            clear,
        }
    }

    #[test]
    fn remembered_tokens_survive_a_new_session_until_cleared() {
        let vault = MemoryVault::default();
        let mut state = TokenState::default();
        state
            .update(
                &[
                    update(Provider::Github, Some("github-token"), true, false),
                    update(Provider::Gitlab, Some("glpat-test"), true, false),
                ],
                Some(&vault),
            )
            .unwrap();
        assert_eq!(
            state.values.get(&Provider::Github).map(String::as_str),
            Some("github-token")
        );

        let mut restarted = TokenState::default();
        restarted.restore(&vault).unwrap();
        assert_eq!(
            restarted.values.get(&Provider::Gitlab).map(String::as_str),
            Some("glpat-test")
        );
        let status = restarted.status();
        assert!(status.tokens["github"]);
        assert!(status.tokens["gitlab"]);
        assert!(!status.tokens["gitee"]);
        assert!(status.remembered["gitlab"]);

        restarted
            .update(
                &[update(Provider::Gitlab, None, false, false)],
                Some(&vault),
            )
            .unwrap();
        assert!(restarted.values.contains_key(&Provider::Gitlab));
        assert!(!restarted.status().remembered["gitlab"]);
        assert_eq!(
            restarted.values.get(&Provider::Github).map(String::as_str),
            Some("github-token")
        );

        restarted
            .update(&[update(Provider::Github, None, false, true)], Some(&vault))
            .unwrap();
        assert!(!restarted.values.contains_key(&Provider::Github));
        assert!(vault.0.borrow().is_empty());
    }

    #[test]
    fn rejects_malformed_tokens() {
        let mut state = TokenState::default();
        assert!(state
            .update(&[update(Provider::Gitee, Some("bad token\n"), true, false)], None)
            .is_err());
        assert!(state
            .update(&[update(Provider::Gitee, Some("ok_token-1.2~3"), false, false)], None)
            .is_ok());
    }

    #[test]
    fn remembering_without_a_vault_reports_the_storage_error() {
        let mut state = TokenState::default();
        assert_eq!(
            state
                .update(&[update(Provider::Github, Some("token"), true, false)], None)
                .unwrap_err(),
            STORAGE_ERROR
        );
    }
}

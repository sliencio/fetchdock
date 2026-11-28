use crate::Result;
use keyring::{Entry, Error};
use reqwest::header::HeaderValue;
use serde::Serialize;
use std::sync::{Arc, Mutex};
use tauri::State;

const STORAGE_ERROR: &str = "errorTokenStorage";
const CAN_REMEMBER: bool = cfg!(any(target_os = "macos", target_os = "windows"));

#[derive(Default)]
pub struct SessionToken(Arc<Mutex<TokenState>>);

#[derive(Default)]
struct TokenState {
    value: Option<HeaderValue>,
    remembered: bool,
    loaded: bool,
    storage_unavailable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenStatus {
    configured: bool,
    remembered: bool,
    can_remember: bool,
    storage_unavailable: bool,
}

impl SessionToken {
    pub fn value(&self) -> Result<Option<HeaderValue>> {
        self.0
            .lock()
            .map(|state| state.value.clone())
            .map_err(|_| STORAGE_ERROR.into())
    }
}

fn authorization(token: &str) -> Result<HeaderValue> {
    let token = token.trim();
    if token.is_empty()
        || token.len() > 1024
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err("errorToken".into());
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| "errorToken")?;
    header.set_sensitive(true);
    Ok(header)
}

fn system_entry() -> Result<Option<Entry>> {
    if !CAN_REMEMBER {
        return Ok(None);
    }
    Entry::new("com.itcodes.github-release-downloader", "github-token")
        .map(Some)
        .map_err(|_| STORAGE_ERROR.into())
}

impl TokenState {
    fn status(&self) -> TokenStatus {
        TokenStatus {
            configured: self.value.is_some(),
            remembered: self.remembered,
            can_remember: CAN_REMEMBER,
            storage_unavailable: self.storage_unavailable,
        }
    }

    fn restore(&mut self, entry: Option<&Entry>) -> Result<()> {
        if let Some(entry) = entry {
            match entry.get_password() {
                Ok(token) => {
                    self.value = Some(authorization(&token)?);
                    self.remembered = true;
                }
                Err(Error::NoEntry) => {}
                Err(_) => return Err(STORAGE_ERROR.into()),
            }
        }
        Ok(())
    }

    fn save(
        &mut self,
        entry: Option<&Entry>,
        token: Option<&str>,
        remember: bool,
        clear: bool,
    ) -> Result<()> {
        let next = if clear {
            None
        } else {
            token
                .map(authorization)
                .transpose()?
                .or_else(|| self.value.clone())
        };
        if remember && !clear {
            let header = next.as_ref().ok_or("errorTokenRequired")?;
            let value = header.to_str().map_err(|_| "errorToken")?;
            entry
                .ok_or(STORAGE_ERROR)?
                .set_password(value.strip_prefix("Bearer ").ok_or("errorToken")?)
                .map_err(|_| STORAGE_ERROR)?;
        } else if clear || self.remembered {
            if let Some(entry) = entry {
                match entry.delete_credential() {
                    Ok(()) | Err(Error::NoEntry) => {}
                    Err(_) => return Err(STORAGE_ERROR.into()),
                }
            }
        }
        self.value = next;
        self.remembered = remember && !clear;
        self.loaded = true;
        if entry.is_some() {
            self.storage_unavailable = false;
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn load_token_status(session: State<'_, SessionToken>) -> Result<TokenStatus> {
    let state = session.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut state = state.lock().map_err(|_| STORAGE_ERROR)?;
        if !state.loaded {
            let result = system_entry().and_then(|entry| state.restore(entry.as_ref()));
            state.storage_unavailable = result.is_err();
            state.loaded = true;
        }
        Ok(state.status())
    })
    .await
    .map_err(|_| STORAGE_ERROR)?
}

#[tauri::command]
pub async fn set_session_token(
    session: State<'_, SessionToken>,
    token: Option<String>,
    remember: bool,
    clear: bool,
) -> Result<TokenStatus> {
    let state = session.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut state = state.lock().map_err(|_| STORAGE_ERROR)?;
        let entry = if clear || remember || state.remembered {
            system_entry()?
        } else {
            None
        };
        state.save(entry.as_ref(), token.as_deref(), remember, clear)?;
        Ok(state.status())
    })
    .await
    .map_err(|_| STORAGE_ERROR)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_token_survives_a_new_session_until_cleared() {
        let entry = Entry::new_with_credential(Box::new(keyring::mock::MockCredential::default()));
        let mut session = TokenState::default();
        session
            .save(Some(&entry), Some("test-token"), true, false)
            .unwrap();

        let mut restarted = TokenState::default();
        restarted.restore(Some(&entry)).unwrap();
        assert_eq!(restarted.value.as_ref().unwrap(), "Bearer test-token");
        assert!(restarted.value.as_ref().unwrap().is_sensitive());
        assert!(restarted.remembered);

        restarted.save(Some(&entry), None, false, false).unwrap();
        assert!(restarted.value.is_some());
        assert!(matches!(entry.get_password(), Err(Error::NoEntry)));

        restarted.save(Some(&entry), None, true, false).unwrap();
        restarted.save(Some(&entry), None, false, true).unwrap();
        let mut restarted = TokenState::default();
        restarted.restore(Some(&entry)).unwrap();
        assert!(restarted.value.is_none());
    }
}

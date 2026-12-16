//! The user's own API keys for cloud models, one per company, kept only in Windows Credential Manager.
//! Cay never ships a key, and a key is never in a file, a log, an error or a command line.

use std::io;

use cay_platform::{PlatformError, Secret, Secrets};

/// Who a key is for, and so the only one it is ever sent to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    OpenAi,
    Anthropic,
    Gemini,
    OpenRouter,
}

impl Provider {
    pub const ALL: [Provider; 4] = [
        Provider::OpenAi,
        Provider::Anthropic,
        Provider::Gemini,
        Provider::OpenRouter,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Provider::OpenAi => "OpenAI",
            Provider::Anthropic => "Anthropic",
            Provider::Gemini => "Gemini",
            Provider::OpenRouter => "OpenRouter",
        }
    }

    /// The variable `cay key save` copies the key from, so it is never on a command line.
    pub fn variable(self) -> &'static str {
        match self {
            Provider::OpenAi => "OPENAI_API_KEY",
            Provider::Anthropic => "ANTHROPIC_API_KEY",
            Provider::Gemini => "GEMINI_API_KEY",
            Provider::OpenRouter => "OPENROUTER_API_KEY",
        }
    }

    /// Its name in Credential Manager.
    fn credential(self) -> &'static str {
        match self {
            Provider::OpenAi => "Cay/openai_key",
            Provider::Anthropic => "Cay/anthropic_key",
            Provider::Gemini => "Cay/gemini_key",
            Provider::OpenRouter => "Cay/openrouter_key",
        }
    }

    /// Whether this could be one of its keys. A key pasted in the wrong box would go to the wrong company.
    fn takes(self, key: &str) -> bool {
        let owner = if key.starts_with("sk-ant-") {
            Provider::Anthropic
        } else if key.starts_with("sk-or-") {
            Provider::OpenRouter
        } else if key.starts_with("sk-") {
            Provider::OpenAi
        } else {
            // Its keys have had more than one form.
            Provider::Gemini
        };
        owner == self && !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic())
    }
}

/// The saved key; `None` too when Credential Manager can't be read.
pub fn get(secrets: &dyn Secrets, provider: Provider) -> Option<Secret> {
    secrets.get(provider.credential()).ok().flatten()
}

/// Saves the user's key. One that could not be a key is refused, and the old one stays.
pub fn save(secrets: &dyn Secrets, provider: Provider, key: &str) -> io::Result<()> {
    let key = key.trim();
    if !provider.takes(key) {
        let name = provider.name();
        return Err(io::Error::other(format!(
            "that doesn't look like an API key from {name}"
        )));
    }
    secrets
        .put(provider.credential(), &Secret(key.as_bytes().to_vec()))
        .map_err(io::Error::other)
}

/// Deletes the key; nothing to delete is fine.
pub fn forget(secrets: &dyn Secrets, provider: Provider) -> io::Result<()> {
    match secrets.delete(provider.credential()) {
        Ok(()) | Err(PlatformError::NotFound) => Ok(()),
        Err(e) => Err(io::Error::other(e)),
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::fakes;

    use super::*;

    const KEYS: [(Provider, &str); 4] = [
        (Provider::OpenAi, "sk-proj-abc_123"),
        (Provider::Anthropic, "sk-ant-api03-abc"),
        (Provider::Gemini, "AIzaAbc-123"),
        (Provider::OpenRouter, "sk-or-v1-abc"),
    ];

    #[test]
    fn each_key_is_kept_apart_until_it_is_forgotten() {
        let secrets = fakes::platform().1.secrets;
        for (provider, key) in KEYS {
            assert!(get(&secrets, provider).is_none());
            save(&secrets, provider, &format!("  {key}\r\n")).unwrap();
        }
        for (provider, key) in KEYS {
            assert_eq!(get(&secrets, provider), Some(Secret(key.into())));
            forget(&secrets, provider).unwrap();
            forget(&secrets, provider).unwrap();
            assert!(get(&secrets, provider).is_none());
        }
    }

    #[test]
    fn junk_and_another_companys_key_never_replace_one() {
        let secrets = fakes::platform().1.secrets;
        for (provider, key) in KEYS {
            save(&secrets, provider, key).unwrap();
            let others = KEYS.iter().filter(|(p, _)| *p != provider).map(|(_, k)| *k);
            for junk in ["", "my key", "sk-a b", "sk-a\r\nX-Other: 1"]
                .into_iter()
                .chain(others)
            {
                let refused = save(&secrets, provider, junk).unwrap_err().to_string();
                assert!(junk.is_empty() || !refused.contains(junk));
            }
            assert_eq!(get(&secrets, provider), Some(Secret(key.into())));
        }
    }
}

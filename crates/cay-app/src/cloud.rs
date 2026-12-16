//! Cloud speech: off unless the user turns it on, and then one press's audio goes to OpenAI on the
//! user's own key. Nothing else is ever sent: not the screen, typed text, files, or a name Cay learned.
//! What comes back is a command like any other, and is never stored or used to train a model, which
//! OpenAI's terms forbid (docs/architecture.md, "Cloud speech").

use std::io;
use std::time::Duration;

use cay_core::speech::Spoken;
use cay_platform::{PlatformError, Secret, Secrets, wipe};
use serde::Deserialize;
use ureq::Agent;
use ureq::http::HeaderValue;

/// The user's key in Windows Credential Manager, the only place Cay keeps it.
const KEY: &str = "Cay/openai_key";
/// The variable `cay openai-key save` copies the key from, so it is never on a command line.
pub const KEY_VARIABLE: &str = "OPENAI_API_KEY";
const OPENAI: &str = "https://api.openai.com";
const MODEL: &str = "gpt-transcribe";
const CONNECT: Duration = Duration::from_secs(2); // (est.)
/// The whole call. The slowest of 160 short clips took 1.3 s; past this the PC's own speech is quicker.
const LIMIT: Duration = Duration::from_secs(6); // (est.)
/// A transcript of 30 s of speech is far under this.
const MAX_REPLY: u64 = 64 * 1024;
const BOUNDARY: &str = "cay-clip-7d1f0b52";

/// Names to spell right. Fixed here, so no name from this PC can be among them.
const NAMES: &[&str] = &[
    "Notion",
    "Discord",
    "Steam",
    "Chrome",
    "VS Code",
    "WhatsApp",
    "Instagram",
    "Gmail",
    "Spotify",
    "Claude Code",
    "Windows Terminal",
    "Downloads",
    "Documents",
    "Desktop",
    "Pictures",
    "OneDrive",
    "GitHub",
];

/// Why OpenAI gave no words. It never holds the key, the audio or anything the server wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// No key is saved.
    NoKey,
    /// The key is wrong, withdrawn, or not allowed to do this.
    Key,
    /// The account has no credit left.
    Credit,
    /// No answer in time, or one that isn't a transcript. The next command may get one.
    Unreachable,
}

/// Where transcripts come from.
#[derive(Clone)]
pub struct Cloud {
    agent: Agent,
    base: String,
}

impl Cloud {
    pub fn openai() -> Cloud {
        Cloud::at(OPENAI.into())
    }

    /// A stand-in on this PC, for tests.
    pub fn stand_in(port: u16) -> Cloud {
        Cloud::at(format!("http://127.0.0.1:{port}"))
    }

    /// No proxy from the environment and no redirect, so the key and the audio go to one host.
    fn at(base: String) -> Cloud {
        let config = Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(None)
            .user_agent("cay")
            .timeout_connect(Some(CONNECT))
            .timeout_global(Some(LIMIT));
        #[cfg(windows)]
        let config = config.tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        );
        Cloud {
            agent: config.build().into(),
            base,
        }
    }

    /// The words in one WAV clip, in whichever script the model chose.
    pub fn transcribe(&self, key: Secret, spoken: Spoken, wav: &[u8]) -> Result<String, Refused> {
        let bearer = bearer(key).ok_or(Refused::Key)?;
        let mut answer = self
            .agent
            .post(format!("{}/v1/audio/transcriptions", self.base))
            .header("Authorization", bearer)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .send(&form(spoken, wav)[..])
            .map_err(|_| Refused::Unreachable)?;
        let status = answer.status().as_u16();
        let body = answer
            .body_mut()
            .with_config()
            .limit(MAX_REPLY)
            .read_to_vec()
            .map_err(|_| Refused::Unreachable)?;
        if status == 200 {
            return serde_json::from_slice(&body)
                .map(|t: Transcript| t.text)
                .map_err(|_| Refused::Unreachable);
        }
        let code = serde_json::from_slice(&body)
            .ok()
            .and_then(|f: Failure| f.error.code);
        Err(match (status, code.as_deref()) {
            (_, Some("insufficient_quota")) => Refused::Credit,
            (401 | 403, _) => Refused::Key,
            _ => Refused::Unreachable,
        })
    }
}

#[derive(Deserialize)]
struct Transcript {
    text: String,
}

#[derive(Deserialize)]
struct Failure {
    error: Reason,
}

#[derive(Deserialize)]
struct Reason {
    code: Option<String>,
}

fn bearer(mut key: Secret) -> Option<HeaderValue> {
    let mut line = [b"Bearer ", &key.0[..]].concat();
    wipe(&mut key.0);
    let value = HeaderValue::from_bytes(&line).ok();
    wipe(&mut line);
    let mut value = value?;
    // Keeps it out of `Debug`.
    value.set_sensitive(true);
    Some(value)
}

fn form(spoken: Spoken, wav: &[u8]) -> Vec<u8> {
    let (languages, prompt): (&[&str], _) = match spoken {
        Spoken::HinglishAndEnglish => (
            &["en", "hi"],
            "A short voice command to a computer, in English or Hinglish. Write Hindi words in Latin \
             letters, as in: kal ka mausam batao.",
        ),
        Spoken::English => (&["en"], "A short voice command to a computer, in English."),
    };
    let fields = [("model", MODEL), ("prompt", prompt)]
        .into_iter()
        .chain(languages.iter().map(|l| ("languages[]", *l)))
        .chain(NAMES.iter().map(|n| ("keywords[]", *n)));
    let mut out = Vec::with_capacity(wav.len() + 4096);
    for (name, value) in fields {
        out.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    out.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(wav);
    out.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    out
}

/// The saved key; `None` too when Credential Manager can't be read.
pub fn key(secrets: &dyn Secrets) -> Option<Secret> {
    secrets.get(KEY).ok().flatten()
}

/// Saves the user's key. One that could not be a key is refused, and the old one stays.
pub fn save_key(secrets: &dyn Secrets, key: &str) -> io::Result<()> {
    let key = key.trim();
    if !key.starts_with("sk-") || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(io::Error::other("that doesn't look like an OpenAI API key"));
    }
    secrets
        .put(KEY, &Secret(key.as_bytes().to_vec()))
        .map_err(io::Error::other)
}

/// Deletes the key; nothing to delete is fine.
pub fn forget_key(secrets: &dyn Secrets) -> io::Result<()> {
    match secrets.delete(KEY) {
        Ok(()) | Err(PlatformError::NotFound) => Ok(()),
        Err(e) => Err(io::Error::other(e)),
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::fakes;

    use super::*;

    #[test]
    fn a_key_is_kept_until_it_is_forgotten_and_junk_never_replaces_it() {
        let secrets = fakes::platform().1.secrets;
        assert!(key(&secrets).is_none());
        save_key(&secrets, "  sk-abc_123\r\n").unwrap();
        for junk in ["", "my key", "sk-a b", "sk-a\r\nX-Other: 1"] {
            assert!(save_key(&secrets, junk).is_err(), "{junk}");
        }
        assert_eq!(key(&secrets), Some(Secret(b"sk-abc_123".to_vec())));
        forget_key(&secrets).unwrap();
        forget_key(&secrets).unwrap();
        assert!(key(&secrets).is_none());
    }

    #[test]
    fn the_form_holds_the_clip_whole_and_only_fixed_words() {
        let clip = b"RIFF\x00\xff\r\n--x";
        let both = form(Spoken::HinglishAndEnglish, clip);
        assert!(both.windows(clip.len()).any(|w| w == clip));
        assert!(both.ends_with(format!("\r\n--{BOUNDARY}--\r\n").as_bytes()));
        let told = |spoken| String::from_utf8_lossy(&form(spoken, b"")).into_owned();
        assert!(told(Spoken::HinglishAndEnglish).contains("\r\n\r\nhi\r\n"));
        let english = told(Spoken::English);
        assert!(!english.contains("\r\n\r\nhi\r\n") && !english.contains("Hinglish"));
        let srota = Spoken::default().system();
        assert!(NAMES.iter().all(|n| srota.contains(n)));
    }

    #[test]
    fn a_key_does_not_show_in_a_debug_line() {
        let value = bearer(Secret(b"sk-abc".to_vec())).unwrap();
        assert_eq!(value.as_bytes(), b"Bearer sk-abc");
        assert_eq!(format!("{value:?}"), "Sensitive");
    }
}

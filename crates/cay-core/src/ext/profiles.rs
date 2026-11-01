//! Chrome's profile folders, from the text of its `Local State` file. It is an internal format, so a
//! missing field is no profile or no email, never an error; the caller reads the file.

use serde_json::Value;

/// Each profile folder and the email signed in to it, if any.
#[derive(Clone, Default)]
pub struct ProfileMap(Vec<(String, Option<String>)>);

impl ProfileMap {
    pub fn parse(local_state: &[u8]) -> ProfileMap {
        let root: Value = serde_json::from_slice(local_state).unwrap_or(Value::Null);
        let Some(cache) = root["profile"]["info_cache"].as_object() else {
            return ProfileMap::default();
        };
        ProfileMap(
            cache
                .iter()
                .map(|(folder, info)| {
                    let email = info["user_name"].as_str().filter(|e| !e.is_empty());
                    (folder.clone(), email.map(str::to_owned))
                })
                .collect(),
        )
    }

    /// What `admit` asks of a `hello`'s profile.
    pub fn exists(&self, folder: &str) -> bool {
        self.0.iter().any(|(f, _)| f == folder)
    }

    pub fn folder_of_email(&self, email: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(_, e)| e.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(email)))
            .map(|(f, _)| f.as_str())
    }
}

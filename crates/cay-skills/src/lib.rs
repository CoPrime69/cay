//! Built-in skills: files, zip, display, audio, radio, Steam, git, GitHub, Notion, terminal, VS Code, apps and triggers.

pub mod apps;
pub mod audio;
pub mod close;
pub mod display;
pub mod files;
pub mod fs;
pub mod memory;
pub mod names;
pub mod radio;
pub mod windows;

#[cfg(test)]
mod test_support;

/// A built-in manifest, checked by `cay-skill-api`'s test of the whole `skills/` folder, so a failure here
/// is a bug in this build.
fn manifest(
    cell: &'static std::sync::OnceLock<cay_skill_api::manifest::Manifest>,
    text: &str,
) -> &'static cay_skill_api::manifest::Manifest {
    cell.get_or_init(|| {
        cay_skill_api::manifest::Manifest::from_toml(text).expect("a built-in manifest parses")
    })
}

//! Declarative configuration for the composable sandbox.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxConfigMode {
    #[default]
    Enforce,
    Off,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxBackendChoice {
    #[default]
    Auto,
    LinuxNs,
    Noop,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxGrantAccess {
    ReadOnly,
    ReadWrite,
}

impl Default for SandboxGrantAccess {
    fn default() -> Self {
        Self::ReadOnly
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxGrantConfig {
    pub name: String,
    pub host_path: PathBuf,
    #[serde(default)]
    pub guest_path: Option<PathBuf>,
    #[serde(default = "default_grant_access")]
    pub access: SandboxGrantAccess,
}

fn default_grant_access() -> SandboxGrantAccess {
    SandboxGrantAccess::ReadOnly
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
    #[serde(default)]
    pub mode: SandboxConfigMode,
    #[serde(default)]
    pub backend: SandboxBackendChoice,
    #[serde(default)]
    pub toolchains: Vec<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub memory_mb: Option<u64>,
    #[serde(default)]
    pub pids: Option<u32>,
    #[serde(default)]
    pub grants: Vec<SandboxGrantConfig>,
}

impl SandboxConfig {
    pub fn from_config(config: &toml::Value) -> Result<Self, String> {
        let Some(value) = config.get("sandbox") else {
            return Ok(Self::default());
        };
        let parsed: Self = value
            .clone()
            .try_into()
            .map_err(|error| format!("invalid sandbox configuration: {error}"))?;
        parsed.validate()?;
        Ok(parsed)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.toolchains.iter().any(|name| {
            name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }) {
            return Err(
                "sandbox toolchain names must be 1–64 ASCII letters, digits, '_' or '-'".into()
            );
        }
        if self.timeout_ms.is_some_and(|value| !(1..=86_400_000).contains(&value)) {
            return Err("sandbox timeout_ms must be between 1 and 86400000".into());
        }
        if self.memory_mb.is_some_and(|value| !(16..=16 * 1024).contains(&value)) {
            return Err("sandbox memory_mb must be between 16 and 16384".into());
        }
        if self.pids.is_some_and(|value| !(1..=4096).contains(&value)) {
            return Err("sandbox pids must be between 1 and 4096".into());
        }
        for grant in &self.grants {
            if grant.name.is_empty()
                || grant.name.len() > 64
                || !grant
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            {
                return Err(format!("invalid sandbox grant name `{}`", grant.name));
            }
            if grant.host_path.as_os_str().is_empty() {
                return Err(format!("sandbox grant `{}` has an empty host_path", grant.name));
            }
            if let Some(path) = &grant.guest_path
                && (!path.to_string_lossy().starts_with('/')
                    || path
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir)))
            {
                return Err(format!(
                    "sandbox grant `{}` guest_path must be an absolute path without `..`",
                    grant.name
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_and_validates_sandbox_config() {
        let config: toml::Value = toml::toml! { sandbox = { mode = "enforce", backend = "auto", toolchains = ["rust"], timeout_ms = 1000, memory_mb = 256, pids = 32, grants = [{ name = "gitconfig", host_path = "~/.gitconfig", access = "read_only" }] } }.into();
        let parsed = SandboxConfig::from_config(&config).unwrap();
        assert_eq!(parsed.backend, SandboxBackendChoice::Auto);
        assert_eq!(parsed.grants[0].access, SandboxGrantAccess::ReadOnly);
    }
    #[test]
    fn rejects_invalid_grant_guest_path() {
        let config: toml::Value = toml::toml! { sandbox = { grants = [{ name = "bad", host_path = "/tmp/a", guest_path = "../escape" }] } }.into();
        assert!(SandboxConfig::from_config(&config).is_err());
    }
}

//! The governed core's OS sandbox settings: profile `[sandbox]`, the command
//! line, and what a project may change.
//!
//! | Key | Default | A project's file may |
//! |---|---|---|
//! | `enabled` | `true`: `bash` runs in the OS sandbox | Only set `true` |
//! | `network` | `false`: no network inside the sandbox | Only set `false` |
//! | `allow` | none: `host:port` rules reached through a per-command proxy | Only narrow a list you set, or set one when you allow the whole network |
//! | `extra_read` | none: more read-only paths | Add paths |
//! | `extra_write` | none: more writable paths (also `--add-dir`) | Nothing (ignored) |
//! | `auto_allow` | `true`: sandboxed commands run without asking in BUILD | Only set `false` |
//! | `allow_unsandboxed_retry` | `true`: a failed command may be retried on the host, with a person's approval | Only set `false` |
//!
//! The type exists in every build so configuration loads the same way; only a
//! build with the `governed-core` feature acts on it.

use serde::{Deserialize, Serialize};

/// Profile `[sandbox]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_read: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_write: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_allow: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_unsandboxed_retry: Option<bool>,
}

impl SandboxSettings {
    /// Whether `bash` runs in the OS sandbox (`false` only by an explicit opt-out).
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// Whether the whole network is open inside the sandbox.
    pub fn network(&self) -> bool {
        self.network.unwrap_or(false)
    }

    /// Whether sandboxed commands run without asking in BUILD. Off whenever
    /// the network is open or hosts are admitted: an admitted host could
    /// receive the workspace.
    pub fn auto_allow(&self) -> bool {
        self.auto_allow.unwrap_or(true) && !self.network() && self.allow.is_empty()
    }

    /// Whether a failed command may be retried on the host.
    pub fn allow_unsandboxed_retry(&self) -> bool {
        self.allow_unsandboxed_retry.unwrap_or(true)
    }

    /// Adds the command line's per-run grants: `--add-dir`, `--allow-host`,
    /// `--no-sandbox`.
    pub fn with_run_grants(mut self, add_dirs: &[String], hosts: &[String], off: bool) -> Self {
        self.extra_write.extend(add_dirs.iter().cloned());
        self.allow.extend(hosts.iter().cloned());
        if off {
            self.enabled = Some(false);
        }
        self
    }

    /// One line per setting, for `/sandbox`, `/status` and `doctor`.
    pub fn describe(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "shell: {}",
            if self.enabled() {
                "OS sandbox"
            } else {
                "host (sandbox turned off; every command asks)"
            }
        )];
        if self.enabled() {
            lines.push(format!(
                "network: {}",
                if self.network() {
                    "open".to_string()
                } else if self.allow.is_empty() {
                    "denied".to_string()
                } else {
                    format!("through a proxy to {}", self.allow.join(", "))
                }
            ));
            if !self.extra_write.is_empty() {
                lines.push(format!("extra writable: {}", self.extra_write.join(", ")));
            }
            if !self.extra_read.is_empty() {
                lines.push(format!("extra read-only: {}", self.extra_read.join(", ")));
            }
            lines.push(format!(
                "sandboxed commands in BUILD: {}",
                if self.auto_allow() {
                    "run without asking"
                } else {
                    "ask"
                }
            ));
            lines.push(format!(
                "retry on the host: {}",
                if self.allow_unsandboxed_retry() {
                    "allowed, with your approval each time"
                } else {
                    "off"
                }
            ));
        }
        lines
    }
}

/// Merges a trusted project's `[sandbox]` over yours: it may only restrict.
/// Returns the keys it ignored.
pub fn tighten(base: &mut SandboxSettings, project: SandboxSettings) -> Vec<String> {
    let mut ignored = Vec::new();
    let SandboxSettings {
        enabled,
        network,
        allow,
        extra_read,
        extra_write,
        auto_allow,
        allow_unsandboxed_retry,
    } = project;
    let mut restrict =
        |key: &str, project: Option<bool>, slot: &mut Option<bool>, safe: bool| match project {
            Some(value) if value == safe => *slot = Some(value),
            Some(_) => ignored.push(format!("sandbox.{key}")),
            None => {}
        };
    restrict("enabled", enabled, &mut base.enabled, true);
    restrict("network", network, &mut base.network, false);
    restrict("auto_allow", auto_allow, &mut base.auto_allow, false);
    restrict(
        "allow_unsandboxed_retry",
        allow_unsandboxed_retry,
        &mut base.allow_unsandboxed_retry,
        false,
    );
    if !allow.is_empty() {
        if base.network() {
            // From the whole network down to a list.
            base.network = Some(false);
            base.allow = allow;
        } else if base.allow.is_empty() {
            ignored.push("sandbox.allow".to_string());
        } else {
            base.allow.retain(|host| allow.contains(host));
        }
    }
    base.extra_read.extend(extra_read);
    if !extra_write.is_empty() {
        ignored.push("sandbox.extra_write".to_string());
    }
    ignored
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(text: &str) -> SandboxSettings {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn a_project_sandbox_section_only_restricts() {
        let mut base = settings("network = true\nextra_write = [\"../shared\"]");
        let ignored = tighten(
            &mut base,
            settings(
                "enabled = false\nnetwork = true\nauto_allow = false\nextra_write = [\"/\"]\n\
                 extra_read = [\"secrets\"]\nallow = [\"pypi.org:443\"]",
            ),
        );
        assert_eq!(
            ignored,
            ["sandbox.enabled", "sandbox.network", "sandbox.extra_write"]
        );
        assert_eq!(
            base,
            SandboxSettings {
                enabled: None,
                network: Some(false),
                allow: vec!["pypi.org:443".to_string()],
                extra_read: vec!["secrets".to_string()],
                extra_write: vec!["../shared".to_string()],
                auto_allow: Some(false),
                allow_unsandboxed_retry: None,
            }
        );
        // A list cannot appear where you denied the network, only shrink.
        let mut base = settings("");
        assert_eq!(
            tighten(&mut base, settings("allow = [\"evil.example:443\"]")),
            ["sandbox.allow"]
        );
        let mut base = settings("allow = [\"a:443\", \"b:443\"]");
        assert!(tighten(&mut base, settings("allow = [\"b:443\", \"c:443\"]")).is_empty());
        assert_eq!(base.allow, ["b:443"]);
    }

    #[test]
    fn admitted_hosts_turn_off_running_sandboxed_commands_unasked() {
        assert!(SandboxSettings::default().auto_allow());
        assert!(!settings("allow = [\"pypi.org:443\"]").auto_allow());
        assert!(!settings("network = true").auto_allow());
        let off = SandboxSettings::default().with_run_grants(&[], &[], true);
        assert!(!off.enabled());
        assert!(off.describe()[0].contains("every command asks"));
    }
}

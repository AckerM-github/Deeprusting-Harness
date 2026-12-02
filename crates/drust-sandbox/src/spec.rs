use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What a caller intends to do with a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PathAccess {
    /// Open for reading.
    Read,
    /// Create, modify or delete.
    Write,
    /// Launch or otherwise treat as executable.
    Execute,
}

/// How much a sandbox is allowed to do.
///
/// Serialisation uses kebab-case names (`read-only`, `workspace-write`,
/// `danger-full-access`) so the wire form can be forwarded to session events
/// unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    /// Read anywhere, write nowhere.
    ReadOnly,
    /// Read anywhere, write only below `root`.
    WorkspaceWrite {
        /// Workspace root; writes are confined below it.
        root: PathBuf,
    },
    /// No confinement at all.
    DangerFullAccess,
}

impl SandboxMode {
    /// Wire name, e.g. `"workspace-write"`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite { .. } => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }

    /// The writable root of a workspace sandbox, if any.
    pub fn workspace_root(&self) -> Option<&std::path::Path> {
        match self {
            Self::WorkspaceWrite { root } => Some(root.as_path()),
            _ => None,
        }
    }

    /// Whether writes are confined by the workspace root.
    pub fn is_workspace_write(&self) -> bool {
        matches!(self, Self::WorkspaceWrite { .. })
    }
}

/// One command to run inside a sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSpec {
    /// Executable path or bare program name.
    pub program: String,
    /// Arguments, already split; the sandbox quotes them for the platform.
    pub args: Vec<String>,
    /// Working directory for the child.
    pub cwd: PathBuf,
    /// Extra environment variables; `("K","V")` sets `K=V` in addition to the
    /// inherited environment.
    pub env: Vec<(String, String)>,
    /// Kill the child after this many milliseconds. `None` means no timeout.
    pub timeout_ms: Option<u64>,
}

impl CommandSpec {
    /// Build a spec without environment overrides or a timeout.
    pub fn new(program: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: Vec::new(),
            timeout_ms: None,
        }
    }

    /// Append one argument.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Append many arguments.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Add or replace one environment variable.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        let value = value.into();
        self.env.retain(|(existing, _)| existing != &key);
        self.env.push((key, value));
        self
    }

    /// Set the timeout in milliseconds.
    pub fn timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
}

/// Result of one sandboxed command.
///
/// A timed-out command keeps whatever output was captured before the kill and
/// reports `status: None`; the caller decides whether that is a failure.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CommandOutput {
    /// Exit code, if the process exited on its own and reported one.
    pub status: Option<i32>,
    /// Captured standard output, decoded as UTF-8 with lossy replacement.
    pub stdout: String,
    /// Captured standard error, decoded as UTF-8 with lossy replacement.
    pub stderr: String,
    /// Whether the command was killed because it exceeded its timeout.
    pub timed_out: bool,
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn mode_wire_names_are_kebab_case() {
        assert_eq!(SandboxMode::ReadOnly.name(), "read-only");
        assert_eq!(
            SandboxMode::WorkspaceWrite {
                root: PathBuf::from("C:\\work")
            }
            .name(),
            "workspace-write"
        );
        assert_eq!(SandboxMode::DangerFullAccess.name(), "danger-full-access");

        let json = serde_json::to_value(SandboxMode::ReadOnly).expect("serialize");
        assert_eq!(json, serde_json::json!("read-only"));
        let json = serde_json::to_value(SandboxMode::WorkspaceWrite {
            root: PathBuf::from("C:\\work"),
        })
        .expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({"workspace-write": {"root": "C:\\work"}})
        );
    }

    #[test]
    fn spec_builder_collects_args_and_env() {
        let spec = CommandSpec::new("cmd", Path::new("C:\\"))
            .arg("/c")
            .args(["echo", "hi"])
            .env("A", "1")
            .env("A", "2")
            .timeout_ms(300);
        assert_eq!(spec.program, "cmd");
        assert_eq!(spec.args, vec!["/c", "echo", "hi"]);
        assert_eq!(spec.env, vec![("A".to_string(), "2".to_string())]);
        assert_eq!(spec.timeout_ms, Some(300));
    }

    #[test]
    fn spec_and_output_round_trip_through_json() {
        let spec = CommandSpec::new("cmd", Path::new("C:\\work"))
            .arg("/c")
            .arg("echo hi")
            .env("KEY", "V")
            .timeout_ms(1000);
        let json = serde_json::to_string(&spec).expect("serialize");
        let back: CommandSpec = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(spec, back);

        let output = CommandOutput {
            status: Some(0),
            stdout: "hi\r\n".to_string(),
            stderr: String::new(),
            timed_out: false,
        };
        let json = serde_json::to_string(&output).expect("serialize");
        let back: CommandOutput = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(output, back);
    }
}

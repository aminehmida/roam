//! Running external programs behind a trait, so tests never run them.

use roam_core::{Error, Result};
use std::process::{Command, Stdio};

/// A program and its arguments. No shell is involved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
}

impl Cmd {
    pub fn new<I, S>(program: &str, args: I) -> Cmd
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Cmd {
            program: program.to_string(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// The command on one line, for error messages and logs. Not for a
    /// shell: arguments are not quoted.
    pub fn display(&self) -> String {
        let mut line = self.program.clone();
        for arg in &self.args {
            line.push(' ');
            line.push_str(arg);
        }
        line
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Output {
    /// The exit code; `None` when a signal ended the program.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// What the program said when it failed: stderr, or else stdout.
    pub fn message(&self) -> &str {
        let stderr = self.stderr.trim();
        if stderr.is_empty() {
            self.stdout.trim()
        } else {
            stderr
        }
    }
}

pub trait CommandRunner: Send + Sync {
    /// Run `cmd` to its end and capture its output. A program that ran and
    /// failed is `Ok` with a non-zero code; `Err` means it did not start.
    fn run(&self, cmd: &Cmd) -> Result<Output>;
}

/// Runs the program for real, with no stdin and the C locale.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, cmd: &Cmd) -> Result<Output> {
        let out = Command::new(&cmd.program)
            .args(&cmd.args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| Error::io(&cmd.program, e))?;
        Ok(Output {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// `Err` with the program's own message unless it exited with 0.
pub(crate) fn expect_success(cmd: &Cmd, out: &Output) -> Result<()> {
    if out.success() {
        return Ok(());
    }
    let code = match out.code {
        Some(code) => format!("exit {code}"),
        None => "killed by a signal".to_string(),
    };
    Err(crate::other(format!(
        "`{}` failed ({code}): {}",
        cmd.display(),
        out.message()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_message_prefers_stderr() {
        let out = Output {
            code: Some(5),
            stdout: "out\n".into(),
            stderr: "  err\n".into(),
        };
        assert_eq!(out.message(), "err");
        assert!(!out.success());
        let cmd = Cmd::new("/bin/launchctl", ["bootstrap", "gui/501"]);
        let err = expect_success(&cmd, &out).unwrap_err().to_string();
        assert_eq!(
            err,
            "`/bin/launchctl bootstrap gui/501` failed (exit 5): err"
        );
    }
}

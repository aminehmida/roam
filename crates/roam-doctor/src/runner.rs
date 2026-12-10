//! Running external commands (`glab auth status`, `mise ls`, …) behind a
//! trait, so checks are hermetic in tests.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// One command to run. Never goes through a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    /// Variables set on top of the inherited environment.
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
    pub timeout: Duration,
}

impl Cmd {
    pub fn new(program: &str, args: &[&str], timeout: Duration) -> Cmd {
        Cmd {
            program: program.to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: BTreeMap::new(),
            cwd: None,
            timeout,
        }
    }

    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Cmd {
        self.cwd = Some(dir.into());
        self
    }

    pub fn envs(mut self, env: &BTreeMap<String, String>) -> Cmd {
        self.env
            .extend(env.iter().map(|(k, v)| (k.clone(), v.clone())));
        self
    }

    /// `program arg arg`, for messages.
    pub fn display(&self) -> String {
        let mut out = self.program.clone();
        for arg in &self.args {
            out.push(' ');
            out.push_str(arg);
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// `None` when a signal ended the process.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RunError {
    #[error("not installed")]
    NotFound,
    #[error("timed out")]
    TimedOut,
    #[error("{0}")]
    Io(String),
}

pub trait CommandRunner: Send + Sync {
    fn run(&self, cmd: &Cmd) -> Result<Output, RunError>;
}

/// Runs real processes, with stdin closed.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, cmd: &Cmd) -> Result<Output, RunError> {
        let mut command = Command::new(&cmd.program);
        command
            .args(&cmd.args)
            .envs(&cmd.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = &cmd.cwd {
            command.current_dir(cwd);
        }
        let mut child = command.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => RunError::NotFound,
            _ => RunError::Io(e.to_string()),
        })?;
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let deadline = Instant::now() + cmd.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    // The reader threads are left to finish on their own: a
                    // grandchild may still hold the pipes open.
                    return Err(RunError::TimedOut);
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(15)),
                Err(e) => return Err(RunError::Io(e.to_string())),
            }
        };
        Ok(Output {
            code: status.code(),
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        })
    }
}

fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Split a command line from an adapter (`glab auth status`) into words.
/// Understands single quotes, double quotes and backslash escapes; there is
/// no variable expansion, globbing or piping.
pub fn split_command(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') if c == '\'' => quote = None,
            Some('\'') => word.push(c),
            Some(_) if c == '"' => quote = None,
            Some(_) if c == '\\' => word.push(chars.next().unwrap_or('\\')),
            Some(_) => word.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                in_word = true;
            }
            None if c == '\\' => {
                word.push(chars.next().unwrap_or('\\'));
                in_word = true;
            }
            None if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            None => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_words_and_quotes() {
        assert_eq!(
            split_command("glab auth status"),
            ["glab", "auth", "status"]
        );
        assert_eq!(
            split_command(r#"tool --dir "/a b/c" 'x y' a\ b """#),
            ["tool", "--dir", "/a b/c", "x y", "a b", ""]
        );
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn system_runner_reports_exit_code_missing_binary_and_timeout() {
        let runner = SystemRunner;
        let mut cmd = Cmd::new(
            "sh",
            &["-c", "echo $ROAM_T; exit 3"],
            Duration::from_secs(10),
        );
        cmd.env.insert("ROAM_T".into(), "hi".into());
        let out = runner.run(&cmd).unwrap();
        assert_eq!((out.code, out.stdout.trim()), (Some(3), "hi"));

        let missing = Cmd::new("roam-doctor-no-such-binary", &[], Duration::from_secs(1));
        assert_eq!(runner.run(&missing), Err(RunError::NotFound));

        let slow = Cmd::new("sleep", &["5"], Duration::from_millis(100));
        assert_eq!(runner.run(&slow), Err(RunError::TimedOut));
    }
}

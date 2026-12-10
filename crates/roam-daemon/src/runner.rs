//! Running other programs (`mise`, `<tool> --version`), injectable.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait Runner: Send + Sync {
    /// Run `program args…` in `cwd` (or the daemon's directory) and wait
    /// for it, at most `timeout`. An error means it could not be started
    /// or did not finish in time.
    fn run(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> std::io::Result<RunOutput>;
}

/// Runs the program found on `PATH`, without a terminal.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

impl Runner for SystemRunner {
    fn run(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> std::io::Result<RunOutput> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let mut child = command.spawn()?;
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("{program} did not finish in {}s", timeout.as_secs()),
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        Ok(RunOutput {
            success: status.success(),
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        })
    }
}

/// The version in the first line a `--version` call printed:
/// `2.1.335 (Claude Code)` → `2.1.335`, `syncthing v2.1.7 "…"` → `2.1.7`,
/// `codex-cli 0.63.0` → `0.63.0`. The whole line if no word looks like one.
pub fn parse_version(output: &str) -> Option<String> {
    let line = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    let word = line.split_whitespace().find_map(|word| {
        let word = word.strip_prefix('v').unwrap_or(word);
        let ok = word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.');
        ok.then(|| word.trim_end_matches([',', ';', ')']).to_string())
    });
    Some(word.unwrap_or_else(|| line.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_versions() {
        let v = |s: &str| parse_version(s).unwrap();
        assert_eq!(v("2.1.335 (Claude Code)\n"), "2.1.335");
        assert_eq!(v("syncthing v2.1.7 \"Hafnium Hornet\" (go1.25)"), "2.1.7");
        assert_eq!(v("codex-cli 0.63.0"), "0.63.0");
        assert_eq!(v("\n2026.11.3 macos-arm64 (2026-11-20)"), "2026.11.3");
        assert_eq!(v("nightly"), "nightly");
        assert_eq!(parse_version("  \n"), None);
    }

    #[test]
    fn system_runner_reports_missing_programs_and_timeouts() {
        let runner = SystemRunner;
        assert!(
            runner
                .run(None, "roam-no-such-program", &[], Duration::from_secs(1))
                .is_err()
        );
        let out = runner
            .run(
                None,
                "sh",
                &["-c", "echo hi; echo no >&2; exit 3"],
                Duration::from_secs(10),
            )
            .unwrap();
        assert_eq!(
            (out.success, out.stdout.as_str(), out.stderr.as_str()),
            (false, "hi\n", "no\n")
        );
        let slow = runner.run(None, "sh", &["-c", "sleep 5"], Duration::from_millis(50));
        assert_eq!(slow.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }
}

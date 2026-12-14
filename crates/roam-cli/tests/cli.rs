//! The built `roam` binary, run with `HOME` and `ROAM_HOME` in a temp dir
//! and a clean environment. No real home, Syncthing, launchd or keychain.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const ROAM: &str = env!("CARGO_BIN_EXE_roam");

struct Env {
    _tmp: tempfile::TempDir,
    home: PathBuf,
}

impl Env {
    fn new() -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap().join("h");
        std::fs::create_dir_all(&home).unwrap();
        Env { _tmp: tmp, home }
    }

    /// With this machine named, as `roam setup` would leave it.
    fn named(name: &str) -> Env {
        let env = Env::new();
        let local = env.home.join(".roam/local");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("machine"), format!("{name}\n")).unwrap();
        env
    }

    fn dir(&self, rel: &str) -> PathBuf {
        let dir = self.home.join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cmd(&self, dir: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(ROAM);
        cmd.args(args)
            .current_dir(dir)
            .env_clear()
            .env("HOME", &self.home)
            .env("ROAM_HOME", self.home.join(".roam"))
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/zsh")
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        self.cmd(dir, args).output().unwrap()
    }

    /// Run, expect success, return stdout.
    fn ok(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.run(dir, args);
        assert!(
            out.status.success(),
            "roam {args:?} failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn git_init(dir: &Path) {
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .env("HOME", dir)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn version_and_help() {
    let env = Env::new();
    assert_eq!(env.ok(&env.home, &["--version"]).trim(), "roam 0.1.0");
    assert!(env.ok(&env.home, &["help"]).contains("roam <command>"));
    let out = env.run(&env.home, &["nope"]);
    assert_eq!(out.status.code(), Some(2));
    let out = env.run(&env.home, &["pair"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("v0.2"));
}

#[test]
fn init_use_which_env_run() {
    let env = Env::named("laptop");
    std::fs::create_dir_all(env.home.join(".config/gh")).unwrap();
    std::fs::write(env.home.join(".config/gh/config.yml"), "editor: vim\n").unwrap();
    let repo = env.dir("src/mytool");
    git_init(&repo);

    let out = env.ok(&repo, &["init"]);
    assert!(out.contains("✓ mytool is now a context (repo)"), "{out}");
    let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains(".roam/"), "{exclude}");
    // Registered for the reconciler.
    assert_eq!(
        std::fs::read_dir(env.home.join(".roam/contexts"))
            .unwrap()
            .count(),
        1
    );

    let out = env.ok(&repo, &["use", "gh", "--inherit", "config.yml"]);
    assert!(
        out.contains("✓ gh in mytool now uses its own profile: ~/src/mytool/.roam/gh (new)"),
        "{out}"
    );
    assert!(
        out.contains("config.yml shared with your usual config"),
        "{out}"
    );
    assert!(out.contains("roam login gh"), "own login, so log in: {out}");
    assert!(repo.join(".roam/gh/config.yml").is_symlink());

    let sub = env.dir("src/mytool/sub");
    let out = env.ok(&sub, &["which", "gh"]);
    assert_eq!(
        out,
        "gh → mytool's profile (~/src/mytool/.roam/gh)\n  mytool  ✓ sets its own   ← used\n  ~       your usual config\nroam login gh: log in with this profile, once per machine\n"
    );
    let out = env.ok(&env.home, &["which", "gh"]);
    assert!(out.starts_with("gh → your usual config"), "{out}");

    let out = env.ok(&sub, &["env"]);
    assert_eq!(out, "GH_CONFIG_DIR=~/src/mytool/.roam/gh\n");
    let out = env.ok(&sub, &["env", "--export"]);
    assert!(out.contains(&format!(
        "export GH_CONFIG_DIR='{}'",
        repo.join(".roam/gh").display()
    )));

    // run: the profile, GIT_OPTIONAL_LOCKS and the override reach the child.
    let out = env.ok(&sub, &["run", "env"]);
    assert!(
        out.contains(&format!(
            "GH_CONFIG_DIR={}",
            repo.join(".roam/gh").display()
        )),
        "{out}"
    );
    assert!(out.contains("GIT_OPTIONAL_LOCKS=0"), "{out}");
    let out = env.ok(&sub, &["run", "--as", "gh=default", "env"]);
    assert!(!out.contains("GH_CONFIG_DIR="), "{out}");
    assert!(out.contains("ROAM_AS=gh=default"), "{out}");
    let out = env.ok(&sub, &["exec", "--", "sh", "-c", "echo $GH_CONFIG_DIR"]);
    assert_eq!(out.trim(), repo.join(".roam/gh").display().to_string());

    // A missing program is exit 127, like a shell.
    let out = env.run(&sub, &["exec", "--", "no-such-program-roam"]);
    assert_eq!(out.status.code(), Some(127));

    // A profile folder with something in it (a login) stays.
    std::fs::write(repo.join(".roam/gh/hosts.yml"), "github.com: {}\n").unwrap();
    let out = env.ok(&repo, &["unuse", "gh"]);
    assert!(
        out.contains("✓ gh in mytool: back to your usual config (its folder stays at .roam/gh)"),
        "{out}"
    );
    assert!(
        repo.join(".roam/gh/hosts.yml").is_file(),
        "the profile folder stays"
    );
    assert_eq!(env.ok(&sub, &["env"]), "");
    // An empty one, made by `roam use` and never used, goes.
    env.ok(&repo, &["use", "glab"]);
    let out = env.ok(&repo, &["unuse", "glab"]);
    assert!(
        out.contains("✓ glab in mytool: back to your usual config (.roam/glab was empty: removed)"),
        "{out}"
    );
    assert!(!repo.join(".roam/glab").exists());

    // An unknown tool is refused, and nothing is written.
    let before = std::fs::read_to_string(repo.join(".roam/roam.toml")).unwrap();
    let out = env.run(&repo, &["use", "gh-cli"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("roam has no adapter for \"gh-cli\". Did you mean gh?"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join(".roam/roam.toml")).unwrap(),
        before
    );
    assert!(!repo.join(".roam/gh-cli").exists());

    let out = env.ok(&repo, &["ls"]);
    assert!(
        out.contains("mytool") && out.contains("this machine only"),
        "{out}"
    );
}

#[test]
fn ls_without_daemon_or_machine_name_lists_contexts_on_disk() {
    let env = Env::new();
    let acme = env.dir("src/acme");
    let out = env.ok(&acme, &["init"]);
    assert!(out.contains("not registered for sync"), "{out}");
    let api = env.dir("src/acme/api");
    env.ok(&api, &["init"]);
    env.ok(&api, &["use", "gh"]);
    assert!(
        !env.home.join(".roam/contexts").exists(),
        "nothing registered"
    );

    let out = env.ok(&api, &["ls"]);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("context"), "{out}");
    assert!(lines[1].starts_with("~ "), "{out}");
    let acme_line = lines.iter().find(|l| l.starts_with("acme")).expect(&out);
    assert!(
        acme_line.contains("~/src/acme") && acme_line.contains("not registered"),
        "{out}"
    );
    let api_line = lines.iter().find(|l| l.starts_with("  api")).expect(&out);
    assert!(
        api_line.contains("not registered") && api_line.contains("gh"),
        "{out}"
    );
    assert!(out.contains("roam setup, then roam init in each"), "{out}");

    // Elsewhere, only what is above that directory.
    let out = env.ok(&env.dir("src/other"), &["ls"]);
    assert!(
        !out.contains("acme") && !out.contains("not registered"),
        "{out}"
    );
}

#[test]
fn use_outside_a_context_says_init() {
    let env = Env::named("laptop");
    let dir = env.dir("src/loose");
    let out = env.run(&dir, &["use", "gh"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("roam init"), "{}", stderr(&out));
}

#[test]
fn hook_env_diff_across_two_directories() {
    let env = Env::named("laptop");
    let acme = env.dir("src/acme");
    env.ok(&acme, &["init"]);
    env.ok(&acme, &["use", "glab"]);
    let other = env.dir("src/other");
    // The hook as a shell runs it: eval the output, change directory, again.
    let script = format!(
        r#"cd '{acme}'
eval "$('{roam}' hook-env bash)"
echo "in=$GLAB_CONFIG_DIR locks=$GIT_OPTIONAL_LOCKS"
export GLAB_CONFIG_DIR_SEEN=1
cd '{other}'
out=$('{roam}' hook-env bash)
echo "$out"
eval "$out"
echo "out=${{GLAB_CONFIG_DIR-unset}} state=${{__ROAM_STATE-unset}}"
cd '{other}'
echo "again=[$('{roam}' hook-env bash)]"
"#,
        acme = acme.display(),
        other = other.display(),
        roam = ROAM
    );
    let out = Command::new("/bin/bash")
        .args(["-c", &script])
        .env_clear()
        .env("HOME", &env.home)
        .env("ROAM_HOME", env.home.join(".roam"))
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}{}", stderr(&out));
    assert!(
        text.contains(&format!("in={} locks=0", acme.join(".roam/glab").display())),
        "{text}"
    );
    assert!(text.contains("unset GLAB_CONFIG_DIR;"), "{text}");
    assert!(text.contains("out=unset state=unset"), "{text}");
    // Inside a synced folder git's optional locks are off, and only there.
    assert!(text.contains("unset GIT_OPTIONAL_LOCKS;"), "{text}");
    assert!(
        text.contains("again=[]"),
        "nothing to do the second time: {text}"
    );

    // A value the user had before entering comes back on leaving.
    let script = format!(
        r#"export GLAB_CONFIG_DIR=/mine
cd '{acme}'; eval "$('{roam}' hook-env bash)"; echo "in=$GLAB_CONFIG_DIR"
cd '{other}'; eval "$('{roam}' hook-env bash)"; echo "out=$GLAB_CONFIG_DIR""#,
        acme = acme.display(),
        other = other.display(),
        roam = ROAM
    );
    let out = Command::new("/bin/bash")
        .args(["--noprofile", "--norc", "-c", &script])
        .env_clear()
        .env("HOME", &env.home)
        .env("ROAM_HOME", env.home.join(".roam"))
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("out=/mine"), "{text}{}", stderr(&out));
}

#[test]
fn hook_prints_the_script() {
    let env = Env::new();
    let out = env.ok(&env.home, &["hook", "zsh"]);
    assert!(
        out.contains("hook-env zsh") && out.contains("precmd_functions"),
        "{out}"
    );
    assert!(!env.run(&env.home, &["hook", "tcsh"]).status.success());
}

#[test]
fn adapter_new_check_ls() {
    let env = Env::new();
    let out = env.ok(&env.home, &["adapter", "new", "k9s"]);
    assert!(out.contains("✓ created ~/.roam/adapters/k9s.toml"), "{out}");
    assert!(
        !env.run(&env.home, &["adapter", "new", "k9s"])
            .status
            .success()
    );

    let file = env.home.join(".roam/adapters/k9s.toml");
    std::fs::write(
        &file,
        "[tool.k9s]\nenv = { K9S_CONFIG_DIR = \"{home}\" }\nsecret = [\"config\"]\n",
    )
    .unwrap();
    let out = env.ok(&env.home, &["adapter", "check", "k9s"]);
    assert_eq!(out, "✓ k9s: env K9S_CONFIG_DIR · secret: config\n");
    assert!(
        env.ok(&env.home, &["adapter", "ls"])
            .contains("~/.roam/adapters/k9s.toml")
    );
    assert!(
        env.ok(&env.home, &["adapter", "check", "gh"])
            .contains("(built-in)")
    );

    std::fs::write(&file, "[tool.k9s]\nenv = { K9S_CONFIG_DIR = \"{nope}\" }\n").unwrap();
    let out = env.run(&env.home, &["adapter", "check"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("✗ k9s"));
}

/// Argo CD's login needs the server: `roam login argocd <server> …` hands
/// what follows the tool to `argocd login`, with the folder's profile.
#[test]
fn login_hands_its_arguments_to_the_tool() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::named("laptop");
    let work = env.dir("src/work");
    env.ok(&work, &["init"]);
    let out = env.ok(&work, &["use", "argocd"]);
    assert!(out.contains("~/src/work/.roam/argocd"), "{out}");

    let bin = env.dir("bin");
    let fake = bin.join("argocd");
    std::fs::write(
        &fake,
        "#!/bin/sh\necho \"config=$ARGOCD_CONFIG_DIR args=$*\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());

    let login = |args: &[&str]| {
        let out = env.cmd(&work, args).env("PATH", &path).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        String::from_utf8(out.stdout).unwrap()
    };
    let out = login(&[
        "login",
        "argocd",
        "argocd.example.com",
        "--sso",
        "--grpc-web",
    ]);
    assert!(
        out.contains("→ argocd login argocd.example.com --sso --grpc-web (profile:"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "config={} args=login argocd.example.com --sso --grpc-web",
            work.join(".roam/argocd").display()
        )),
        "{out}"
    );
    assert!(
        out.contains("saved: next time, roam login argocd is enough"),
        "{out}"
    );
    let toml = std::fs::read_to_string(work.join(".roam/roam.toml")).unwrap();
    let saved: toml::Value = toml::from_str(&toml).unwrap();
    assert_eq!(
        saved["tools"]["argocd"]["login_args"],
        toml::Value::try_from(["argocd.example.com", "--sso", "--grpc-web"]).unwrap(),
        "{toml}"
    );

    // Without arguments, the saved ones; saying them again saves nothing.
    let out = login(&["login", "argocd"]);
    assert!(
        out.contains("args=login argocd.example.com --sso --grpc-web\n"),
        "{out}"
    );
    let out = login(&[
        "login",
        "argocd",
        "argocd.example.com",
        "--sso",
        "--grpc-web",
    ]);
    assert!(!out.contains("saved"), "{out}");
    // `roam use` again keeps them.
    env.ok(&work, &["use", "argocd"]);
    let out = login(&["login", "argocd"]);
    assert!(out.contains("args=login argocd.example.com"), "{out}");

    // --yes stays roam's; after -- it is the tool's. New arguments replace
    // the saved ones.
    let out = login(&["login", "argocd", "--yes", "srv"]);
    assert!(out.contains("args=login srv\n"), "{out}");
    let out = login(&["login", "argocd", "--", "srv", "-y"]);
    assert!(out.contains("args=login srv -y\n"), "{out}");
    let out = login(&["login", "argocd"]);
    assert!(out.contains("args=login srv -y\n"), "{out}");

    // A password never lands in roam.toml, which syncs.
    let out = login(&["login", "argocd", "srv", "--password", "hunter2"]);
    assert!(
        out.contains("not saved: the arguments look like they carry a secret"),
        "{out}"
    );
    let toml = std::fs::read_to_string(work.join(".roam/roam.toml")).unwrap();
    assert!(!toml.contains("hunter2"), "{toml}");

    // Outside every declaration nothing is saved.
    let elsewhere = env.dir("src/other");
    let out = env
        .cmd(&elsewhere, &["login", "argocd", "x"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("saved"));
    assert!(!env.home.join(".roam/roam.toml").exists());
}

/// Found on a real machine: `roam conflicts diff 4 | head` panicked with
/// "failed printing to stdout: Broken pipe". It ends quietly, like `cat`.
#[test]
fn a_closed_pipe_ends_roam_quietly() {
    use std::os::unix::process::ExitStatusExt;
    let env = Env::named("laptop");
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = env
        .cmd(&env.home, &["help"])
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    // Ended by SIGPIPE, as `cat` is: not a panic (exit 101).
    const SIGPIPE: i32 = 13;
    assert_eq!(out.status.signal(), Some(SIGPIPE), "{out:?}");
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn conflicts_on_a_prepared_store() {
    let env = Env::named("laptop");
    let acme = env.dir("src/acme");
    let current = acme.join("NOTES.md");
    std::fs::write(&current, "desktop line\n").unwrap();
    let store = env.dir(".roam/conflicts");
    let saved = env.dir(".roam/conflicts/2026-12-03/acme").join("NOTES.md");
    std::fs::write(&saved, "laptop line\n").unwrap();
    let index = serde_json::json!({
        "version": 1,
        "next_id": 2,
        "records": [{
            "id": 1,
            "kind": "other",
            "sync_root": acme,
            "path": "NOTES.md",
            "display": "acme/NOTES.md",
            "current": current,
            "conflict_file": acme.join("NOTES.sync-conflict-20261203-180200-LAPTOP1.md"),
            "saved": saved,
            "resolution": "newest_kept",
            "current_from": { "side": "theirs", "machine": "desktop" },
            "saved_from": { "side": "mine", "machine": "laptop" },
            "conflict_stamp": "20261203-180200",
            "detected_at": 1_700_000_000,
            "state": "open"
        }]
    });
    std::fs::write(store.join("index.json"), index.to_string()).unwrap();

    let out = env.ok(&acme, &["conflicts"]);
    // The date is Syncthing's stamp; the year shows once it is not this one.
    let first = out.lines().next().unwrap();
    assert!(first.starts_with("1  acme/NOTES.md  3 Dec "), "{out}");
    assert!(
        first.ends_with("18:02  desktop's newer kept, yours saved"),
        "{out}"
    );
    // What to do about it.
    assert!(out.contains("  roam conflicts diff 1 "), "{out}");
    assert!(out.contains("  roam conflicts done 1 "), "{out}");
    assert!(out.contains("  roam conflicts take 1 --saved "), "{out}");
    let out = env.ok(&acme, &["conflicts", "diff", "1"]);
    assert!(
        out.contains("-laptop line") && out.contains("+desktop line"),
        "{out}"
    );
    let out = env.run(&acme, &["conflicts", "take", "1"]);
    assert_eq!(out.status.code(), Some(2), "a side is required");
    let out = env.ok(&acme, &["conflicts", "take", "1", "--mine"]);
    assert!(
        out.contains("✓ 1 acme/NOTES.md: your version in place"),
        "{out}"
    );
    assert_eq!(std::fs::read_to_string(&current).unwrap(), "laptop line\n");
    assert_eq!(env.ok(&acme, &["conflicts"]), "✓ no conflicts to review\n");
    assert!(env.ok(&acme, &["conflicts", "--all"]).contains("(done)"));
    let out = env.run(&acme, &["conflicts", "done", "7"]);
    assert!(stderr(&out).contains("no conflict numbered 7"));
}

#[test]
fn daemon_commands_say_how_to_start_it() {
    let env = Env::named("laptop");
    for args in [&["status"][..], &["handoff"][..]] {
        let out = env.run(&env.home, args);
        assert!(!out.status.success());
        assert!(
            stderr(&out).contains("daemon not running: roam setup, or roam daemon"),
            "{args:?}: {}",
            stderr(&out)
        );
    }
    // The hot paths fail open, quietly.
    let mut child = env
        .cmd(&env.home, &["statusline"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let json = format!(
        "{{\"workspace\":{{\"current_dir\":\"{}\"}}}}",
        env.home.display()
    );
    child
        .stdin
        .take()
        .unwrap()
        .write_all(json.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "⚠ roam off");

    let mut child = env
        .cmd(&env.home, &["agent-hook", "claude", "user-prompt-submit"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let json = format!(
        "{{\"session_id\":\"abc\",\"cwd\":\"{}\"}}",
        env.home.display()
    );
    child
        .stdin
        .take()
        .unwrap()
        .write_all(json.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty(), "the prompt goes through");
}

#[test]
fn setup_without_syncthing_says_how_to_install_it() {
    let env = Env::new();
    let out = env.run(&env.home, &["setup", "--yes"]);
    assert!(!out.status.success());
    let hint = if cfg!(target_os = "macos") {
        "brew install syncthing"
    } else {
        "systemctl --user enable --now syncthing"
    };
    let text = stderr(&out);
    assert!(
        text.contains("Syncthing not found") && text.contains(hint),
        "{text}"
    );
    assert!(
        !env.home.join(".roam/local/machine").exists(),
        "nothing changed"
    );
}

// ------------------------------------------------- daemon with a fake Syncthing

mod fake_syncthing {
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    pub const ME: &str = "AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA";

    #[derive(Default)]
    pub struct State {
        pub folders: BTreeMap<String, Value>,
        pub devices: BTreeMap<String, Value>,
        pub ignores: BTreeMap<String, Value>,
        pub requests: Vec<String>,
    }

    pub fn start(home: String) -> (String, Arc<Mutex<State>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = Arc::clone(&shared);
                let home = home.clone();
                std::thread::spawn(move || serve(stream, &state, &home));
            }
        });
        (url, state)
    }

    fn serve(mut stream: TcpStream, state: &Mutex<State>, home: &str) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return;
        }
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let target = parts.next().unwrap_or_default().to_string();
        let mut length = 0;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0; length];
        let _ = reader.read_exact(&mut body);
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let param = |key: &str| {
            query
                .split('&')
                .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
                .unwrap_or_default()
                .to_string()
        };
        let (status, answer) = {
            let mut st = state.lock().unwrap();
            st.requests.push(format!("{method} {path}"));
            route(&mut st, &method, path, &param("folder"), body, home)
        };
        if path == "/rest/events" {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        let text = answer.to_string();
        let reply = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
            text.len()
        );
        let _ = stream.write_all(reply.as_bytes());
    }

    fn route(
        st: &mut State,
        method: &str,
        path: &str,
        folder: &str,
        body: Value,
        home: &str,
    ) -> (u16, Value) {
        let id = |prefix: &str| path.strip_prefix(prefix).map(str::to_string);
        match (method, path) {
            ("GET", "/rest/system/status") => (200, json!({ "myID": ME, "tilde": home })),
            ("GET", "/rest/system/ping") => (200, json!({ "ping": "pong" })),
            ("GET", "/rest/noauth/health") => (200, json!({ "status": "OK" })),
            ("GET", "/rest/system/version") => (200, json!({ "version": "v2.0.0" })),
            ("GET", "/rest/config/options") => (200, json!({ "reconnectionIntervalS": 60 })),
            ("PATCH", "/rest/config/options") => (200, json!({})),
            ("GET", "/rest/config/folders") => {
                (200, Value::Array(st.folders.values().cloned().collect()))
            }
            ("POST", "/rest/config/folders") => {
                let key = body["id"].as_str().unwrap_or_default().to_string();
                st.folders.insert(key, body);
                (200, json!({}))
            }
            ("GET", "/rest/config/devices") => {
                (200, Value::Array(st.devices.values().cloned().collect()))
            }
            ("POST", "/rest/config/devices") => {
                let key = body["deviceID"].as_str().unwrap_or_default().to_string();
                st.devices.insert(key, body);
                (200, json!({}))
            }
            ("GET", "/rest/system/connections") => (200, json!({ "connections": {} })),
            ("GET", "/rest/stats/device") => (200, json!({})),
            ("GET", "/rest/db/ignores") => {
                (200, json!({ "ignore": st.ignores.get(folder).cloned() }))
            }
            ("POST", "/rest/db/ignores") => {
                st.ignores
                    .insert(folder.to_string(), body["ignore"].clone());
                (200, json!({}))
            }
            ("GET", "/rest/db/status") => (
                200,
                json!({ "needTotalItems": 0, "needBytes": 0, "state": "idle", "errors": 0 }),
            ),
            ("GET", "/rest/db/completion") => (
                200,
                json!({ "completion": 100.0, "needItems": 0, "needDeletes": 0, "needBytes": 0 }),
            ),
            ("POST", "/rest/db/scan") => (200, json!({})),
            ("GET", "/rest/events") => (200, json!([])),
            ("GET", p) if p.starts_with("/rest/cluster/pending/") => (200, json!({})),
            _ => {
                if let Some(key) = id("/rest/config/folders/") {
                    return match method {
                        "GET" => st
                            .folders
                            .get(&key)
                            .cloned()
                            .map_or((404, json!("no such folder")), |f| (200, f)),
                        "PUT" | "PATCH" => {
                            st.folders.insert(key, body);
                            (200, json!({}))
                        }
                        "DELETE" => {
                            st.folders.remove(&key);
                            (200, json!({}))
                        }
                        _ => (404, json!("?")),
                    };
                }
                if let Some(key) = id("/rest/config/devices/") {
                    return match method {
                        "GET" => st
                            .devices
                            .get(&key)
                            .cloned()
                            .map_or((404, json!("no such device")), |d| (200, d)),
                        "PUT" | "PATCH" => {
                            st.devices.insert(key, body);
                            (200, json!({}))
                        }
                        _ => (404, json!("?")),
                    };
                }
                (404, json!("not found"))
            }
        }
    }
}

#[test]
fn daemon_against_a_fake_syncthing() {
    use std::io::{BufRead, BufReader, Write};
    use std::time::{Duration, Instant};

    let env = Env::named("laptop");
    let peer = "BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB";
    std::fs::write(
        env.home.join(".roam/roam.toml"),
        format!(
            "[machines]\nlaptop = {{ syncthing = \"{}\" }}\ndesktop = {{ syncthing = \"{peer}\" }}\n",
            fake_syncthing::ME
        ),
    )
    .unwrap();
    let acme = env.dir("src/acme");
    env.ok(&acme, &["init"]);
    let out = env.ok(&acme, &["share", "desktop"]);
    assert!(out.contains("✓ acme also lives on desktop"), "{out}");
    assert!(out.contains("daemon not running"), "{out}");

    let (url, state) = fake_syncthing::start(env.home.display().to_string());
    let mut daemon = env
        .cmd(&env.home, &["daemon"])
        .env("ROAM_SYNCTHING_URL", &url)
        .env("ROAM_SYNCTHING_API_KEY", "test-key")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let socket = env.home.join(".roam/local/daemon.sock");
    let deadline = Instant::now() + Duration::from_secs(20);
    let acme_id = roam_core::transport::folder_id(&acme);
    // The daemon reconciles: the context becomes a Syncthing folder shared
    // with the desktop, and `roam status` there shows the desktop.
    let status = loop {
        let shared = state
            .lock()
            .unwrap()
            .folders
            .get(&acme_id)
            .is_some_and(|f| {
                f["devices"]
                    .as_array()
                    .is_some_and(|d| d.iter().any(|d| d["deviceID"] == peer))
            });
        if socket.exists() && shared {
            let out = env.run(&acme, &["status"]);
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            if out.status.success() && text.contains("desktop") && !text.contains("unknown yet") {
                break text;
            }
        }
        if Instant::now() > deadline || daemon.try_wait().unwrap().is_some() {
            let _ = daemon.kill();
            let out = daemon.wait_with_output().unwrap();
            panic!(
                "daemon did not reconcile: {:?}\n{}",
                state.lock().unwrap().requests,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(status.contains("desktop"), "{status}");
    assert!(
        state.lock().unwrap().devices.contains_key(peer),
        "the peer device was added"
    );

    let out = env.ok(&env.home, &["status"]);
    assert!(out.contains("folder") && out.contains("acme"), "{out}");
    let out = env.ok(&env.home, &["ls"]);
    assert!(out.contains("laptop, desktop"), "{out}");
    let out = env.ok(&env.home, &["log"]);
    assert!(
        out.lines()
            .any(|l| l.contains("roam") && l.ends_with("started")),
        "{out}"
    );
    assert!(!out.contains("BBBBBBB"), "no device ID: {out}");

    // The hooks against a live daemon: session start asks for a mise
    // install (acme has no mise config) and lets the session through.
    let piped = |args: &[&str], input: String| {
        use std::io::Write;
        let mut child = env
            .cmd(&acme, args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let input = format!(
        "{{\"session_id\":\"s1\",\"cwd\":\"{}\",\"workspace\":{{\"current_dir\":\"{}\"}}}}",
        acme.display(),
        acme.display()
    );
    let out = piped(&["agent-hook", "claude", "session-start"], input.clone());
    assert!(out.status.success(), "{}", stderr(&out));
    let out = piped(&["statusline"], input);
    assert!(out.status.success());
    let line = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(!line.is_empty() && line != "⚠ roam off", "{line}");

    // A second daemon on the same socket refuses to start.
    let second = env
        .cmd(&env.home, &["daemon"])
        .env("ROAM_SYNCTHING_URL", &url)
        .env("ROAM_SYNCTHING_API_KEY", "test-key")
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(stderr(&second).contains("already running"));

    // Shut it down through the API.
    let mut stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    stream
        .write_all(b"{\"v\":1,\"request\":{\"type\":\"shutdown\"}}\n")
        .unwrap();
    let mut answer = String::new();
    BufReader::new(&stream).read_line(&mut answer).unwrap();
    assert!(answer.contains("shutting_down"), "{answer}");
    let deadline = Instant::now() + Duration::from_secs(40);
    while daemon.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = daemon.kill();
            panic!("daemon did not stop");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

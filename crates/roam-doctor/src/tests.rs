//! End-to-end tests of the local checks, the table and `--fix`, against a
//! temp home, a fake platform, a fake runner and the fake transport.

use crate::checks::{Doctor, FIX_COMMAND, Options, SLEEP_FIX, TransportProbe};
use crate::fake::{FakePlatform, FakeRunner};
use crate::runner::{Output, RunError};
use crate::table::{Mark, RenderOptions, Table};
use crate::{Error, keys};
use roam_core::config::{self, ContextConfig, ControlConfig, MachineEntry, ToolDecl};
use roam_core::platform::{Battery, SERVICE_LABEL};
use roam_core::state::{Handoff, MachineState};
use roam_core::transport::Transport;
use roam_core::{Layout, paths};
use roam_reconcile::fake::FakeTransport;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const NOW: i64 = 1_800_000_000;
const TOKEN: &str = "gho_0123456789abcdefghijABCDEFGHIJ012345";

#[derive(Debug, Default)]
struct Mise {
    untrusted: bool,
    missing: usize,
}

struct Fixture {
    _tmp: tempfile::TempDir,
    layout: Layout,
    acme: PathBuf,
    mytool: PathBuf,
    platform: FakePlatform,
    runner: FakeRunner,
    transport: FakeTransport,
    mise: Arc<Mutex<Mise>>,
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn context(layout: &Layout, root: &Path, machines: &[&str], tools: &[&str]) {
    let cfg = ContextConfig {
        machines: machines.iter().map(|m| m.to_string()).collect(),
        exclude: Vec::new(),
        tools: tools
            .iter()
            .map(|t| (t.to_string(), ToolDecl::default()))
            .collect(),
    };
    config::save(&paths::context_config(root), &cfg).unwrap();
    roam_reconcile::registry::register(layout, "laptop", root).unwrap();
}

impl Fixture {
    /// Two machines; `acme` (workspace: glab, gh, git, claude; a mise
    /// config) and `mytool` (repo: gh). Everything healthy.
    fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let layout = Layout::under(&home);
        let mut control = ControlConfig::default();
        for (name, device) in [("laptop", "DEV-LAPTOP"), ("desktop", "DEV-DESKTOP")] {
            control.machines.insert(
                name.to_string(),
                MachineEntry {
                    syncthing: device.to_string(),
                },
            );
        }
        layout.save_control(&control).unwrap();
        layout.set_machine_name("laptop").unwrap();

        let acme = home.join("src/acme");
        let mytool = home.join("src/mytool");
        std::fs::create_dir_all(mytool.join(".git/info")).unwrap();
        context(
            &layout,
            &acme,
            &["laptop", "desktop"],
            &["claude", "gh", "git", "glab"],
        );
        context(&layout, &mytool, &["laptop", "desktop"], &["gh"]);
        write(&acme.join("mise.toml"), "[tools]\njq = \"1.7\"\n");
        write(
            &acme.join(".roam/git/config"),
            "[user]\n\tname = Me\n\temail = me@acme.test\n",
        );
        for dir in [".roam/claude", ".roam/gh", ".roam/glab"] {
            std::fs::create_dir_all(acme.join(dir)).unwrap();
        }
        std::fs::create_dir_all(mytool.join(".roam/gh")).unwrap();
        write(&mytool.join(".git/info/exclude"), "# local\n.roam/\n");

        // git wiring as `roam use git` leaves it.
        let contexts: Vec<_> = [&acme, &mytool]
            .iter()
            .map(|root| roam_core::Context::load(root).unwrap().unwrap())
            .collect();
        let includes = roam_profiles::git::includes(&contexts, &layout).unwrap();
        roam_profiles::git::write_gitconfig(&layout.managed_gitconfig(), &includes).unwrap();
        write(&home.join(".gitconfig"), "[user]\n\tname = Me\n");
        roam_profiles::git::ensure_include(&home.join(".gitconfig"), &layout.managed_gitconfig())
            .unwrap();
        write(
            &home.join(".zshrc"),
            "# my shell\neval \"$(roam hook zsh)\"\n",
        );

        let transport = FakeTransport::new("DEV-LAPTOP");
        roam_reconcile::reconcile(&layout, Vec::new(), Vec::new(), &transport, false).unwrap();

        let platform = FakePlatform::new();
        platform.with(|s| {
            s.service.installed = true;
            s.service.running = true;
            s.service.starts_at_login = true;
            s.login_items.insert("syncthing".to_string(), true);
        });

        let runner = FakeRunner::new();
        runner.on_prefix("gh auth status", 0, "", "");
        runner.on_prefix("glab auth status", 0, "", "");
        runner.on_prefix("claude auth status", 0, "", "");
        runner.on_prefix("claude --version", 0, "2.1.335 (Claude Code)\n", "");
        runner.on_prefix(
            "mise --version",
            0,
            "2026.5.7 macos-arm64 (2026-05-13)\n",
            "",
        );
        let mise = Arc::new(Mutex::new(Mise::default()));
        let state = mise.clone();
        runner.on(move |cmd| {
            if cmd.program != "mise" {
                return None;
            }
            let mut mise = state.lock().unwrap();
            let args: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
            let ok = |stdout: String| {
                Some(Ok(Output {
                    code: Some(0),
                    stdout,
                    stderr: String::new(),
                }))
            };
            match args.as_slice() {
                ["trust", "--show"] => {
                    let cwd = cmd.cwd.clone().unwrap();
                    let status = if mise.untrusted {
                        "untrusted"
                    } else {
                        "trusted"
                    };
                    // The home line is a parent: none of roam's business.
                    ok(format!("{}: {status}\n~: untrusted\n", cwd.display()))
                }
                ["trust"] => {
                    mise.untrusted = false;
                    ok(String::new())
                }
                ["ls", "--current", "--missing", "--json"] => {
                    let items: Vec<String> = (0..mise.missing)
                        .map(|i| format!(r#"{{"version":"1.{i}","installed":false}}"#))
                        .collect();
                    ok(format!(r#"{{"jq":[{}]}}"#, items.join(",")))
                }
                ["install"] => {
                    mise.missing = 0;
                    ok(String::new())
                }
                _ => None,
            }
        });

        Fixture {
            _tmp: tmp,
            layout,
            acme,
            mytool,
            platform,
            runner,
            transport,
            mise,
        }
    }

    fn options(&self) -> Options {
        let mut options = Options::new(&self.layout, NOW);
        options.shell_rc = Some(self.layout.home.join(".zshrc"));
        options.shell_env = Some(BTreeMap::from([(
            "GIT_OPTIONAL_LOCKS".to_string(),
            "0".to_string(),
        )]));
        options.roam_exe = PathBuf::from("/opt/roam/bin/roam");
        options
    }

    fn doctor(&self) -> Doctor<'_> {
        self.doctor_with(self.options())
    }

    fn doctor_with(&self, options: Options) -> Doctor<'_> {
        Doctor::new(
            &self.layout,
            &self.platform,
            &self.runner,
            TransportProbe::Reachable {
                transport: &self.transport,
                version: Some("v2.1.7".to_string()),
            },
            options,
        )
    }

    fn key(&self, name: &str, ctx: &Path, tool: Option<&str>) -> String {
        keys::scoped(name, ctx, tool)
    }
}

fn failing(report: &crate::LocalReport) -> Vec<&str> {
    report
        .checks
        .iter()
        .filter(|(_, c)| !c.ok)
        .map(|(k, _)| k.as_str())
        .collect()
}

#[test]
fn a_healthy_machine_passes_every_check_and_stores_them() {
    let f = Fixture::new();
    // Fields the doctor does not own must survive.
    let mut before = MachineState {
        machine: "laptop".to_string(),
        updated: 5,
        ..MachineState::default()
    };
    before.handoff = Some(Handoff {
        at: 4,
        peers: vec!["desktop".to_string()],
        reason: "sleep".to_string(),
    });
    // A version the daemon found and this run doesn't (a tool off the
    // PATH of an SSH session), and one this run replaces.
    before
        .versions
        .insert("codex".to_string(), "0.9.0".to_string());
    before
        .versions
        .insert("claude".to_string(), "2.1.300".to_string());
    before.checks.insert(
        "stale-check".to_string(),
        roam_core::state::Check {
            ok: false,
            detail: String::new(),
            fix: None,
            unknown: false,
        },
    );
    f.layout.save_machine_state(&before).unwrap();

    let report = f.doctor().run_and_save().unwrap();
    assert_eq!(failing(&report), Vec::<&str>::new(), "{report:#?}");
    assert_eq!(report.warnings, Vec::<String>::new());
    assert!(report.healthy());

    let logins: Vec<(&str, bool)> = report
        .logins
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    let acme = f.acme.display().to_string();
    let mytool = f.mytool.display().to_string();
    assert_eq!(
        logins,
        [
            (format!("{acme}#claude").as_str(), true),
            (format!("{acme}#gh").as_str(), true),
            (format!("{acme}#glab").as_str(), true),
            (format!("{mytool}#gh").as_str(), true),
        ]
    );
    assert_eq!(report.versions["syncthing"], "2.1.7");
    assert_eq!(report.versions["mise"], "2026.5.7");
    assert_eq!(report.versions["claude"], "2.1.335");
    assert!(report.versions.contains_key("roam"));
    // codex is not installed: no version, no failure.
    assert!(!report.versions.contains_key("codex"));

    for key in [
        keys::TRANSPORT,
        keys::TRANSPORT_LOGIN,
        keys::SLEEP,
        keys::SERVICE,
        keys::SHELL_HOOK,
        keys::GIT_INCLUDE,
        keys::MISE,
        keys::IGNORES,
        keys::FOLDERS,
        keys::CONFLICTS,
        keys::GIT_OPTIONAL_LOCKS,
    ] {
        assert!(report.checks.contains_key(key), "missing {key}");
    }
    for key in [
        f.key(keys::GIT_IDENTITY, &f.acme, None),
        f.key(keys::MISE_TRUST, &f.acme, None),
        f.key(keys::MISE_TOOLS, &f.acme, None),
        f.key(keys::SECRETS, &f.acme, Some("gh")),
        f.key(keys::RETENTION, &f.acme, Some("claude")),
        f.key(keys::GIT_EXCLUDE, &f.mytool, None),
    ] {
        assert!(report.checks.contains_key(&key), "missing {key}");
    }
    assert_eq!(
        report.checks[&f.key(keys::RETENTION, &f.acme, Some("claude"))].detail,
        "30d (default)"
    );

    // Login checks ran with the profile's environment, in the context.
    let calls = f.runner.calls();
    let glab = calls
        .iter()
        .find(|c| c.display() == "glab auth status")
        .unwrap();
    assert_eq!(
        glab.env["GLAB_CONFIG_DIR"],
        f.acme.join(".roam/glab").display().to_string()
    );
    assert_eq!(glab.env["GIT_OPTIONAL_LOCKS"], "0");
    assert_eq!(glab.cwd.as_deref(), Some(f.acme.as_path()));
    let gh: Vec<&str> = calls
        .iter()
        .filter(|c| c.display() == "gh auth status")
        .map(|c| c.env["GH_CONFIG_DIR"].as_str())
        .collect();
    assert_eq!(
        gh,
        [
            f.acme.join(".roam/gh").display().to_string(),
            f.mytool.join(".roam/gh").display().to_string()
        ]
    );
    // Nothing but checks was run.
    assert!(
        f.runner
            .lines()
            .iter()
            .all(|l| !l.contains("login") && l != "mise trust" && l != "mise install")
    );

    let stored = f.layout.load_machine_state("laptop").unwrap().unwrap();
    assert_eq!(stored.updated, NOW);
    assert_eq!(stored.handoff, before.handoff);
    assert_eq!(stored.checks, report.checks);
    assert_eq!(stored.logins, report.logins);
    let mut merged = report.versions.clone();
    merged.insert("codex".to_string(), "0.9.0".to_string());
    assert_eq!(stored.versions, merged, "merged with the daemon's");
    assert_eq!(stored.versions["claude"], "2.1.335");
}

#[test]
fn run_local_writes_nothing() {
    let f = Fixture::new();
    f.doctor().run_local().unwrap();
    assert_eq!(f.layout.load_machine_state("laptop").unwrap(), None);
}

#[test]
fn needs_a_machine_name() {
    let f = Fixture::new();
    std::fs::remove_file(f.layout.machine_file()).unwrap();
    assert!(matches!(
        f.doctor().run_local(),
        Err(Error::Core(roam_core::Error::MachineNameUnset))
    ));
}

#[test]
fn transport_checks() {
    let f = Fixture::new();
    let unreachable = Doctor::new(
        &f.layout,
        &f.platform,
        &f.runner,
        TransportProbe::Unreachable {
            reason: "connection refused\nmore".to_string(),
        },
        f.options(),
    );
    let report = unreachable.run_local().unwrap();
    let check = &report.checks[keys::TRANSPORT];
    assert!(!check.ok);
    assert_eq!(check.detail, "not reachable: connection refused");
    assert_eq!(check.fix.as_deref(), Some("brew services start syncthing"));
    // Without a transport the ignore files cannot be compared.
    assert!(!report.checks.contains_key(keys::IGNORES));
    assert!(!report.versions.contains_key("syncthing"));

    f.transport.fail_on("device_id", "boom");
    let report = f.doctor().run_local().unwrap();
    assert_eq!(
        report.checks[keys::TRANSPORT].detail,
        "not reachable: transport: boom"
    );
    f.transport.fail_clear();

    // The transport is someone else's device.
    let other = FakeTransport::new("DEV-OTHER");
    let doctor = Doctor::new(
        &f.layout,
        &f.platform,
        &f.runner,
        TransportProbe::Reachable {
            transport: &other,
            version: None,
        },
        f.options(),
    );
    let report = doctor.run_local().unwrap();
    assert!(
        report.checks[keys::TRANSPORT]
            .detail
            .contains("device ID differs")
    );

    f.platform
        .with(|s| s.login_items.insert("syncthing".to_string(), false));
    let report = f.doctor().run_local().unwrap();
    assert!(!report.checks[keys::TRANSPORT_LOGIN].ok);
    f.platform.with(|s| s.login_items.clear());
    let report = f.doctor().run_local().unwrap();
    assert!(report.checks[keys::TRANSPORT_LOGIN].ok);
}

#[test]
fn sleep_service_and_shell_checks() {
    let f = Fixture::new();
    f.platform.with(|s| {
        s.idle_sleep_minutes = Some(10);
        s.service.running = false;
    });
    write(
        &f.layout.home.join(".zshrc"),
        "# eval \"$(roam hook zsh)\"\n",
    );
    let mut options = f.options();
    options.shell_env = Some(BTreeMap::new());
    let report = f.doctor_with(options).run_local().unwrap();
    let sleep = &report.checks[keys::SLEEP];
    assert_eq!((sleep.ok, sleep.fix.as_deref()), (false, Some(SLEEP_FIX)));
    let service = &report.checks[keys::SERVICE];
    assert_eq!(
        (service.detail.as_str(), service.fix.as_deref()),
        ("installed, not running", Some(FIX_COMMAND))
    );
    let hook = &report.checks[keys::SHELL_HOOK];
    assert_eq!(hook.detail, "not in ~/.zshrc");
    assert_eq!(
        hook.fix.as_deref(),
        Some(r#"echo 'eval "$(roam hook zsh)"' >> ~/.zshrc"#)
    );
    assert_eq!(
        report.checks[keys::GIT_OPTIONAL_LOCKS].fix.as_deref(),
        Some("echo 'export GIT_OPTIONAL_LOCKS=0' >> ~/.zshrc")
    );

    // With the shell hook in place, the hook sets it in synced folders.
    write(&f.layout.home.join(".zshrc"), "eval \"$(roam hook zsh)\"\n");
    let mut options = f.options();
    options.shell_env = Some(BTreeMap::new());
    let report = f.doctor_with(options).run_local().unwrap();
    let locks = &report.checks[keys::GIT_OPTIONAL_LOCKS];
    assert!(locks.ok, "{}", locks.detail);
    assert_eq!(locks.detail, "set by the shell hook in synced folders");

    // A laptop is expected to sleep.
    f.platform.with(|s| {
        s.battery = Some(Battery {
            percent: 80,
            on_ac: true,
        })
    });
    let report = f.doctor().run_local().unwrap();
    assert!(report.checks[keys::SLEEP].ok);

    // Without an rc file or a shell environment those checks are skipped.
    let report = f
        .doctor_with(Options::new(&f.layout, NOW))
        .run_local()
        .unwrap();
    assert!(!report.checks.contains_key(keys::SHELL_HOOK));
    assert!(!report.checks.contains_key(keys::GIT_OPTIONAL_LOCKS));
}

#[test]
fn login_checks_report_failures_missing_tools_and_timeouts() {
    let f = Fixture::new();
    f.runner
        .on_prefix("glab auth status", 1, "", "not logged in");
    f.runner.on(|cmd| {
        (cmd.program == "claude" && cmd.args[0] == "auth").then_some(Err(RunError::TimedOut))
    });
    f.runner
        .on(|cmd| (cmd.program == "gh").then_some(Err(RunError::NotFound)));
    let report = f.doctor().run_local().unwrap();
    let acme = &f.acme;
    assert!(report.logins.values().all(|ok| !ok));
    // A plain failure has no extra check: the hint is `roam login`.
    assert!(
        !report
            .checks
            .contains_key(&f.key(keys::LOGIN, acme, Some("glab")))
    );
    assert_eq!(
        report.checks[&f.key(keys::LOGIN, acme, Some("gh"))].detail,
        "gh is not installed"
    );
    assert_eq!(
        report.checks[&f.key(keys::LOGIN, acme, Some("claude"))].detail,
        "`claude auth status` timed out"
    );
    assert!(!report.healthy());
}

/// Found on the Mac mini: over SSH, Claude Code read as logged out because
/// its login is in the locked keychain.
#[test]
fn a_login_check_over_ssh_with_a_locked_keychain_says_so() {
    let f = Fixture::new();
    f.runner.on_prefix("claude auth status", 1, "", "");
    let key = f.key(keys::LOGIN, &f.acme, Some("claude"));
    // Unlocked: a plain failure, the hint is `roam login`.
    let report = f.doctor().run_local().unwrap();
    assert!(!report.checks.contains_key(&key));
    f.platform.with(|s| s.credential_store_locked = true);
    let report = f.doctor().run_local().unwrap();
    assert!(!report.logins[&keys::login(&f.acme, "claude")]);
    let why = &report.checks[&key];
    assert!(why.detail.contains("keychain is locked"), "{}", why.detail);
    assert!(why.unknown, "can't tell is not a failure");
    assert_eq!(
        why.fix.as_deref(),
        Some("security unlock-keychain, then roam doctor")
    );
}

#[test]
fn the_root_context_checks_default_profiles() {
    let f = Fixture::new();
    let mut control = f.layout.load_control().unwrap();
    control
        .defaults
        .insert("gh".to_string(), ToolDecl::default());
    f.layout.save_control(&control).unwrap();
    write(
        &f.layout.home.join(".config/gh/hosts.yml"),
        &format!("github.com:\n    oauth_token: {TOKEN}\n"),
    );
    let report = f.doctor().run_local().unwrap();
    let home = &f.layout.home;
    assert!(report.logins[&keys::login(home, "gh")]);
    // The default profile sets no variable.
    let calls = f.runner.calls();
    let root_call = calls
        .iter()
        .find(|c| c.display() == "gh auth status" && c.cwd.as_deref() == Some(home.as_path()))
        .unwrap();
    assert!(!root_call.env.contains_key("GH_CONFIG_DIR"));
    let secrets = &report.checks[&f.key(keys::SECRETS, home, Some("gh"))];
    assert!(!secrets.ok);
    assert_eq!(secrets.detail, "plain-text credentials in hosts.yml:2");
}

#[test]
fn git_wiring_checks() {
    let f = Fixture::new();
    let identity = f.acme.join(".roam/git/config");
    let key = f.key(keys::GIT_IDENTITY, &f.acme, None);

    write(&identity, "[user]\n\tname = Me\n[core]\n\temail = x\n");
    let report = f.doctor().run_local().unwrap();
    assert_eq!(report.checks[&key].detail, "no user.email");
    assert_eq!(
        report.checks[&key].fix.as_deref(),
        Some(format!("git config -f {} user.email <email>", identity.display()).as_str())
    );
    std::fs::remove_file(&identity).unwrap();
    let report = f.doctor().run_local().unwrap();
    assert_eq!(report.checks[&key].detail, "no identity file");

    // The include is gone from ~/.gitconfig.
    write(&f.layout.home.join(".gitconfig"), "[user]\n\tname = Me\n");
    let report = f.doctor().run_local().unwrap();
    let include = &report.checks[keys::GIT_INCLUDE];
    assert_eq!(
        include.detail,
        "~/.gitconfig doesn't include roam's git config"
    );
    assert_eq!(include.fix.as_deref(), Some(FIX_COMMAND));

    // The `~/` spelling counts.
    write(
        &f.layout.home.join(".gitconfig"),
        "[include]\n\tpath = \"~/.roam/local/gitconfig\" ; roam\n",
    );
    assert!(f.doctor().run_local().unwrap().checks[keys::GIT_INCLUDE].ok);

    // The managed file no longer matches the contexts.
    write(&f.layout.managed_gitconfig(), "# old\n");
    let report = f.doctor().run_local().unwrap();
    assert_eq!(
        report.checks[keys::GIT_INCLUDE].detail,
        "the managed git config is out of date"
    );

    // Found on real machines: no context sets a git identity, the daemon
    // wrote the managed file with only its header, and ~/.gitconfig has no
    // include (fix adds one only once there is an identity). That is fine,
    // not "run roam doctor --fix" forever.
    context(
        &f.layout,
        &f.acme,
        &["laptop", "desktop"],
        &["claude", "gh", "glab"],
    );
    write(&f.layout.home.join(".gitconfig"), "[user]\n\tname = Me\n");
    write(
        &f.layout.managed_gitconfig(),
        &roam_profiles::git::render_gitconfig(&[]),
    );
    let include = &f.doctor().run_local().unwrap().checks[keys::GIT_INCLUDE];
    assert!(include.ok, "{include:?}");
    assert_eq!(include.detail, "no context sets a git identity");
    // A stale file with old blocks still needs a rewrite.
    write(
        &f.layout.managed_gitconfig(),
        "# old\n[includeIf \"gitdir:/x/\"]\n",
    );
    assert!(!f.doctor().run_local().unwrap().checks[keys::GIT_INCLUDE].ok);
}

#[test]
fn mise_checks() {
    let f = Fixture::new();
    let trust = f.key(keys::MISE_TRUST, &f.acme, None);
    let tools = f.key(keys::MISE_TOOLS, &f.acme, None);

    f.mise.lock().unwrap().untrusted = true;
    let report = f.doctor().run_local().unwrap();
    assert_eq!(failing(&report), [trust.as_str()]);
    // Installed tools are unknown while the config is untrusted.
    assert!(!report.checks.contains_key(&tools));

    *f.mise.lock().unwrap() = Mise {
        untrusted: false,
        missing: 2,
    };
    let report = f.doctor().run_local().unwrap();
    assert_eq!(failing(&report), [tools.as_str()]);
    assert_eq!(report.checks[&tools].detail, "2 missing");
    // mytool has no mise config: mise is not asked about it.
    assert!(f.runner.calls().iter().all(|c| c.program != "mise"
        || c.cwd.is_none()
        || c.cwd.as_deref() == Some(f.acme.as_path())));

    // An older mise that only complains when listing.
    f.mise.lock().unwrap().missing = 0;
    f.runner.on_prefix(
        "mise ls",
        1,
        "",
        "mise ERROR Config files in ~/src/acme/mise.toml are not trusted.\n",
    );
    let report = f.doctor().run_local().unwrap();
    assert_eq!(failing(&report), [trust.as_str()]);

    // mise is missing and a context needs it.
    f.runner
        .on(|cmd| (cmd.program == "mise").then_some(Err(RunError::NotFound)));
    let report = f.doctor().run_local().unwrap();
    assert_eq!(failing(&report), [keys::MISE]);
    assert_eq!(
        report.checks[keys::MISE].fix.as_deref(),
        Some("brew install mise")
    );
    assert!(!report.versions.contains_key("mise"));
    // …and when no context needs it, that is fine.
    std::fs::remove_file(f.acme.join("mise.toml")).unwrap();
    assert!(f.doctor().run_local().unwrap().checks[keys::MISE].ok);
}

#[test]
fn plain_text_secrets_are_flagged_without_their_value() {
    let f = Fixture::new();
    write(
        &f.acme.join(".roam/gh/hosts.yml"),
        &format!("github.com:\n    user: me\n    oauth_token: {TOKEN}\n"),
    );
    write(
        &f.acme.join(".roam/claude/settings.json"),
        &format!(
            "{{\n  \"env\": {{ \"GH_TOKEN\": \"{TOKEN}\" }},\n  \"cleanupPeriodDays\": 365\n}}\n"
        ),
    );
    let report = f.doctor().run_and_save().unwrap();
    let gh = &report.checks[&f.key(keys::SECRETS, &f.acme, Some("gh"))];
    assert_eq!(
        (gh.ok, gh.detail.as_str()),
        (false, "plain-text credentials in hosts.yml:3")
    );
    let claude = &report.checks[&f.key(keys::SECRETS, &f.acme, Some("claude"))];
    assert_eq!(claude.detail, "GitHub token in synced file settings.json:2");
    assert!(report.checks[&f.key(keys::SECRETS, &f.acme, Some("glab"))].ok);
    assert_eq!(
        report.checks[&f.key(keys::RETENTION, &f.acme, Some("claude"))].detail,
        "365d"
    );
    // The value is in neither the report nor the state file.
    assert!(!format!("{report:?}").contains(TOKEN));
    let stored = std::fs::read_to_string(f.layout.machine_state_file("laptop")).unwrap();
    assert!(!stored.contains(TOKEN));
    // The files themselves were not touched.
    assert!(
        std::fs::read_to_string(f.acme.join(".roam/gh/hosts.yml"))
            .unwrap()
            .contains(TOKEN)
    );
}

#[test]
fn ignore_files_conflicts_and_pending_folders() {
    let f = Fixture::new();
    let folder = roam_core::transport::folder_id(&f.acme);
    let good = f.transport.ignores(&folder).unwrap();
    assert!(!good.is_empty());
    f.transport
        .set_ignores(&folder, &["junk".to_string()])
        .unwrap();
    let report = f.doctor().run_local().unwrap();
    let ignores = &report.checks[keys::IGNORES];
    assert_eq!(
        (ignores.ok, ignores.detail.as_str(), ignores.fix.as_deref()),
        (false, "1 ignore file out of date", Some(FIX_COMMAND))
    );
    assert!(report.checks[keys::FOLDERS].ok);
    // The dry run changed nothing.
    assert_eq!(f.transport.ignores(&folder).unwrap(), ["junk"]);

    // A folder the reconciler has yet to share.
    f.transport
        .remove_folder(&roam_core::transport::folder_id(&f.mytool))
        .unwrap();
    let report = f.doctor().run_local().unwrap();
    let folders = &report.checks[keys::FOLDERS];
    assert!(
        !folders.ok && folders.detail.starts_with("pending: share "),
        "{folders:?}"
    );
    assert_eq!(folders.fix, None);

    assert!(report.checks[keys::CONFLICTS].ok);
}

#[test]
fn leaks_into_docker_and_npm_and_ide_autofetch() {
    let f = Fixture::new();
    let docker = f.key(keys::LEAK_DOCKER, &f.mytool, None);
    let npm = f.key(keys::LEAK_NPM, &f.mytool, None);
    let autofetch = f.key(keys::AUTOFETCH, &f.mytool, None);

    write(&f.mytool.join("Dockerfile"), "FROM scratch\nCOPY . .\n");
    write(&f.mytool.join("package.json"), r#"{"name": "mytool"}"#);
    write(
        &f.mytool.join(".vscode/settings.json"),
        "{\n  // fetch in the background\n  \"git.autofetch\": true,\n}\n",
    );
    let user_settings = f.layout.home.join("vscode-user/settings.json");
    write(&user_settings, r#"{"git.autofetch": "all"}"#);
    let mut options = f.options();
    options.vscode_user_settings = Some(user_settings.clone());
    let report = f.doctor_with(options.clone()).run_local().unwrap();
    assert_eq!(
        failing(&report),
        [
            keys::AUTOFETCH,
            autofetch.as_str(),
            docker.as_str(),
            npm.as_str()
        ]
    );
    assert_eq!(
        report.checks[&docker].fix.as_deref(),
        Some(
            format!(
                "echo .roam/ >> {}",
                f.mytool.join(".dockerignore").display()
            )
            .as_str()
        )
    );
    // No .npmignore: creating one would change what npm publishes.
    assert_eq!(report.checks[&npm].fix, None);

    write(&f.mytool.join(".dockerignore"), "node_modules\n.roam\n");
    write(&f.mytool.join(".npmignore"), "test/\n");
    write(
        &f.mytool.join(".vscode/settings.json"),
        r#"{"git.autofetch": false}"#,
    );
    write(&user_settings, "{}");
    let report = f.doctor_with(options.clone()).run_local().unwrap();
    assert_eq!(failing(&report), [npm.as_str()]);
    assert_eq!(
        report.checks[&npm].fix.as_deref(),
        Some(format!("echo .roam/ >> {}", f.mytool.join(".npmignore").display()).as_str())
    );

    for (package, ok) in [
        (r#"{"files": ["dist"]}"#, true),
        (r#"{"files": ["dist", "."]}"#, false),
        (r#"{"private": true}"#, true),
    ] {
        std::fs::remove_file(f.mytool.join(".npmignore")).ok();
        write(&f.mytool.join("package.json"), package);
        let report = f.doctor_with(options.clone()).run_local().unwrap();
        assert_eq!(report.checks[&npm].ok, ok, "{package}");
    }

    // acme has neither a Dockerfile nor a package.json: no rows for it.
    assert!(
        !report
            .checks
            .contains_key(&f.key(keys::LEAK_DOCKER, &f.acme, None))
    );
    assert!(
        !report
            .checks
            .contains_key(&f.key(keys::LEAK_NPM, &f.acme, None))
    );
}

#[test]
fn fix_repairs_this_machine_and_lists_the_commands_for_the_rest() {
    let f = Fixture::new();
    let home = f.layout.home.clone();
    // Break everything `--fix` may repair…
    f.platform.with(|s| {
        s.service.installed = false;
        s.service.running = false;
        // …and something it must not touch.
        s.idle_sleep_minutes = Some(1);
    });
    let folder = roam_core::transport::folder_id(&f.acme);
    let good = f.transport.ignores(&folder).unwrap();
    f.transport.set_ignores(&folder, &[]).unwrap();
    write(&home.join(".gitconfig"), "[user]\n\tname = Me\n");
    std::fs::remove_file(f.layout.managed_gitconfig()).unwrap();
    *f.mise.lock().unwrap() = Mise {
        untrusted: true,
        missing: 2,
    };
    write(&f.mytool.join(".git/info/exclude"), "# local\n");
    f.runner.on_prefix("glab auth status", 1, "", "");
    write(
        &f.acme.join(".roam/gh/hosts.yml"),
        &format!("github.com:\n    oauth_token: {TOKEN}\n"),
    );

    // The desktop reported its own problems; a third machine never did.
    let mut control = f.layout.load_control().unwrap();
    control.machines.insert(
        "mini".to_string(),
        MachineEntry {
            syncthing: "DEV-MINI".to_string(),
        },
    );
    f.layout.save_control(&control).unwrap();
    roam_reconcile::reconcile(&f.layout, Vec::new(), Vec::new(), &f.transport, false).unwrap();
    f.transport.set_ignores(&folder, &[]).unwrap();
    let mut desktop = MachineState {
        machine: "desktop".to_string(),
        updated: NOW - 60,
        ..MachineState::default()
    };
    let check = |detail: &str, fix: Option<&str>| roam_core::state::Check {
        ok: false,
        detail: detail.to_string(),
        fix: fix.map(str::to_string),
        unknown: false,
    };
    desktop.logins.insert(keys::login(&f.acme, "glab"), false);
    desktop.logins.insert(keys::login(&f.acme, "gh"), false);
    desktop.logins.insert(keys::login(&f.acme, "claude"), true);
    desktop.checks.insert(
        f.key(keys::LOGIN, &f.acme, Some("gh")),
        check("gh is not installed", None),
    );
    desktop.checks.insert(
        keys::SERVICE.to_string(),
        check("not installed", Some(FIX_COMMAND)),
    );
    desktop.checks.insert(
        f.key(keys::MISE_TOOLS, &f.acme, None),
        check("2 missing", Some(FIX_COMMAND)),
    );
    desktop.checks.insert(
        keys::SLEEP.to_string(),
        check("sleeps after 1 min idle", Some(SLEEP_FIX)),
    );
    f.layout.save_machine_state(&desktop).unwrap();

    let doctor = f.doctor();
    let before = doctor.run_local().unwrap();
    assert_eq!(
        failing(&before),
        [
            f.key(keys::GIT_EXCLUDE, &f.mytool, None).as_str(),
            keys::GIT_INCLUDE,
            keys::IGNORES,
            f.key(keys::MISE_TRUST, &f.acme, None).as_str(),
            f.key(keys::SECRETS, &f.acme, Some("gh")).as_str(),
            keys::SERVICE,
            keys::SLEEP,
        ]
    );

    let fixed = doctor.fix().unwrap();
    assert_eq!(fixed.failed, []);
    assert_eq!(
        fixed.done,
        [
            "installed and started the roam service",
            "wrote 1 ignore file",
            "updated ~/.roam/local/gitconfig",
            "included roam's git config from ~/.gitconfig",
            "trusted the mise config of ~/src/acme",
            "installed 2 mise tools in ~/src/acme",
            "added .roam/, .config/mise/conf.d/roam.toml, .claude/settings.local.json to .git/info/exclude in ~/src/mytool",
        ]
    );
    // What is left is what roam must not do: sleep settings, logins,
    // secrets.
    assert_eq!(
        failing(&fixed.report),
        [
            f.key(keys::SECRETS, &f.acme, Some("gh")).as_str(),
            keys::SLEEP
        ]
    );
    let manual: Vec<(&str, &str)> = fixed
        .manual
        .iter()
        .map(|s| (s.machine.as_str(), s.command.as_str()))
        .collect();
    let login = format!("cd {} && roam login glab", f.acme.display());
    assert_eq!(manual, [("laptop", SLEEP_FIX), ("laptop", login.as_str())]);

    let remote: Vec<(&str, &str)> = fixed
        .remote
        .iter()
        .map(|s| (s.machine.as_str(), s.command.as_str()))
        .collect();
    assert_eq!(
        remote,
        [
            ("desktop", FIX_COMMAND),
            ("desktop", SLEEP_FIX),
            ("desktop", login.as_str()),
            ("mini", "roam doctor"),
        ]
    );
    assert_eq!(
        fixed.remote[0].reason,
        "mise tools (~/src/acme): 2 missing; roam service: not installed"
    );

    // The effects, through the fakes only.
    let installs = f.platform.with(|s| s.installs.clone());
    assert_eq!(
        installs,
        [(
            SERVICE_LABEL.to_string(),
            PathBuf::from("/opt/roam/bin/roam"),
            f.layout.daemon_log()
        )]
    );
    assert_eq!(f.platform.with(|s| s.idle_sleep_minutes), Some(1));
    assert_eq!(f.transport.ignores(&folder).unwrap(), good);
    let gitconfig = std::fs::read_to_string(home.join(".gitconfig")).unwrap();
    assert!(gitconfig.starts_with("[user]\n\tname = Me\n[include]\n"));
    assert!(f.layout.managed_gitconfig().is_file());
    let exclude = std::fs::read_to_string(f.mytool.join(".git/info/exclude")).unwrap();
    assert!(exclude.starts_with("# local\n.roam/\n"));
    // mise: trusted in the context only, then installed there.
    let mise: Vec<(String, Option<PathBuf>)> = f
        .runner
        .calls()
        .into_iter()
        .filter(|c| matches!(c.display().as_str(), "mise trust" | "mise install"))
        .map(|c| (c.display(), c.cwd))
        .collect();
    assert_eq!(
        mise,
        [
            ("mise trust".to_string(), Some(f.acme.clone())),
            ("mise install".to_string(), Some(f.acme.clone()))
        ]
    );
    // Never a login, never a secret touched.
    assert!(f.runner.lines().iter().all(|l| !l.contains("auth login")));
    assert!(
        std::fs::read_to_string(f.acme.join(".roam/gh/hosts.yml"))
            .unwrap()
            .contains(TOKEN)
    );
    // The state file holds the checks from after the repairs.
    let stored = f.layout.load_machine_state("laptop").unwrap().unwrap();
    assert_eq!(stored.checks, fixed.report.checks);

    // Running it again does nothing.
    let again = doctor.fix().unwrap();
    assert_eq!((again.done, again.failed), (vec![], vec![]));
    assert_eq!(
        gitconfig,
        std::fs::read_to_string(home.join(".gitconfig")).unwrap()
    );
}

#[test]
fn fix_reports_what_it_could_not_do() {
    let f = Fixture::new();
    f.platform.with(|s| {
        s.service.installed = false;
        s.service.running = false;
        s.install_error = Some("launchctl said no".to_string());
    });
    f.mise.lock().unwrap().missing = 1;
    f.runner
        .on_prefix("mise install", 1, "", "mise ERROR network down\nmore\n");
    f.transport
        .set_ignores(&roam_core::transport::folder_id(&f.acme), &[])
        .unwrap();
    f.transport.fail_on("set_ignores", "api down");
    let fixed = f.doctor().fix().unwrap();
    assert_eq!(fixed.done, Vec::<String>::new());
    let failed: Vec<(&str, &str)> = fixed
        .failed
        .iter()
        .map(|f| (f.what.as_str(), f.error.as_str()))
        .collect();
    assert_eq!(failed[0], ("install the roam service", "launchctl said no"));
    assert_eq!(failed[1].0, "write ignore files");
    assert!(failed[1].1.contains("api down"), "{failed:?}");
    assert_eq!(
        failed[2],
        ("mise install in ~/src/acme", "mise ERROR network down")
    );
    assert_eq!(failed.len(), 3);
    assert!(!fixed.report.checks[keys::SERVICE].ok);
    // Failures `--fix` owns are not repeated as commands for the user.
    assert_eq!(fixed.manual, []);
}

#[test]
fn the_table_is_built_from_the_state_files() {
    let f = Fixture::new();
    f.runner
        .on_prefix("claude --version", 0, "2.1.311 (Claude Code)\n", "");
    f.doctor().run_and_save().unwrap();

    let mut desktop = MachineState {
        machine: "desktop".to_string(),
        updated: NOW - 3600,
        ..MachineState::default()
    };
    desktop.logins.insert(keys::login(&f.acme, "glab"), false);
    desktop.logins.insert(keys::login(&f.acme, "claude"), true);
    desktop
        .versions
        .insert("claude".to_string(), "2.1.335".to_string());
    f.layout.save_machine_state(&desktop).unwrap();

    let table = Table::load(&f.layout, "syncthing", NOW, 7 * 86400).unwrap();
    let machines: Vec<&str> = table.columns.iter().map(|c| c.machine.as_str()).collect();
    assert_eq!(machines, ["laptop", "desktop"]);
    assert!(table.columns[0].this_machine);

    let row = |group: &str, label: &str| {
        table
            .rows
            .iter()
            .find(|r| r.group == group && r.label == label)
            .unwrap_or_else(|| panic!("no row {group} {label}"))
    };
    assert_eq!(row("", "syncthing").cells[0].mark, Mark::Ok);
    assert_eq!(row("", "syncthing").cells[1].text, "");
    let glab = row("acme", "glab login");
    assert_eq!(glab.cells[0].mark, Mark::Ok);
    assert_eq!(
        glab.cells[1].hint.as_deref(),
        Some("on desktop: roam login glab")
    );
    // This machine is the one behind: the hint has no prefix.
    let claude = row("", "claude version");
    assert!(claude.drift);
    assert_eq!(claude.cells[0].mark, Mark::Warn);
    assert_eq!(
        claude.cells[0].hint.as_deref(),
        Some("update claude to 2.1.335")
    );
    assert_eq!(row("tools", "mise").cells[0].mark, Mark::Ok);
    assert_eq!(
        row("acme", "transcript retention").cells[0].text,
        "30d (default)"
    );

    let text = table.render(&RenderOptions::default());
    assert!(text.contains("acme    claude login"), "{text}");
    let squeezed: Vec<String> = text
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert!(
        squeezed.contains(&"claude version 2.1.311 ⚠ [1] 2.1.335".to_string())
            && squeezed.contains(&"[1] update claude to 2.1.335".to_string()),
        "{text}"
    );

    // A damaged file is "no state", not an error.
    std::fs::write(f.layout.machine_state_file("desktop"), "{").unwrap();
    let table = Table::load(&f.layout, "syncthing", NOW, 7 * 86400).unwrap();
    assert_eq!(table.columns[1].status, crate::ColumnStatus::Missing);
}
